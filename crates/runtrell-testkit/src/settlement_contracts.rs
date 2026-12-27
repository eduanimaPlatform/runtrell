// SPDX-License-Identifier: Apache-2.0
//! Contracts for an Applied operation whose usage cannot settle: the Run reaches an
//! explicit operator-action wait instead of re-asking forever, and the owner can settle
//! the original operation once, idempotently and without a provider send.
use crate::SendBody;
use crate::image_contracts::{FakeImages, resolver};
use crate::*;
use runtrell::test_outcomes::{ExpectedOutcome, OutcomeException, expect, expect_operations};
use runtrell::{data::*, images::*};

// Construct store futures in a separate frame, as the driver's bx helper does.
fn bx<'a, T, F: std::future::Future<Output = T> + Send + 'a>(
    make: impl FnOnce() -> F,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>> {
    Box::pin(make())
}
async fn settle<S: OperationStore>(
    store: &S,
    run: &RunHandle,
    id: &str,
    recovery: SettlementRecovery,
    now: u64,
) -> Result<SettlementRecord> {
    let command = OwnerCommand {
        key: format!("settle:{id}"),
        request_digest: digest(&json!(recovery)),
    };
    let receipt = bx(|| store.settle_recovered(run, id, recovery, command, now)).await?;
    let OwnerResult::Settled(record) = receipt.result else {
        panic!("settlement receipt expected")
    };
    Ok(*record)
}
async fn resume<S: ControlStore>(store: &S, run: &RunHandle, now: u64) -> Result<OwnerReceipt> {
    let revision = bx(|| store.get(run)).await?.revision;
    bx(|| {
        store.resume_held(
            run,
            revision,
            OwnerCommand {
                key: format!("resume:{}:{revision}", run.id),
                request_digest: digest(&json!([run, revision])),
            },
            now,
        )
    })
    .await
}

/// Check exponential terminal reconciliation claims against the same durable ledger.
pub async fn terminal_claim_backoff<S: ControlStore>(first: Arc<S>, reopened: Arc<S>) {
    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new(
            "t",
            "terminal-backoff",
            account.clone(),
            "answer",
        ))
        .await
        .unwrap();
    let claim = first.claim(&run, "owner", 0, 10).await.unwrap();
    let reservation = Amount::new(10, 10);
    let request = DispatchRequest::new("tool", OperationKind::Tool, "fake", json!({}), reservation);
    let op = first.begin(&claim, request, 0).await.unwrap();
    first.mark_sent(&claim, &op.id, 0).await.unwrap();
    let terminal = Terminal::OutcomeUnknown("lookup pending".into());
    first.terminate(&claim, terminal.clone(), 1).await.unwrap();

    let mut now = 10;
    for delay in [4_000, 8_000, 16_000, 32_000, 64_000, 120_000, 120_000] {
        let retry = reopened.claim(&run, "reconciler", now, 10).await.unwrap();
        assert!(retry.generation > claim.generation);
        assert_eq!(
            first.get(&run).await.unwrap().settlement_retry,
            Some(SettlementRetry {
                next_at: now + delay,
                delay_ms: delay
            }),
        );
        assert_eq!(
            first.claim(&run, "too early", now + delay - 1, 10).await,
            Err(Error::Pending("terminal settlement".into())),
            "delay={delay}",
        );
        assert_eq!(first.account(&account).await.unwrap().reserved, reservation);
        assert_eq!(
            first.get(&run).await.unwrap().state,
            RunState::Terminal(terminal.clone())
        );
        now += delay;
    }
    let result = ExternalResult::Applied {
        output: json!({}),
        external_id: Some("tool-result".into()),
        usage: Usage::measured(1, 1, 1),
        physical_evidence: None,
    };
    let retry = first.claim(&run, "last lookup", now, 10).await.unwrap();
    first
        .record(&retry, &op.id, result.clone(), now)
        .await
        .unwrap();
    let saved = reopened.list_operations(&run).await.unwrap().pop().unwrap();
    assert!(saved.settled);
    assert_eq!(saved.result, Some(result));
    assert_eq!(
        reopened.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    let settled = reopened.get(&run).await.unwrap();
    assert_eq!(settled.settlement, Progress::Confirmed);
    assert!(settled.settlement_retry.is_none());
    reopened.claim(&run, "cleanup", now + 10, 10).await.unwrap();
    expect(
        &run,
        ExpectedOutcome {
            terminal_unknown: true,
            ..ExpectedOutcome::default()
        },
    );
}

pub const MODEL: &str = "gpt-image-2.5-sunburst";
/// GPT Image 2.5 Standard rates, integer micro-USD per million tokens.
pub fn rates() -> Price {
    Price {
        model: MODEL.into(),
        input: 5_000_000,
        cached: 1_250_000,
        output: 30_000_000,
        reasoning: 30_000_000,
        image_input: 8_000_000,
        image_output: 30_000_000,
        cached_image_input: 2_000_000,
    }
}
/// The usage stored for a real image operation whose cached counter was missing.
pub fn stored_usage() -> Usage {
    Usage {
        model: MODEL.into(),
        input: Some(343),
        output: Some(601),
        image_input: Some(0),
        image_output: Some(601),
        quantities: [
            ("image_input_count".to_string(), 0),
            ("text_input_tokens".to_string(), 343),
            ("image_output_count".to_string(), 1),
            ("text_output_tokens".to_string(), 0),
        ]
        .into(),
        ..Usage::default()
    }
}
/// What the documented endpoint rule adds to `stored_usage`.
pub fn refined(mut usage: Usage) -> Usage {
    usage.cached = Some(0);
    usage.cached_image_input = Some(0);
    usage
}
pub fn recovery() -> SettlementRecovery {
    SettlementRecovery {
        basis: "test-images-rule-1".into(),
        usage: refined(stored_usage()),
        price: Some(rates()),
    }
}
/// ceil((343 * 5 + 601 * 30) micro-USD).
pub const EXPECTED_MICRO_USD: u64 = 19_745;

/// Historical 2.6 usage stored before the 2026-11-11 direct Images rule can retain partial
/// evidence; the owner recovery in this test fills its previously unreported cache counters.
pub async fn partial_price_evidence_recovery<S: ControlStore + 'static>(
    store: Arc<S>,
    restarted: Arc<S>,
) {
    let mut f = fixture(store.clone(), "partial-price-evidence").await;
    let price = Price {
        model: "gpt-image-2.6-flare".into(),
        input: 5_000_000,
        cached: 1_250_000,
        output: 30_000_000,
        reasoning: 30_000_000,
        image_input: 8_000_000,
        image_output: 30_000_000,
        cached_image_input: 2_000_000,
    };
    let mut usage = Usage {
        model: price.model.clone(),
        input: Some(111),
        output: Some(824),
        image_input: Some(0),
        image_output: Some(824),
        svg_usage: Some(Box::new(SvgUsage {
            model: Some("gpt-6-luna".into()),
            input: Some(1583),
            output: Some(2304),
            reasoning: Some(1779),
            total: Some(3887),
            reported: json!({"model":"gpt-6-luna","input_tokens":1583,
                "output_tokens":2304,"reasoning_tokens":1779,"total_tokens":3887}),
            micro_usd: Some(1311),
            price: Some(SvgAuthorPrice {
                model: "gpt-6-luna".into(),
                input: 100_000,
                output: 500_000,
                reasoning_in_output: true,
            }),
            ..SvgUsage::default()
        })),
        ..Usage::default()
    };
    usage.price_evidence = Some(Box::new(price.cost_breakdown(&usage).unwrap()));
    f.provider.usage = usage.clone();
    let claim = store
        .claim(&f.handle, "worker", 1_000, 60_000)
        .await
        .unwrap();
    let first = f.runtime(store.clone()).drive(&claim).await.unwrap();
    assert_eq!(first.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
    let waiting = f.op(&*restarted).await;
    let ExternalResult::Applied { usage: saved, .. } = waiting.result.as_ref().unwrap() else {
        panic!("expected saved result")
    };
    assert_eq!(saved, &usage);
    assert_eq!(
        saved.price_evidence.as_ref().unwrap().output_micro_usd,
        Some(24_720)
    );
    assert_eq!(saved.price_evidence.as_ref().unwrap().input_micro_usd, None);
    let held = restarted.account(&f.account).await.unwrap();
    let baseline = held.used;
    assert_eq!(held.unknown, 1);
    assert_eq!(held.reserved, Amount::new(1_000, 50_000));
    let mut refined = usage.clone();
    refined.cached = Some(0);
    refined.cached_image_input = Some(0);
    let recovery = SettlementRecovery {
        basis: "verified-explicit-cache-zero".into(),
        usage: refined,
        price: Some(price),
    };
    let mut rewrites_known_output = recovery.clone();
    rewrites_known_output.price.as_mut().unwrap().output = 29_000_000;
    rewrites_known_output.price.as_mut().unwrap().image_output = 29_000_000;
    rewrites_known_output.price.as_mut().unwrap().reasoning = 29_000_000;
    assert!(matches!(
        settle(
            &*restarted,
            &f.handle,
            &waiting.id,
            rewrites_known_output,
            1_999
        )
        .await,
        Err(Error::Invalid(_))
    ));
    let still_held = restarted.account(&f.account).await.unwrap();
    assert_eq!(
        (still_held.used, still_held.unknown, still_held.reserved),
        (baseline, 1, Amount::new(1_000, 50_000))
    );
    let record = settle(&*restarted, &f.handle, &waiting.id, recovery.clone(), 2_000)
        .await
        .unwrap();
    assert_eq!(record.previous, usage);
    assert_eq!(record.amount, Amount::new(4_822, 26_586));
    assert_eq!(
        settle(&*store, &f.handle, &waiting.id, recovery, 2_001).await,
        Ok(record)
    );
    let account = restarted.account(&f.account).await.unwrap();
    assert_eq!(
        account.used,
        baseline.checked_add(Amount::new(4_822, 26_586)).unwrap()
    );
    assert_eq!(account.unknown, 0);
    assert_eq!(account.reserved, Amount::default());
    assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
    // Accounting has finished; owner resume is a separate command.
    expect(
        &f.handle,
        ExpectedOutcome {
            operator_wait: true,
            ..Default::default()
        },
    );
}

type Rt<S> = Runtime<
    S,
    ImageModel<FakeModel, DataStore, FakePolicy, S>,
    ImageTool<FakeImages, DataStore, FakePolicy, S, TestClock>,
    FakePolicy,
    TestClock,
    DecisionValidator,
    DecisionFinalizer,
>;
struct Fixture {
    handle: RunHandle,
    account: String,
    provider: FakeImages,
    clock: TestClock,
    model: FakeModel,
    data: DataStore,
    access: Access,
}
impl Fixture {
    fn runtime<S: ControlStore + 'static>(&self, store: Arc<S>) -> Rt<S> {
        Runtime {
            store: store.clone(),
            model: ImageModel {
                inner: self.model.clone(),
                resolver: resolver(
                    self.data.clone(),
                    self.access.clone(),
                    ImageLimits::default(),
                ),
                runs: store.clone(),
            },
            tools: vec![ImageTool {
                provider: self.provider.clone(),
                resolver: resolver(
                    self.data.clone(),
                    self.access.clone(),
                    ImageLimits::default(),
                ),
                runs: store,
                clock: self.clock.clone(),
                output_access: self.access.clone(),
                config: ImageToolConfig {
                    action: ImageAction::Generate,
                    reserve: Amount::new(1_000, 50_000),
                    timeout: 30_000,
                },
            }],
            policy: FakePolicy::default(),
            clock: self.clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        }
    }
    async fn op<S: ControlStore>(&self, store: &S) -> Operation {
        store
            .list_operations(&self.handle)
            .await
            .unwrap()
            .into_iter()
            .find(|o| o.request.kind == OperationKind::Tool)
            .unwrap()
    }
}
async fn fixture<S: ControlStore + 'static>(store: Arc<S>, key: &str) -> Fixture {
    let account = store
        .create_account("images", Amount::new(1_000_000, 10_000_000), None)
        .await
        .unwrap();
    let handle = store
        .start(RunSpec::new("images", key, account.clone(), "draw"))
        .await
        .unwrap();
    let data = DataStore::memory(StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner: handle.clone(),
        agent: "main".into(),
    });
    Fixture {
        handle,
        account,
        provider: FakeImages {
            usage: stored_usage(),
            ..Default::default()
        },
        clock: TestClock::default(),
        model: FakeModel::scripted(vec![
            FakeModel::calls(vec![ToolCall {
                id: "gen".into(),
                name: "image.generate".into(),
                arguments: json!({"prompt":"a red pixel"}),
            }]),
            FakeModel::decision(json!({"decision":"keep"})),
        ]),
        data,
        access,
    }
}

