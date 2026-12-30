// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, memory::MemoryStore};
use runtrell_testkit::{block_on, image_contracts};
use std::sync::Arc;
#[test]
fn images_normal_loop_and_saved_result_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(image_contracts::workflow(
        Arc::new(MemoryStore::default()),
        DataStore::memory(StoragePolicy::default()),
    ));
}
#[test]
fn images_paid_validation_failure_and_unknown_usage() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(image_contracts::billed_failures(Arc::new(
        MemoryStore::default(),
    )));
}
#[test]
fn image_size_repair_returns_to_agent_without_a_bad_send() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(image_contracts::size_repair_returns_to_agent());
}
#[test]
fn image_size_repair_stops_at_tool_input_correction_limit() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(image_contracts::size_repair_respects_limit());
}

#[test]
fn image_preparation_retries_only_transient_storage_failures() {
    use runtrell::images::*;
    use runtrell::{Amount, BudgetAuthority, RunSpec, RunStore};
    use runtrell::{Error, ExternalResult, Policy, RunRecord, Tool, ToolContext};
    use runtrell_testkit::{TestClock, image_contracts::FakeImages};
    use serde_json::json;
    use std::sync::atomic::Ordering;

    struct FailingReferencePolicy(Error);

    impl Policy for FailingReferencePolicy {
        fn authorize(&self, _: &RunRecord, _: &str, permission: &str) -> runtrell::Result<()> {
            if permission == "image.resolve" {
                return Err(self.0.clone());
            }
            Ok(())
        }
    }

    block_on(async {
        let runs = Arc::new(MemoryStore::default());
        let account = runs
            .create_account("images", Amount::new(10_000, 10_000), None)
            .await
            .unwrap();
        let handle = runs
            .start(RunSpec::new("images", "edit", account, "draw"))
            .await
            .unwrap();
        let context = ToolContext {
            claim: runs.claim(&handle, "worker", 0, 100).await.unwrap(),
            principal: runs.get(&handle).await.unwrap().spec.principal,
            operation: "edit".into(),
            attempt: 1,
            deadline: None,
            permission: "image.edit".into(),
            additional_permissions: vec![],
            account_binding: "images".into(),
            managed_send: None,
            recovery_proof: None,
        };
        let namespace = Namespace {
            owner: handle,
            agent: "main".into(),
        };
        let access = Access::owner(namespace.clone());
        let data = DataStore::memory(StoragePolicy::default());
        let file = data
            .write(&access, "source.png", None, &image_contracts::png())
            .await
            .unwrap();
        let input = json!({
            "prompt": "edit",
            "references": [ImageReference::Workspace { namespace, file, mime_type: "image/png".into() }],
        });
        let provider = FakeImages::default();
        for error in [Error::TransientStorage, Error::Storage] {
            let tool = ImageTool {
                provider: provider.clone(),
                resolver: ImageResolver {
                    store: data.clone(),
                    policy: FailingReferencePolicy(error.clone()),
                    accesses: vec![access.clone()],
                    limits: ImageLimits::default(),
                },
                runs: runs.clone(),
                clock: TestClock::default(),
                output_access: access.clone(),
                config: ImageToolConfig {
                    action: ImageAction::Edit,
                    reserve: Amount::new(32, 32),
                    timeout: 30,
                },
            };
            let result = tool.invoke(&context, input.clone()).await;
            if error == Error::TransientStorage {
                assert_eq!(result.unwrap(), ExternalResult::retryable_not_sent());
            } else {
                assert_eq!(result.unwrap_err(), Error::Storage);
            }
            assert_eq!(provider.sends.load(Ordering::SeqCst), 0);
        }
    });
}

mod preparation {
    use super::*;
    use runtrell::attachments::Attachment;
    use runtrell::images::*;
    use runtrell::preparation::{MemoryBudget, MemoryReservation};
    use runtrell::{
        Amount, BudgetAuthority, DispatchRequest, ModelPort, ModelRequest, OperationKind,
        OperationStore, RunRecord, RunSpec, RunStore, Tool, ToolContext,
    };
    use runtrell_testkit::{
        FakeModel, FakePolicy, SendBody, TestClock, image_contracts::FakeImages,
    };
    use serde_json::json;
    use std::future::{Future, poll_fn};
    use std::num::NonZeroUsize;
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Poll;
    use std::time::Duration;

    const TEST_TIMEOUT: Duration = Duration::from_secs(60);

    #[derive(Default)]
    struct ReadProbe {
        inner: MemoryBodySource,
        reads: AtomicUsize,
    }

