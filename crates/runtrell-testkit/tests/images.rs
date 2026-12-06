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