/// An image body and its result receipt share the same settlement contract.
pub async fn image_storage_limit<S: ControlStore + 'static>(store: Arc<S>) {
    let mut balance = None;
    let image_bytes = crate::image_contracts::png().len();
    for (stage, class, limit, preload) in [
        ("image-stage", DataClass::Intermediate, 1, false),
        ("image-save", DataClass::Intermediate, image_bytes, true),
        ("receipt-stage", DataClass::Checkpoint, 1, false),
    ] {
        let mut f = fixture(store.clone(), &format!("image-storage-{stage}")).await;
        f.provider.usage = Usage::measured(3, 5, 8);
        let mut policy = StoragePolicy::default();
        policy.classes.get_mut(&class).unwrap().max_bytes = limit;
        f.data = DataStore::memory(policy);
        if preload {
            f.data
                .put(&f.access, &vec![0; limit], class, 0)
                .await
                .unwrap();
        }
        let claim = store.claim(&f.handle, "worker", 0, 10).await.unwrap();
        let runtime = f.runtime(store.clone());
        let record = runtime.drive(&claim).await.unwrap();
        assert_eq!(
            record.state,
            RunState::Terminal(Terminal::StorageByteLimit),
            "{stage}"
        );
        assert_eq!(record.settlement, Progress::Confirmed);
        let op = f.op(&*store).await;
        assert!(op.settled && op.result_metadata_only);
        assert!(op.usage_receipt.is_none());
        assert!(
            matches!(op.result, Some(ExternalResult::Failed { code, usage, .. })
            if code == "STORAGE_BYTE_LIMIT" && usage.amount() == Ok(Amount::new(8, 8)))
        );
        let account = store.account(&f.account).await.unwrap();
        assert_eq!(account.reserved, Amount::default());
        assert_eq!(account.unknown, 0);
        if let Some(previous) = balance {
            assert_eq!(account.used, previous);
        }
        balance = Some(account.used);
        runtime.reconcile(&claim).await.unwrap();
        assert_eq!(store.account(&f.account).await.unwrap(), account);
        assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
    }
}