    impl BodySource for ReadProbe {
        fn read_range(
            &self,
            access: &Access,
            body: &ExternalBody,
            range: std::ops::Range<u64>,
            reservation: &MemoryReservation,
        ) -> runtrell::Result<Vec<u8>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read_range(access, body, range, reservation)
        }
    }

    struct CheckingImagePort {
        inner: FakeImages,
        budget: MemoryBudget,
    }

    impl ImagePort for CheckingImagePort {
        fn identity(&self) -> String {
            self.inner.identity()
        }

        fn size_policy(&self, action: ImageAction) -> Option<ImageSizePolicy> {
            self.inner.size_policy(action)
        }

        fn check(&self, request: &PreparedImageRequest) -> runtrell::Result<()> {
            self.inner.check(request)
        }

        async fn invoke(
            &self,
            context: &ToolContext,
            request: PreparedImageRequest,
        ) -> runtrell::Result<ImageResponse> {
            let reservation = request.preparation_reservation().unwrap();
            assert!(self.budget.owns(reservation));
            let mut competing = pin!(self.budget.reserve_memory(NonZeroUsize::MIN));
            poll_fn(|cx| {
                assert!(competing.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            self.inner.invoke(context, request).await
        }
    }

    async fn fixture(
        capacity: NonZeroUsize,
    ) -> (
        Arc<MemoryStore>,
        RunRecord,
        Access,
        ImageReference,
        ImageResolver<DataStore, FakePolicy>,
        MemoryBudget,
        Arc<ReadProbe>,
    ) {
        let runs = Arc::new(MemoryStore::default());
        let account = runs
            .create_account("images", Amount::new(10_000, 10_000), None)
            .await
            .unwrap();
        let handle = runs
            .start(RunSpec::new("images", "edit", account, "draw"))
            .await
            .unwrap();
        let run = runs.get(&handle).await.unwrap();
        let namespace = Namespace {
            owner: handle,
            agent: "main".into(),
        };
        let access = Access::owner(namespace.clone());
        let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
        let bytes = image_contracts::png();
        let body = ExternalBody {
            version_id: "source".into(),
            media_type: "image/png".into(),
            bytes: bytes.len() as u64,
            hash: content_digest(&bytes),
        };
        let source = Arc::new(ReadProbe::default());
        source.inner.insert(&access, &body, bytes).unwrap();
        let store = DataStore::memory(StoragePolicy::default()).with_body_source(source.clone());
        let file = store
            .link_external(&access, "source.png", None, body)
            .await
            .unwrap();
        let reference = ImageReference::Workspace {
            namespace,
            file,
            mime_type: "image/png".into(),
        };
        let resolver = ImageResolver {
            store: store.with_preparation_budget(budget.clone()),
            policy: FakePolicy::default(),
            accesses: vec![access.clone()],
            limits: ImageLimits::default(),
        };
        (runs, run, access, reference, resolver, budget, source)
    }

    #[tokio::test]
    async fn mixed_model_inputs_wait_before_read_and_hold_capacity_through_clones() {
        let length = image_contracts::png().len();
        let encoded = length.div_ceil(3) * 4;
        // Retained image and attachment plus the two base64 fields sent to the provider.
        let capacity = NonZeroUsize::new(length + 3 * encoded).unwrap();
        let (runs, run, _, reference, resolver, budget, source) = fixture(capacity).await;
        let model = ImageModel {
            inner: FakeModel::default(),
            resolver,
            runs,
        };
        let request = ModelRequest {
            model: "fake".into(),
            messages: vec![],
            tools: vec![],
            max_output: 0,
            metadata: json!({}),
            images: vec![reference.clone()],
            attachments: vec![Attachment::Stored(reference)],
        };

        let mut oversized = request.clone();
        oversized.attachments.push(request.attachments[0].clone());
        assert_eq!(
            tokio::time::timeout(TEST_TIMEOUT, model.prepare_request(&run, oversized))
                .await
                .unwrap()
                .unwrap_err(),
            runtrell::Error::RequestByteLimit,
        );
        assert_eq!(source.reads.load(Ordering::SeqCst), 0);

        let occupied = budget.reserve_memory(capacity).await.unwrap();
        {
            let mut cancelled = pin!(model.prepare_request(&run, request.clone()));
            poll_fn(|cx| {
                assert!(cancelled.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert_eq!(source.reads.load(Ordering::SeqCst), 0);
        }

        let mut pending = pin!(model.prepare_request(&run, request.clone()));
        poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(source.reads.load(Ordering::SeqCst), 0);
        drop(occupied);

        let prepared = tokio::time::timeout(TEST_TIMEOUT, pending)
            .await
            .expect("the reads reuse a single reservation")
            .unwrap();
        assert_eq!(source.reads.load(Ordering::SeqCst), 2);
        assert_eq!(prepared.resolved_images().len(), 1);
        assert_eq!(prepared.prepared_attachments().len(), 1);
        let clone = prepared.clone();
        assert!(std::ptr::eq(
            prepared.resolved_images()[0].data_base64(),
            clone.resolved_images()[0].data_base64(),
        ));
        assert!(std::ptr::eq(
            prepared.prepared_attachments()[0].data(),
            clone.prepared_attachments()[0].data(),
        ));
        drop(prepared);

        let mut remaining = pin!(model.prepare_request(&run, request));
        poll_fn(|cx| {
            assert!(remaining.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(source.reads.load(Ordering::SeqCst), 2);
        drop(clone);
        assert!(
            tokio::time::timeout(TEST_TIMEOUT, remaining)
                .await
                .unwrap()
                .is_ok()
        );
    }

    #[tokio::test]
    async fn edit_with_multiple_images_admits_before_reads_and_holds_during_invoke() {
        let encoded = image_contracts::png().len().div_ceil(3) * 4;
        // Two retained base64 images, their JSON fields, and the serialized request.
        let capacity = NonZeroUsize::new(6 * encoded).unwrap();
        let (runs, run, access, reference, resolver, budget, source) = fixture(capacity).await;
        let claim = runs.claim(&run.handle, "worker", 0, 100).await.unwrap();
        let input = json!({"prompt": "edit", "references": [reference.clone(), reference]});
        let operation = runs
            .begin(
                &claim,
                DispatchRequest::new(
                    "edit",
                    OperationKind::Tool,
                    "image.edit",
                    input.clone(),
                    Amount::new(32, 32),
                ),
                0,
            )
            .await
            .unwrap();
        runs.mark_sent(&claim, &operation.id, 0).await.unwrap();
        let context = ToolContext {
            claim,
            principal: run.spec.principal.clone(),
            operation: operation.id,
            attempt: 1,
            deadline: None,
            permission: "image.edit".into(),
            additional_permissions: vec![],
            account_binding: "images".into(),
            managed_send: None,
            recovery_proof: None,
        };
        let provider = FakeImages::default();
        let tool = ImageTool {
            provider: CheckingImagePort {
                inner: provider.clone(),
                budget: budget.clone(),
            },
            resolver,
            runs,
            clock: TestClock::default(),
            output_access: access,
            config: ImageToolConfig {
                action: ImageAction::Edit,
                reserve: Amount::new(32, 32),
                timeout: 30,
            },
        };
        let occupied = budget.reserve_memory(capacity).await.unwrap();
        let mut waiting = pin!(tool.invoke(&context, input));
        poll_fn(|cx| {
            assert!(waiting.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(source.reads.load(Ordering::SeqCst), 0);
        drop(occupied);
        let result = tokio::time::timeout(TEST_TIMEOUT, waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, runtrell::ExternalResult::Applied { .. }));
        tool.runs
            .record(&context.claim, &context.operation, result, 0)
            .await
            .unwrap();
        assert_eq!(source.reads.load(Ordering::SeqCst), 2);
        assert_eq!(provider.sends.load(Ordering::SeqCst), 1);
        assert!(
            tokio::time::timeout(TEST_TIMEOUT, budget.reserve_memory(capacity))
                .await
                .unwrap()
                .is_ok()
        );
    }
}

#[test]
fn image_response_after_lease_expiry() {
    block_on(
        runtrell_testkit::settlement_contracts::image_response_after_lease_expiry(Arc::new(
            MemoryStore::default(),
        )),
    );
}

#[test]
fn image_storage_limit_terminal_retry() {
    block_on(
        runtrell_testkit::settlement_contracts::image_storage_limit_terminal_retry(Arc::new(
            MemoryStore::default(),
        )),
    );
}

#[test]
fn image_storage_fault_matrix() {
    block_on(
        runtrell_testkit::settlement_contracts::image_storage_fault_matrix(Arc::new(
            MemoryStore::default(),
        )),
    );
}

#[test]
fn storage_limit_preserves_adapter_usage_validation() {
    block_on(
        runtrell_testkit::settlement_contracts::storage_limit_preserves_adapter_usage_validation(
            &MemoryStore::default(),
        ),
    );
}