/// A successor can recover an image and its usage even if the response outlives the lease.
pub async fn image_response_after_lease_expiry<S: ControlStore + 'static>(store: Arc<S>) {
    image_response_after_lease_expiry_with_prior_result(store, false).await;
}

/// Recover the image with or without an existing result from an interrupted dispatch.
pub async fn image_response_after_lease_expiry_with_prior_result<S: ControlStore + 'static>(
    store: Arc<S>,
    has_prior_result: bool,
) {
    let mut f = fixture(store.clone(), "late-image-response").await;
    f.provider.usage = Usage::measured(3, 5, 8);
    let clock = f.clock.clone();
    f.provider.on_response = Some(Arc::new(move || clock.set(10)));
    let first = store.claim(&f.handle, "first", 0, 10).await.unwrap();
    let runtime = f.runtime(store.clone());
    assert_eq!(runtime.drive(&first).await, Err(Error::OwnershipLost));
    let held = store.account(&f.account).await.unwrap();
    assert_eq!(held.reserved, Amount::new(1_000, 50_000));
    let successor = store.claim(&f.handle, "second", 10, 100).await.unwrap();
    let prior = f.op(&*store).await;
    assert!(prior.result.is_none() && prior.unsettled_result.is_none());
    if has_prior_result {
        store
            .record(
                &successor,
                &prior.id,
                ExternalResult::operation_unknown(
                    prior.id.clone(),
                    prior.request.attempt,
                    OperationBoundary::DispatchInterrupted,
                ),
                10,
            )
            .await
            .unwrap();
        let saved = f.op(&*store).await;
        assert!(saved.result.is_some() && saved.unsettled_result.is_some());
    }
    let runtime = f.runtime(store.clone());
    runtime.reconcile(&successor).await.unwrap();
    let op = f.op(&*store).await;
    let Some(ExternalResult::Applied { output, usage, .. }) = op.result else {
        panic!("the successor must recover the image receipt");
    };
    assert!(op.settled);
    assert_eq!(usage, f.provider.usage);
    let references: Vec<ImageReference> =
        serde_json::from_value(output["image_inputs"].clone()).unwrap();
    let [reference] = references.as_slice() else {
        panic!("the receipt must reference one image");
    };
    let run = store.get(&f.handle).await.unwrap();
    let expected = crate::image_contracts::png();
    let body = runtime.tools[0]
        .resolver
        .read_reference(&run, reference, "image.retrieve", expected.len())
        .await
        .unwrap();
    assert_eq!(&*body, &expected);
    let account = store.account(&f.account).await.unwrap();
    assert_eq!(
        account.used,
        held.used.checked_add(Amount::new(8, 8)).unwrap()
    );
    assert_eq!(account.reserved, Amount::default());
    assert_eq!(account.unknown, 0);
    runtime.reconcile(&successor).await.unwrap();
    assert_eq!(store.account(&f.account).await.unwrap(), account);
    assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
}

/// The cause of termination survives a failed terminal write and worker replacement.
pub async fn image_storage_limit_terminal_retry<S: ControlStore + 'static>(store: Arc<S>) {
    let faulty = Arc::new(crate::faulty::Faulty::new(store.clone()));
    *faulty.fault.lock().unwrap() = Some(("terminate", 0));
    image_storage_limit_terminal_retry_with(store, faulty).await;
}

/// Run the first worker against a store that fails its next terminal write.
pub async fn image_storage_limit_terminal_retry_with<
    S: ControlStore + 'static,
    T: ControlStore + 'static,
>(
    store: Arc<S>,
    first_store: Arc<T>,
) {
    let mut f = fixture(store.clone(), "image-terminal-retry").await;
    f.provider.usage = Usage::measured(3, 5, 8);
    let mut policy = StoragePolicy::default();
    policy
        .classes
        .get_mut(&DataClass::Intermediate)
        .unwrap()
        .max_bytes = 1;
    f.data = DataStore::memory(policy);
    let first = store.claim(&f.handle, "first", 0, 10).await.unwrap();
    assert_eq!(
        f.runtime(first_store).drive(&first).await,
        Err(Error::TransientStorage)
    );
    let op = f.op(&*store).await;
    assert!(op.settled);
    assert_eq!(op.state, OperationState::StorageByteLimit);
    assert!(!matches!(
        store.get(&f.handle).await.unwrap().state,
        RunState::Terminal(_)
    ));
    let account = store.account(&f.account).await.unwrap();
    assert_eq!(account.reserved, Amount::default());
    f.clock.set(10);
    let successor = store.claim(&f.handle, "second", 10, 100).await.unwrap();
    let record = f.runtime(store.clone()).drive(&successor).await.unwrap();
    assert_eq!(record.state, RunState::Terminal(Terminal::StorageByteLimit));
    assert_eq!(store.account(&f.account).await.unwrap(), account);
    assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
}

/// Recover across the send, receipt, settlement and terminal boundaries.
pub async fn image_storage_fault_matrix<S: ControlStore + 'static>(store: Arc<S>) {
    for (stage, fault, byte_limit, expected_first_error, sends_before_takeover) in [
        (
            "before-send",
            Some(("mark_pending_send", 1)),
            None,
            Some(Error::TransientStorage),
            0,
        ),
        (
            "after-send",
            Some(("observe_usage_receipt", 0)),
            None,
            None,
            1,
        ),
        (
            "expired-response",
            None,
            None,
            Some(Error::OwnershipLost),
            1,
        ),
        (
            "expired-response-at-image-limit",
            None,
            Some(DataClass::Intermediate),
            Some(Error::OwnershipLost),
            1,
        ),
        ("image-body", None, Some(DataClass::Intermediate), None, 1),
        (
            "limit-after-usage-write-failure",
            Some(("observe_usage_receipt", 0)),
            Some(DataClass::Intermediate),
            None,
            1,
        ),
        ("result-receipt", None, Some(DataClass::Checkpoint), None, 1),
        (
            "settlement",
            Some(("record", 1)),
            None,
            Some(Error::TransientStorage),
            1,
        ),
        (
            "limit-settlement",
            Some(("settle_storage_limit", 0)),
            Some(DataClass::Intermediate),
            Some(Error::TransientStorage),
            1,
        ),
        (
            "termination",
            Some(("terminate", 0)),
            Some(DataClass::Intermediate),
            Some(Error::TransientStorage),
            1,
        ),
    ] {
        let mut f = fixture(store.clone(), &format!("image-fault-{stage}")).await;
        f.provider.usage = Usage::measured(3, 5, 8);
        if expected_first_error == Some(Error::OwnershipLost) {
            let clock = f.clock.clone();
            f.provider.on_response = Some(Arc::new(move || clock.set(10)));
        }
        if let Some(class) = byte_limit {
            let mut policy = StoragePolicy::default();
            policy.classes.get_mut(&class).unwrap().max_bytes = 1;
            f.data = DataStore::memory(policy);
        }
        let terminal = if byte_limit.is_some() {
            Terminal::StorageByteLimit
        } else {
            Terminal::Succeeded
        };
        let first = store.claim(&f.handle, "first", 0, 10).await.unwrap();
        let faulty = Arc::new(crate::faulty::Faulty::new(store.clone()));
        *faulty.fault.lock().unwrap() = fault;
        let result = f.runtime(faulty.clone()).drive(&first).await;
        assert!(
            faulty.fault.lock().unwrap().is_none(),
            "{stage}: fault was not exercised"
        );
        assert_eq!(
            f.provider.sends.load(Ordering::SeqCst),
            sends_before_takeover,
            "{stage}"
        );
        let claim = if let Some(error) = expected_first_error {
            assert_eq!(result, Err(error), "{stage}");
            f.clock.set(10);
            let successor = store.claim(&f.handle, "second", 10, 100).await.unwrap();
            assert_eq!(
                f.runtime(store.clone())
                    .drive(&successor)
                    .await
                    .unwrap()
                    .state,
                RunState::Terminal(terminal),
                "{stage}"
            );
            successor
        } else {
            assert_eq!(
                result.unwrap().state,
                RunState::Terminal(terminal),
                "{stage}"
            );
            first
        };
        let op = f.op(&*store).await;
        assert!(op.settled, "{stage}");
        assert_eq!(op.send_count, 1, "{stage}");
        assert_eq!(
            op.state,
            if byte_limit.is_some() {
                OperationState::StorageByteLimit
            } else {
                OperationState::Applied
            },
            "{stage}"
        );
        let Some(ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. }) =
            op.result
        else {
            panic!("{stage}: missing settled usage");
        };
        assert_eq!(usage.amount(), Ok(Amount::new(8, 8)), "{stage}");
        let account = store.account(&f.account).await.unwrap();
        assert_eq!(account.reserved, Amount::default(), "{stage}");
        assert_eq!(account.unknown, 0, "{stage}");
        f.runtime(store.clone()).reconcile(&claim).await.unwrap();
        assert_eq!(store.account(&f.account).await.unwrap(), account, "{stage}");
        assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1, "{stage}");
    }
}

/// A usage receipt has the same adapter validation as a full response.
pub async fn storage_limit_preserves_adapter_usage_validation(store: &impl ControlStore) {
    let reserve = Amount::new(10, 10);
    let account = store.create_account("images", reserve, None).await.unwrap();
    let run = store
        .start(RunSpec::new(
            "images",
            "reserved-usage-reason",
            account.clone(),
            "draw",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let request = DispatchRequest::new("send", OperationKind::Tool, "tool", Value::Null, reserve);
    let op = store.begin(&claim, request, 1).await.unwrap();
    store.mark_sent(&claim, &op.id, 1).await.unwrap();
    store
        .observe_usage_receipt(
            &claim,
            &op.id,
            Usage::non_billable(NonBillableReason::WorkerReleased),
            2,
        )
        .await
        .unwrap();
    assert_eq!(
        store.settle_storage_limit(&claim, &op.id, 2).await,
        Err(Error::Invalid("reserved non-billable reason".into()))
    );
    assert_eq!(store.account(&account).await.unwrap().reserved, reserve);
    let attempt = store.list_operations(&run).await.unwrap().remove(0);
    assert!(!attempt.settled && !attempt.released_by_worker());
    store
        .record(
            &claim,
            &op.id,
            ExternalResult::Applied {
                physical_evidence: None,
                external_id: None,
                output: Value::Null,
                usage: Usage::measured(1, 1, 1),
            },
            3,
        )
        .await
        .unwrap();
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::default()
    );
}

const DAY: u64 = 86_400_000;

/// The Run stops at the operator-action wait with the reservation held, nothing
/// re-asks the provider, the owner recovery settles once, and the Run then resumes.
pub async fn image_usage_operator_recovery<S: ControlStore + 'static>(
    store: Arc<S>,
    restarted: Arc<S>,
) {
    let f = fixture(store.clone(), "operator-recovery").await;
    f.clock.set(1_000);
    let claim = store
        .claim(&f.handle, "worker", 1_000, 60_000)
        .await
        .unwrap();
    let first = f.runtime(store.clone()).drive(&claim).await.unwrap();
    assert_eq!(first.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
    assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
    let waiting = f.op(&*store).await;
    assert!(waiting.awaits_operator() && !waiting.settled && waiting.unknown_usage);
    assert!(waiting.recovery.is_none());
    let held = store.account(&f.account).await.unwrap();
    // The model call before the image tool is already settled; only the image is held.
    let baseline = held.used;
    assert_eq!(held.unknown, 1);
    assert_eq!(held.reserved, Amount::new(1_000, 50_000));

    // Hours and days later, from a restarted worker: same state, no send, no write.
    let mut now = 1_000;
    for (index, step) in [60_001, 3_600_000, DAY, 30 * DAY].into_iter().enumerate() {
        now += step;
        f.clock.set(now);
        let next = restarted
            .claim(&f.handle, &format!("restart-{index}"), now, 60_000)
            .await
            .unwrap();
        let record = f.runtime(restarted.clone()).drive(&next).await.unwrap();
        assert_eq!(record.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
        assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
        let again = f.op(&*restarted).await;
        assert_eq!(again.finished_at, waiting.finished_at);
        assert_eq!(again.result, waiting.result);
        assert_eq!(again.send_count, 1);
        let held = restarted.account(&f.account).await.unwrap();
        assert_eq!((held.unknown, held.used), (1, baseline));
        assert_eq!(held.reserved, Amount::new(1_000, 50_000));
    }

    // Evidence that cannot be settled stays for the operator and changes nothing.
    let mut changes_known_counter = recovery();
    changes_known_counter.usage.input = Some(344);
    let mut other_model = recovery();
    other_model.price.as_mut().unwrap().model = "other".into();
    let mut drops_counter = recovery();
    drops_counter.usage.output = None;
    let mut keeps_priced = recovery();
    keeps_priced.usage.micro_usd = Some(0);
    let mut bad_basis = recovery();
    bad_basis.basis = "has space".into();
    for bad in [
        changes_known_counter,
        other_model,
        drops_counter,
        keeps_priced,
        bad_basis,
    ] {
        assert!(matches!(
            settle(&*restarted, &f.handle, &waiting.id, bad, now).await,
            Err(Error::Invalid(_))
        ));
    }
    // Cached still unknown: the price cannot be applied, so the operation stays unsettled.
    let still_unknown = SettlementRecovery {
        usage: stored_usage(),
        ..recovery()
    };
    assert_eq!(
        settle(&*restarted, &f.handle, &waiting.id, still_unknown, now).await,
        Err(Error::UsageUnknown)
    );
    // Another Run's handle cannot reach this operation.
    let foreign = RunHandle {
        tenant: "images".into(),
        id: "someone-else".into(),
    };
    assert_eq!(
        settle(&*restarted, &foreign, &waiting.id, recovery(), now).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        settle(&*restarted, &f.handle, "no-such-operation", recovery(), now).await,
        Err(Error::NotFound)
    );
    let untouched = f.op(&*restarted).await;
    assert!(untouched.awaits_operator() && untouched.recovery.is_none());
    assert_eq!(untouched.result, waiting.result);
    let held = restarted.account(&f.account).await.unwrap();
    assert_eq!((held.unknown, held.used), (1, baseline));

    // Eight concurrent identical requests, spread over both handles: exactly one charge.
    let settled_at = now + 1;
    let tasks: Vec<_> = (0..8)
        .map(|i| {
            let target = if i % 2 == 0 {
                store.clone()
            } else {
                restarted.clone()
            };
            let (handle, id) = (f.handle.clone(), waiting.id.clone());
            tokio::spawn(
                async move { settle(&*target, &handle, &id, recovery(), settled_at).await },
            )
        })
        .collect();
    let mut records = vec![];
    for task in tasks {
        records.push(task.await.unwrap().unwrap());
    }
    assert!(records.windows(2).all(|pair| pair[0] == pair[1]));
    let record = records.remove(0);
    assert_eq!(record.basis, "test-images-rule-1");
    assert_eq!(record.price, Some(rates()));
    assert_eq!(record.previous, stored_usage());
    assert_eq!(record.settled.micro_usd, Some(EXPECTED_MICRO_USD));
    assert_eq!(record.settled.cached, Some(0));
    assert_eq!(record.amount, Amount::new(944, EXPECTED_MICRO_USD));
    assert_eq!(record.at, settled_at);

    let done = f.op(&*restarted).await;
    assert!(done.settled && !done.unknown_usage && !done.awaits_operator());
    assert!(done.unsettled_result.is_none() && done.usage_observations.is_empty());
    assert_eq!(done.recovery.as_deref(), Some(&record));
    assert_eq!(done.send_count, 1);
    match (&done.result, &waiting.result) {
        (
            Some(ExternalResult::Applied { usage, output, .. }),
            Some(ExternalResult::Applied {
                output: old_output, ..
            }),
        ) => {
            assert_eq!(usage, &record.settled);
            assert_eq!(output, old_output);
        }
        other => panic!("{other:?}"),
    }
    let account = restarted.account(&f.account).await.unwrap();
    assert_eq!(account.unknown, 0);
    assert_eq!(account.reserved, Amount::default());
    assert_eq!(account.used, baseline.checked_add(record.amount).unwrap());

    // Repeating the request, or a different basis, never charges or rewrites again.
    assert_eq!(
        settle(&*store, &f.handle, &waiting.id, recovery(), settled_at + 5).await,
        Ok(record.clone())
    );
    let mut different = recovery();
    different.basis = "another-basis".into();
    assert_eq!(
        settle(&*store, &f.handle, &waiting.id, different, settled_at + 5).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        restarted.account(&f.account).await.unwrap().used,
        baseline.checked_add(record.amount).unwrap()
    );

    // Settling left the Run parked; resuming is a separate owner action.
    assert_eq!(
        restarted.get(&f.handle).await.unwrap().state,
        RunState::Waiting(OPERATOR_ACTION_WAIT.into())
    );
    assert!(matches!(
        resume(&*restarted, &f.handle, now).await.unwrap().result,
        OwnerResult::Resumed { .. }
    ));
    assert_eq!(
        resume(&*restarted, &f.handle, now).await,
        Err(Error::NotHeld)
    );
    // The Run continues from the saved result: no image is generated again.
    now += 60_001; // the last restarted worker's lease has expired
    f.clock.set(now);
    let resumed = restarted
        .claim(&f.handle, "resume", now, 60_000)
        .await
        .unwrap();
    let finished = f.runtime(restarted.clone()).drive(&resumed).await.unwrap();
    assert_eq!(finished.state, RunState::Terminal(Terminal::Succeeded));
    assert_eq!(f.provider.sends.load(Ordering::SeqCst), 1);
    let tool_ops: Vec<_> = restarted
        .list_operations(&f.handle)
        .await
        .unwrap()
        .into_iter()
        .filter(|o| o.request.kind == OperationKind::Tool)
        .collect();
    assert_eq!(tool_ops.len(), 1);
    let account = restarted.account(&f.account).await.unwrap();
    assert_eq!(account.unknown, 0);
    assert_eq!(account.reserved, Amount::default());
}

/// A model operation whose Applied result carries no cost.
struct Unpriced {
    inner: FakeModel,
    lookups: Arc<AtomicU64>,
}
fn strip_cost(result: ExternalResult) -> ExternalResult {
    match result {
        ExternalResult::Applied {
            output,
            mut usage,
            external_id,
            physical_evidence,
        } => {
            usage.micro_usd = None;
            ExternalResult::Applied {
                output,
                usage,
                external_id,
                physical_evidence,
            }
        }
        other => other,
    }
}
impl ModelPort for Unpriced {
    fn limits(&self) -> ModelLimits {
        self.inner.limits()
    }
    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        self.inner.input_upper_bound(request)
    }
    fn recovery(&self) -> Option<(String, u64)> {
        self.inner.recovery()
    }
    async fn invoke(&self, c: &ToolContext, r: PreparedModelRequest) -> Result<ExternalResult> {
        Ok(strip_cost(self.inner.invoke(c, r).await?))
    }
    async fn lookup(&self, c: &ToolContext, r: PreparedModelRequest) -> Result<Lookup> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(match self.inner.lookup(c, r).await? {
            Lookup::Found(result) => Lookup::Found(strip_cost(result)),
            other => other,
        })
    }
}

/// While the adapter's lookup window is open (`recovery_until`, Unix ms) the Run keeps
/// asking; at the window's end, exactly, it moves to the operator-action wait.
pub async fn wait_follows_the_lookup_window<S: ControlStore + 'static>(store: Arc<S>) {
    let account = store
        .create_account("t", Amount::new(1_000_000, 1_000_000), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "lookup-window", account.clone(), "judge"))
        .await
        .unwrap();
    let start = 1_700_000_000_000;
    let clock = TestClock::default();
    clock.set(start);
    let claim = store.claim(&run, "worker", start, 10 * DAY).await.unwrap();
    let lookups = Arc::new(AtomicU64::new(0));
    let rt = Runtime {
        store: store.clone(),
        model: Unpriced {
            inner: FakeModel::scripted(vec![FakeModel::decision(json!({"decision":"keep"}))]),
            lookups: lookups.clone(),
        },
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let state = rt.drive(&claim).await.unwrap().state;
    assert_eq!(state, RunState::Waiting("external reconciliation".into()));
    let op = store.list_operations(&run).await.unwrap().remove(0);
    // FakeModel pins a 1_000 ms recovery window.
    assert_eq!(op.request.recovery_until, Some(start + 1_000));
    assert!(op.awaits_operator() && !op.stalled(start));
    for (now, stalled) in [
        (start + 500, false),
        (start + 999, false),
        (start + 1_000, true),
        (start + 1_001, true),
        (start + DAY, true),
    ] {
        clock.set(now);
        let asked = lookups.load(Ordering::SeqCst);
        let state = rt.drive(&claim).await.unwrap().state;
        let asked = lookups.load(Ordering::SeqCst) - asked;
        let expected = if stalled {
            RunState::Waiting(OPERATOR_ACTION_WAIT.into())
        } else {
            RunState::Waiting("external reconciliation".into())
        };
        assert_eq!(state, expected, "now={now}");
        // Window open: asks as before. At the window end the Run asks once more and parks only
        // because the answer is unchanged; later passes by the same worker ask nothing.
        if now == start + 1_000 {
            assert!(asked >= 1, "parked without confirming the evidence");
        } else if stalled {
            assert_eq!(asked, 0, "now={now}");
        }
        let op = store.list_operations(&run).await.unwrap().remove(0);
        assert_eq!(op.stalled(now), stalled, "now={now}");
        // Same evidence throughout: nothing was rewritten and nothing is released.
        assert!(!op.settled && op.unknown_usage && op.send_count == 1);
        let held = store.account(&account).await.unwrap();
        assert_eq!(held.unknown, 1);
        assert!(held.reserved.tokens > 0);
    }
    // Even after the window the operator is not forced: the owner recovery settles it.
    let op = store.list_operations(&run).await.unwrap().remove(0);
    let ExternalResult::Applied { usage, .. } = op.result.clone().unwrap() else {
        panic!()
    };
    let record = settle(
        &*store,
        &run,
        &op.id,
        SettlementRecovery {
            basis: "test-measured-elsewhere".into(),
            usage,
            price: Some(FakeModel::default().limits().price.unwrap()),
        },
        start + DAY,
    )
    .await
    .unwrap();
    assert_eq!(record.amount, Amount::new(4, 4));
    let account = store.account(&account).await.unwrap();
    assert_eq!((account.unknown, account.used), (0, Amount::new(4, 4)));
    // Accounting has finished; owner resume is a separate command.
    expect(
        &run,
        ExpectedOutcome {
            operator_wait: true,
            ..Default::default()
        },
    );
}

/// A reply lost in transit: saved as an incomplete Applied reply with no usage at all.
struct LostReply {
    inner: FakeModel,
    invokes: Arc<AtomicU64>,
    lookups: Arc<AtomicU64>,
    recoverable: bool,
}
impl ModelPort for LostReply {
    fn limits(&self) -> ModelLimits {
        self.inner.limits()
    }
    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        self.inner.input_upper_bound(request)
    }
    // No pinned recovery window: the adapter has no remote lookup guarantee.
    fn recovery(&self) -> Option<(String, u64)> {
        None
    }
    async fn invoke(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<ExternalResult> {
        self.invokes.fetch_add(1, Ordering::SeqCst);
        Ok(ExternalResult::Applied {
            physical_evidence: None,
            output: serde_json::to_value(ModelReply {
                text: String::new(),
                calls: vec![],
                complete: false,
                metadata: json!({"stop_reason":"unknown","usage_status":"absent"}),
            })
            .unwrap(),
            usage: Usage {
                model: "fake".into(),
                ..Usage::default()
            },
            external_id: None,
        })
    }
    async fn lookup(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if !self.recoverable {
            return Ok(Lookup::Unknown);
        }
        let mut usage = Usage::measured(3, 1, 4);
        usage.model = "fake".into();
        usage.cached = Some(0);
        Ok(Lookup::Found(ExternalResult::Applied {
            physical_evidence: None,
            output: serde_json::to_value(FakeModel::decision(json!({"decision":"keep"}))).unwrap(),
            usage,
            external_id: None,
        }))
    }
}

/// A reopened Run looks up an incomplete response without resending. Missing
/// usage retains the original receipt and reservation while reconciliation waits.
pub async fn lost_reply_keeps_lookup_recovery<S: ControlStore + 'static>(
    store: Arc<S>,
    restarted: Arc<S>,
) {
    for recoverable in [true, false] {
        let account = store
            .create_account("t", Amount::new(1_000_000, 1_000_000), None)
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new(
                "t",
                &format!("lost-reply-{recoverable}"),
                account.clone(),
                "judge",
            ))
            .await
            .unwrap();
        let (invokes, lookups) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let clock = TestClock::default();
        let runtime = |store: Arc<S>| Runtime {
            store,
            model: LostReply {
                inner: FakeModel::default(),
                invokes: invokes.clone(),
                lookups: lookups.clone(),
                recoverable,
            },
            tools: Vec::<BusinessTool>::new(),
            policy: FakePolicy::default(),
            clock: clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        clock.set(1_000);
        let claim = store.claim(&run, "worker", 1_000, 60_000).await.unwrap();
        let first = runtime(store.clone()).drive(&claim).await.unwrap();
        assert_eq!(
            first.state,
            RunState::Waiting("external reconciliation".into()),
            "recoverable={recoverable}"
        );
        let op = store.list_operations(&run).await.unwrap().remove(0);
        assert!(!op.awaits_operator() && !op.stalled(u64::MAX) && !op.settled);
        let held = store.account(&account).await.unwrap();
        assert_eq!(held.unknown, 1);
        assert!(held.reserved.tokens > 0);
        assert_eq!(invokes.load(Ordering::SeqCst), 1);

        // Reopen on another worker and store handle, long after.
        let now = 1_000 + 3_600_000;
        clock.set(now);
        let next = restarted
            .claim(&run, "restarted", now, 60_000)
            .await
            .unwrap();
        let before = lookups.load(Ordering::SeqCst);
        let second = runtime(restarted.clone()).drive(&next).await.unwrap();
        assert_ne!(
            second.state,
            RunState::Waiting(OPERATOR_ACTION_WAIT.into()),
            "recoverable={recoverable}"
        );
        assert!(
            lookups.load(Ordering::SeqCst) > before,
            "the reopened Run must look the lost reply up"
        );
        assert_eq!(invokes.load(Ordering::SeqCst), 1, "no resend");
        let held = restarted.account(&account).await.unwrap();
        if recoverable {
            assert_eq!(second.state, RunState::Terminal(Terminal::Succeeded));
            assert_eq!((held.unknown, held.reserved), (0, Amount::default()));
            assert_eq!(held.used, Amount::new(4, 4));
            let op = restarted.list_operations(&run).await.unwrap().remove(0);
            assert!(op.settled && op.recovery.is_none());
        } else {
            assert_eq!(
                second.state,
                RunState::Waiting("external reconciliation".into())
            );
            // Nothing is released or zero-filled: the reservation and unknown mark stay.
            assert_eq!(held.unknown, 1);
            assert!(held.reserved.tokens > 0);
            assert_eq!(held.used, Amount::default());
            let op = restarted.list_operations(&run).await.unwrap().remove(0);
            assert!(!op.settled && op.unknown_usage && !op.awaits_operator());
            expect_operations(
                &run,
                [OutcomeException::unresolved_usage(
                    "model:1",
                    OperationKind::Model,
                    OperationState::Applied,
                    UsageIssue::Missing,
                )],
            );
        }
    }
}

/// Settling an operation is accounting only. Count every send of the whole Run (model
/// requests and provider sends) and prove none follows the settlement until the owner
/// explicitly resumes: old claim holder, restarted worker, concurrent settle and ticks.
pub async fn settle_never_resumes<S: ControlStore + 'static>(store: Arc<S>, restarted: Arc<S>) {
    let f = fixture(store.clone(), "settle-no-resume").await;
    f.clock.set(1_000);
    // Worker A holds a long lease and parks the Run.
    let a = store
        .claim(&f.handle, "worker-a", 1_000, 10 * DAY)
        .await
        .unwrap();
    let parked = f.runtime(store.clone()).drive(&a).await.unwrap();
    assert_eq!(parked.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
    let sends = |f: &Fixture| {
        (
            f.provider.sends.load(Ordering::SeqCst),
            f.model.requests.lock().unwrap().len(),
        )
    };
    let before = sends(&f);
    assert_eq!(before, (1, 1));
    let op = f.op(&*store).await;

    // Resume is refused while the operation still awaits the operator.
    assert_eq!(
        resume(&*store, &f.handle, 1_000).await,
        Err(Error::OwnershipLost)
    );

    // Settle while worker A still holds a valid lease, racing ticks of A, a restarted worker
    // and repeated settles. Every outcome is allowed except an additional send.
    let tasks: Vec<_> = (0..6)
        .map(|i| {
            let target = if i % 2 == 0 {
                store.clone()
            } else {
                restarted.clone()
            };
            let (handle, id) = (f.handle.clone(), op.id.clone());
            tokio::spawn(async move { settle(&*target, &handle, &id, recovery(), 2_000).await })
        })
        .collect();
    let ticks: Vec<_> = (0..6)
        .map(|i| {
            let (rt, claim) = (f.runtime(restarted.clone()), (i, a.clone()));
            let (store, restarted, handle) = (store.clone(), restarted.clone(), f.handle.clone());
            tokio::spawn(async move {
                if claim.0 % 2 == 0 {
                    // Old worker with the lease it already holds.
                    let _ = f_drive(&rt, &claim.1).await;
                } else {
                    // New worker, once the lease could have been dropped.
                    if let Ok(c) = restarted
                        .claim(&handle, &format!("w{i}"), 3_000, 60_000)
                        .await
                    {
                        let _ = f_drive(&rt, &c).await;
                    }
                    let _ = store;
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap().unwrap();
    }
    for t in ticks {
        t.await.unwrap();
    }
    assert_eq!(
        sends(&f),
        before,
        "settle or concurrent ticks caused a send"
    );
    let held = restarted.get(&f.handle).await.unwrap();
    assert_eq!(held.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
    let done = f.op(&*restarted).await;
    assert!(done.settled && done.recovery.is_some());

    // Old claim holder: its fence fails after the settle; it cannot send.
    f.clock.set(5_000);
    let old = f.runtime(store.clone()).drive(&a).await;
    assert!(matches!(old, Err(Error::OwnershipLost)), "{old:?}");
    // Restarts, any number of ticks: still parked, still no send.
    for i in 0..3u64 {
        let now = 100_000 + i * DAY;
        f.clock.set(now);
        let c = restarted
            .claim(&f.handle, &format!("restart-{i}"), now, 60_000)
            .await
            .unwrap();
        let r = f.runtime(restarted.clone()).drive(&c).await.unwrap();
        assert_eq!(r.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
        // Even a worker that bypasses the driver is refused new work by the store.
        assert_eq!(restarted.check(&c, now, true).await, Err(Error::Closed));
        assert_eq!(sends(&f), before);
    }

    // The explicit, separate owner action resumes; only then does the Run send again.
    // All maintenance claims above must have expired before an owner can resume.
    assert!(
        resume(&*restarted, &f.handle, 200_000 + 3 * DAY)
            .await
            .is_ok()
    );
    f.clock.set(200_000 + 3 * DAY);
    let now = 200_000 + 3 * DAY;
    let c = restarted
        .claim(&f.handle, "resumed", now, 60_000)
        .await
        .unwrap();
    let r = f.runtime(restarted.clone()).drive(&c).await.unwrap();
    assert_eq!(r.state, RunState::Terminal(Terminal::Succeeded));
    assert_eq!(sends(&f), (1, 2), "exactly the next model call, no image");
}
async fn f_drive<S: ControlStore + 'static>(rt: &Rt<S>, c: &Claim) -> Result<RunRecord> {
    rt.drive(c).await
}

pub async fn shared_allowance(
    first: &impl models::AllowanceLedger,
    second: &impl models::AllowanceLedger,
) {
    use models::AllowanceDebit;
    let mut a = AllowanceDebit {
        allowance: "fixture-monthly-quota".into(),
        scope: "provider-account-1".into(),
        period: "2026-11".into(),
        receipt: "first-attempt".into(),
        limit: 100,
        quantity: 80,
    };
    let mut b = AllowanceDebit {
        receipt: "second-attempt".into(),
        ..a.clone()
    };
    let (used_a, used_b) = tokio::join!(first.consume_allowance(&a), second.consume_allowance(&b),);
    let (used_a, used_b) = (used_a.unwrap(), used_b.unwrap());
    assert!(matches!((used_a, used_b), (80, 20) | (20, 80)));
    assert_eq!(second.consume_allowance(&a).await, Ok(used_a));
    assert_eq!(first.consume_allowance(&b).await, Ok(used_b));
    a.quantity += 1;
    assert_eq!(first.consume_allowance(&a).await, Err(Error::Conflict));
    a.quantity -= 1;
    a.limit += 1;
    assert_eq!(first.consume_allowance(&a).await, Err(Error::Conflict));
    a.limit -= 1;
    a.period = "2026-12".into();
    assert_eq!(second.consume_allowance(&a).await, Ok(80));
    b.scope = "provider-account-2".into();
    assert_eq!(first.consume_allowance(&b).await, Ok(80));
}

/// Certified account-wide BYOK evidence settles with the same provider receipt.
pub async fn managed_allowance_settlement(
    first: &impl ControlStore,
    second: &impl ControlStore,
    fail_next: impl FnOnce(),
) {
    let model = models::resolve_binding(
        "openrouter/meta-llama/llama-3.1-8b-instruct",
        models::OperationKind::Completion,
        Some("deepinfra-byok"),
    )
    .unwrap();
    let pricing = model.pricing();
    let account = first
        .create_account("tenant", Amount::new(100_000, 1_000), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new(
            "tenant",
            "byok-settlement",
            account.clone(),
            "",
        ))
        .await
        .unwrap();
    let claim = first.claim(&run, "worker", 1, 1000).await.unwrap();
    let mut request = DispatchRequest::new(
        "generation-1",
        OperationKind::Model,
        model.id(),
        json!({}),
        pricing.estimate(1000, 100).unwrap(),
    );
    request.pricing = Some(Box::new(pricing.clone()));
    let reserve = request.reserve;
    let op = first.begin(&claim, request.clone(), 2).await.unwrap();
    let mut usage = Usage {
        model: model.wire_model().into(),
        input: Some(1000),
        output: Some(100),
        ..Usage::default()
    };
    // $0.000024 at the list price, $0.000012 of certified available
    // allowance, and a 5% fee on the remainder rounds to one micro-USD.
    pricing
        .record_openrouter_charge(
            &mut usage,
            "DeepInfra",
            &json!({
                "is_byok": true, "cost": 0.0000006,
                "cost_details": {"upstream_inference_cost": 0.000024}
            }),
        )
        .unwrap();
    pricing.record_cost(&mut usage);
    usage.provider_allowance = Some(Box::new(models::ProviderAllowanceEvidence {
        provider: "openrouter".into(),
        account: "provider-account".into(),
        receipt: "gen-first".into(),
        period_start_ms: 0,
        period_end_ms: 30 * DAY,
        charged_at_ms: 4,
        initial_pico_usd: 12_000_000,
    }));
    let completed = |usage: Usage| ExternalResult::Applied {
        output: json!({}),
        usage,
        external_id: Some("gen-first".into()),
        physical_evidence: None,
    };
    assert_eq!(
        first
            .record(&claim, &op.id, completed(usage.clone()), 4)
            .await,
        Err(Error::Conflict)
    );
    first.mark_sent(&claim, &op.id, 3).await.unwrap();

    let mut invalid = usage.clone();
    invalid.provider_allowance.as_mut().unwrap().charged_at_ms = 30 * DAY;
    assert_eq!(
        first.record(&claim, &op.id, completed(invalid), 4).await,
        Err(Error::Conflict)
    );
    assert_eq!(second.account(&account).await.unwrap().reserved, reserve);

    first
        .observe_result(&claim, &op.id, completed(usage.clone()), 4)
        .await
        .unwrap();
    fail_next();
    assert_eq!(
        first
            .record(&claim, &op.id, completed(usage.clone()), 4)
            .await,
        Err(Error::Storage)
    );
    assert_eq!(second.account(&account).await.unwrap().reserved, reserve);
    let observed = second.operation(&run, &request.key).await.unwrap().unwrap();
    let saved = observed.saved_settlement_result().unwrap().unwrap().clone();
    assert_eq!(saved, completed(usage.clone()));
    second.record(&claim, &op.id, saved, 5).await.unwrap();
    first
        .record(&claim, &op.id, completed(usage.clone()), 6)
        .await
        .unwrap();
    assert_eq!(
        first.account(&account).await.unwrap().used,
        Amount::new(1100, 25)
    );
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::default()
    );

    request.key = "generation-2".into();
    let next = second.begin(&claim, request.clone(), 7).await.unwrap();
    second.mark_sent(&claim, &next.id, 8).await.unwrap();
    usage.provider_allowance.as_mut().unwrap().charged_at_ms = 9;
    assert_eq!(
        second
            .record(&claim, &next.id, completed(usage.clone()), 9)
            .await,
        Err(Error::Conflict)
    );
    usage.provider_allowance.as_mut().unwrap().receipt = "gen-second".into();
    let next_result = |usage| ExternalResult::Applied {
        output: json!({}),
        usage,
        external_id: Some("gen-second".into()),
        physical_evidence: None,
    };
    // The allowance is exhausted, so a second attestation with the lower fee
    // conflicts and rolls back, including the new receipt.
    assert_eq!(
        second
            .record(&claim, &next.id, next_result(usage.clone()), 9)
            .await,
        Err(Error::Conflict)
    );
    pricing
        .record_openrouter_charge(
            &mut usage,
            "DeepInfra",
            &json!({
                "is_byok": true, "cost": 0.0000012,
                "cost_details": {"upstream_inference_cost": 0.000024}
            }),
        )
        .unwrap();
    pricing.record_cost(&mut usage);
    second
        .record(&claim, &next.id, next_result(usage), 9)
        .await
        .unwrap();
    assert_eq!(
        first.account(&account).await.unwrap().used,
        Amount::new(2200, 51)
    );
}

/// An extension holds only its incremental reservation and has one successor
/// per confirmed lease, even across reopened stores.
pub async fn dependent_resource_extension<S: ControlStore>(first: Arc<S>, second: Arc<S>) {
    let clock = TestClock::default();
    let runtime = Runtime {
        store: second.clone(),
        model: FakeModel::scripted(vec![]),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let account = first
        .create_account("tenant", Amount::new(1000, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("tenant", "resource-extension", account.clone(), "");
    spec.budget = ReservationPolicy::EndRun;
    let run = first.start(spec).await.unwrap();
    let claim = first.claim(&run, "worker", 1, 1000).await.unwrap();
    let base = DispatchRequest::new(
        "create",
        OperationKind::Tool,
        "provider-cache",
        json!({}),
        Amount::new(0, 30),
    );
    let base = first.begin(&claim, base, 2).await.unwrap();
    first.mark_sent(&claim, &base.id, 3).await.unwrap();
    let receipt = |id: &str, expiry, cost| ExternalResult::Applied {
        output: json!({}),
        usage: Usage {
            resource_expires_at_ms: Some(expiry),
            ..Usage::measured(0, 0, cost)
        },
        external_id: Some(id.into()),
        physical_evidence: None,
    };
    first
        .record(&claim, &base.id, receipt("cache-a", 25, 30), 4)
        .await
        .unwrap();

    let make_request = |cost| {
        DispatchRequest::extend_resource(&base, "cache-a", 25, 50, json!({}), Amount::new(0, cost))
    };
    let over_budget = make_request(71);
    clock.set(5);
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                over_budget.clone(),
                "extend",
                |_| async { panic!("extension sent after reservation denial") },
                |_| async { panic!("extension looked up after reservation denial") },
            )
            .await,
        Err(Error::ReservationDenied)
    );
    assert_eq!(
        second.operation(&run, &over_budget.key).await.unwrap(),
        None
    );
    assert_eq!(
        second.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    let request = make_request(40);
    let mut wrong = request.clone();
    wrong.extension.as_mut().unwrap().resource_id = "cache-b".into();
    assert_eq!(first.begin(&claim, wrong, 6).await, Err(Error::Conflict));

    let op = second.begin(&claim, request.clone(), 6).await.unwrap();
    assert_eq!(first.begin(&claim, request.clone(), 7).await.unwrap(), op);
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::new(0, 40)
    );
    assert_eq!(
        first.begin(&claim, make_request(20), 7).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        second
            .record(&claim, &op.id, receipt("cache-a", 50, 39), 7)
            .await,
        Err(Error::Conflict)
    );
    clock.set(8);
    let result = runtime
        .dispatch(
            &claim,
            request.clone(),
            "extend",
            |context| {
                let (id, first, account) = (&op.id, &first, &account);
                async move {
                    assert_eq!(&context.operation, id);
                    assert_eq!(
                        first.account(account).await.unwrap().reserved,
                        Amount::new(0, 40)
                    );
                    Ok(receipt("cache-b", 50, 39))
                }
            },
            |_| async { panic!("first send looked up the extension") },
        )
        .await
        .unwrap();
    assert_eq!(
        result.ambiguity().map(AmbiguousOutcome::reason),
        Some(AmbiguityReason::ResponseIdentityUnverified),
    );
    assert_eq!(
        second.mark_sent(&claim, &op.id, 8).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::new(0, 40)
    );
    let confirmed = receipt("cache-a", 50, 39);
    clock.set(10);
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request,
                "extend",
                |_| async { panic!("recovery resent the extension") },
                |_| async { Ok(Lookup::Found(confirmed.clone())) },
            )
            .await,
        Ok(confirmed.clone())
    );
    first.record(&claim, &op.id, confirmed, 11).await.unwrap();
    assert_eq!(
        first.account(&account).await.unwrap().used,
        Amount::new(0, 69)
    );
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::default()
    );

    let updated = first
        .operation(&run, &op.request.key)
        .await
        .unwrap()
        .unwrap();
    let next = DispatchRequest::extend_resource(
        &updated,
        "cache-a",
        50,
        60,
        json!({}),
        Amount::new(0, 10),
    );
    let next = first.begin(&claim, next, 12).await.unwrap();
    assert_eq!(
        second.mark_sent(&claim, &next.id, 50).await,
        Err(Error::Deadline)
    );
    clock.set(50);
    assert!(matches!(runtime.dispatch(
        &claim, next.request, "extend",
        |_| async { panic!("expired extension sent") },
        |_| async { panic!("unsent extension looked up") },
    ).await.unwrap(), ExternalResult::Failed { code, .. } if code == "RESOURCE_LEASE_EXPIRED"));
    assert_eq!(
        second.account(&account).await.unwrap().reserved,
        Amount::default()
    );
}
