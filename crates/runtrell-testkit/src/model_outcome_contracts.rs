// SPDX-License-Identifier: Apache-2.0
use crate::SendBody;
use crate::*;
use runtrell::test_outcomes::{ExpectedOutcome, OutcomeException, expect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryCase {
    Disabled,
    Lookup,
    Replace,
    ReplaceWithSharedBudgetSwitch,
    ReplaceAndPurge,
    ReplaceAndPurgeWithSharedBudgetSwitch,
    ReplaceAndPurgeAfterOwnerSettlement,
    PurgeWithoutConsent,
    PurgeWithoutAncestorConsent,
    FailedReplacement,
    DelayedTakeover,
    UnqueryableReceipt,
    Budget,
    Deadline,
    Cancel,
    LostAgain,
}

struct RecoveryPolicy {
    allow_retry: bool,
    shared_account: Option<String>,
}
impl Policy for RecoveryPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn allow_model_outcome_retry(&self, _: &RunRecord, _: &DispatchRequest) -> bool {
        self.allow_retry
    }

    async fn shared_budget_accounts(
        &self,
        _: &RunRecord,
        request: &DispatchRequest,
        _: u64,
    ) -> Result<SharedBudgetSelection> {
        Ok(SharedBudgetSelection {
            accounts: self
                .shared_account
                .iter()
                .filter(|_| request.key == "model:4")
                .cloned()
                .collect(),
            window: None,
        })
    }
}

#[derive(Clone)]
struct InterruptedModel {
    calls: Arc<AtomicU64>,
    lookups: Arc<AtomicU64>,
    interrupted: Arc<tokio::sync::Notify>,
    case: RecoveryCase,
    late_result: Arc<AtomicBool>,
}
impl InterruptedModel {
    fn decision() -> ExternalResult {
        Self::reply(FakeModel::decision(json!({"decision": "answered"})))
    }

    fn reply(reply: ModelReply) -> ExternalResult {
        let mut usage = Usage::measured(3, 1, 4);
        usage.model = "fake".into();
        usage.cached = Some(0);
        ExternalResult::Applied {
            output: serde_json::to_value(reply).unwrap(),
            usage,
            external_id: None,
            physical_evidence: None,
        }
    }
}
impl ModelPort for InterruptedModel {
    fn limits(&self) -> ModelLimits {
        FakeModel::default().limits()
    }

    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        FakeModel::default().input_upper_bound(request)
    }

    async fn invoke(
        &self,
        context: &ToolContext,
        _: PreparedModelRequest,
    ) -> Result<ExternalResult> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        match n {
            0..=2 => Ok(Self::reply(FakeModel::calls(vec![ToolCall {
                id: format!("read-{n}"),
                name: "read".into(),
                arguments: json!({"effect_key": n.to_string()}),
            }]))),
            3 if self.case == RecoveryCase::UnqueryableReceipt => Ok(ExternalResult::Accepted {
                external_id: "accepted-by-provider".into(),
            }),
            3 => {
                self.interrupted.notify_one();
                std::future::pending().await
            }
            4 => {
                assert_eq!(context.attempt, 2);
                if self.case == RecoveryCase::DelayedTakeover {
                    assert_eq!(context.deadline, Some(81_000));
                }
                if self.case == RecoveryCase::FailedReplacement {
                    Ok(ExternalResult::Failed {
                        code: "REPLACEMENT_FAILED".into(),
                        usage: Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
                        repair_hint: None,
                        retry_after: None,
                        provider_diagnostic: None,
                        physical_evidence: None,
                    })
                } else if self.case == RecoveryCase::LostAgain {
                    Ok(ExternalResult::ambiguous(
                        AmbiguityEvidence::InvocationStarted,
                        AmbiguityReason::ResponseLost,
                    ))
                } else {
                    let mut result = Self::decision();
                    if self.case == RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement
                        && let ExternalResult::Applied { usage, .. } = &mut result
                    {
                        usage.micro_usd = None;
                    }
                    Ok(result)
                }
            }
            _ => panic!("unexpected model send"),
        }
    }

    async fn lookup(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
        let n = self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(if self.late_result.load(Ordering::SeqCst) {
            Lookup::Found(Self::reply(FakeModel::decision(
                json!({"decision": "late"}),
            )))
        } else if self.case == RecoveryCase::UnqueryableReceipt {
            Lookup::Unavailable(LookupFailure::Rejected(if n == 0 { 503 } else { 410 }))
        } else if self.case == RecoveryCase::Lookup {
            if n == 0 {
                Lookup::Pending
            } else {
                Lookup::Found(Self::decision())
            }
        } else {
            Lookup::Unknown
        })
    }
}

pub async fn recover_model_outcome<S: ControlStore + 'static>(
    store: Arc<S>,
    successor: Arc<S>,
    case: RecoveryCase,
) {
    let consent = AccountPolicy {
        continue_with_unknown: true,
        settle_superseded_model_at_reservation: matches!(
            case,
            RecoveryCase::ReplaceAndPurge
                | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
                | RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement
                | RecoveryCase::PurgeWithoutAncestorConsent
                | RecoveryCase::LostAgain
                | RecoveryCase::FailedReplacement
        ),
        ..AccountPolicy::default()
    };
    let parent = store
        .create_account_with_policy(
            "t",
            Amount::new(
                if case == RecoveryCase::Budget {
                    40
                } else {
                    10_000
                },
                10_000,
            ),
            None,
            AccountPolicy {
                settle_superseded_model_at_reservation: consent
                    .settle_superseded_model_at_reservation
                    && case != RecoveryCase::PurgeWithoutAncestorConsent,
                ..consent.clone()
            },
        )
        .await
        .unwrap();
    let account = store
        .create_account_with_policy(
            "t",
            Amount::new(10_000, 10_000),
            Some(parent.clone()),
            consent,
        )
        .await
        .unwrap();
    let mut spec = RunSpec::new(
        "t",
        &format!("model-outcome-{case:?}"),
        account.clone(),
        "judge",
    );
    spec.deadline = Some(if case == RecoveryCase::Deadline {
        20
    } else if case == RecoveryCase::DelayedTakeover {
        81_000
    } else {
        30_000
    });
    if matches!(
        case,
        RecoveryCase::ReplaceAndPurge
            | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
            | RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement
            | RecoveryCase::PurgeWithoutConsent
            | RecoveryCase::PurgeWithoutAncestorConsent
    ) {
        spec.transcript = TranscriptPolicy::PurgeOnSuccess;
    }
    if case == RecoveryCase::Budget {
        spec.budget = ReservationPolicy::Shrink {
            min_output_budget_tokens: 1,
        };
    }
    let run = store.start(spec).await.unwrap();
    let (old_shared, new_shared) = if matches!(
        case,
        RecoveryCase::ReplaceWithSharedBudgetSwitch
            | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
    ) {
        let limit = Amount::new(10_000, 10_000);
        let original = store
            .create_account_with_policy(
                "t",
                limit,
                None,
                AccountPolicy {
                    settle_superseded_model_at_reservation: case
                        == RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch,
                    ..AccountPolicy::default()
                },
            )
            .await
            .unwrap();
        let replacement = store.create_account("t", limit, None).await.unwrap();
        (Some(original), Some(replacement))
    } else {
        (None, None)
    };
    let clock = TestClock::default();
    let model = InterruptedModel {
        calls: Arc::default(),
        lookups: Arc::default(),
        interrupted: Arc::default(),
        late_result: Arc::default(),
        case,
    };
    let tool = BusinessTool::new("read");
    let runtime = |store, shared_account| Runtime {
        store,
        model: model.clone(),
        policy: RecoveryPolicy {
            allow_retry: case != RecoveryCase::Disabled,
            shared_account,
        },
        clock: clock.clone(),
        tools: vec![tool.clone()],
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let takeover_at = if case == RecoveryCase::DelayedTakeover {
        61_000
    } else {
        20
    };
    let claim = store.claim(&run, "first", 0, takeover_at).await.unwrap();
    let first = runtime(store.clone(), old_shared.clone());
    let accepted = case == RecoveryCase::UnqueryableReceipt;
    if accepted {
        assert!(matches!(
            first.drive(&claim).await.unwrap().state,
            RunState::Waiting(_)
        ));
    } else {
        tokio::select! {
            biased;
            result = first.drive(&claim) => panic!("expected interruption at model send, got {result:?}"),
            () = model.interrupted.notified() => {}
        }
    }
    assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 3);
    let before = store.account(&account).await.unwrap();
    let original = store.operation(&run, "model:4").await.unwrap().unwrap();
    assert_eq!(
        original.state,
        if accepted {
            OperationState::Accepted
        } else {
            OperationState::Sent
        }
    );
    assert!(before.reserved.tokens > 0);
    if let (Some(old), Some(new)) = (&old_shared, &new_shared) {
        assert_eq!(store.account(old).await.unwrap().reserved, before.reserved);
        assert_eq!(
            store.account(new).await.unwrap().reserved,
            Amount::default()
        );
    }
    if case == RecoveryCase::Cancel {
        store.cancel(&run, "operator cancelled").await.unwrap();
    }

    clock.set(takeover_at);
    let mut next = successor
        .claim(&run, "replacement", takeover_at, 20_000)
        .await
        .unwrap();
    let restarted = runtime(successor.clone(), new_shared.clone());
    let mut result = restarted.drive(&next).await.unwrap();
    if accepted {
        assert!(matches!(result.state, RunState::Waiting(_)));
        assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    }
    if case == RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement {
        assert_eq!(result.state, RunState::Waiting(OPERATOR_ACTION_WAIT.into()));
        let replacement = successor.operation(&run, "model:4").await.unwrap().unwrap();
        let Some(ExternalResult::Applied { usage, .. }) = replacement.result else {
            panic!("expected replacement with incomplete usage");
        };
        successor
            .settle_recovered(
                &run,
                &replacement.id,
                SettlementRecovery {
                    basis: "verified-usage".into(),
                    price: model.limits().price,
                    usage,
                },
                crate::owner_contracts::command("replacement-usage"),
                clock.now(),
            )
            .await
            .unwrap();
        let held = successor.get(&run).await.unwrap();
        successor
            .resume_held(
                &run,
                held.revision,
                crate::owner_contracts::command("resume-replacement"),
                clock.now(),
            )
            .await
            .unwrap();
        next = successor
            .claim(&run, "resumed", clock.now(), 20_000)
            .await
            .unwrap();
        result = restarted.drive(&next).await.unwrap();
    }
    if matches!(result.state, RunState::Waiting(_)) {
        clock.set(1_020);
        result = restarted.drive(&next).await.unwrap();
    }
    let replacement_sent = matches!(
        case,
        RecoveryCase::Replace
            | RecoveryCase::ReplaceWithSharedBudgetSwitch
            | RecoveryCase::ReplaceAndPurge
            | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
            | RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement
            | RecoveryCase::PurgeWithoutConsent
            | RecoveryCase::PurgeWithoutAncestorConsent
            | RecoveryCase::FailedReplacement
            | RecoveryCase::DelayedTakeover
            | RecoveryCase::UnqueryableReceipt
            | RecoveryCase::LostAgain
    );
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        if replacement_sent { 5 } else { 4 }
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 3);
    let operations = successor.list_operations(&run).await.unwrap();
    let tool_operations: Vec<_> = operations
        .iter()
        .filter(|op| op.request.kind == OperationKind::Tool)
        .collect();
    assert_eq!(tool_operations.len(), 3);
    assert!(tool_operations.iter().all(|op| op.send_count == 1));
    let latest = successor.operation(&run, "model:4").await.unwrap().unwrap();
    assert_eq!(latest.request.attempt, if replacement_sent { 2 } else { 1 });
    let after = successor.account(&account).await.unwrap();
    assert_eq!(
        after.reserved,
        successor.account(&parent).await.unwrap().reserved
    );
    let ambiguity = || {
        OutcomeException::unresolved(
            "model:4",
            OperationKind::Model,
            AmbiguityReason::RecoveryUnconfirmed,
        )
    };
    let terminal_unknown = match case {
        RecoveryCase::Lookup
        | RecoveryCase::ReplaceAndPurge
        | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
        | RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement
        | RecoveryCase::Replace
        | RecoveryCase::ReplaceWithSharedBudgetSwitch
        | RecoveryCase::DelayedTakeover
        | RecoveryCase::UnqueryableReceipt => {
            assert_eq!(result.state, RunState::Terminal(Terminal::Succeeded));
            false
        }
        RecoveryCase::Deadline => {
            assert_eq!(result.state, RunState::Terminal(Terminal::DeadlineReached));
            false
        }
        RecoveryCase::Cancel => {
            assert!(matches!(
                result.state,
                RunState::Terminal(Terminal::Cancelled(_))
            ));
            false
        }
        RecoveryCase::Budget => {
            let RunState::Terminal(Terminal::BudgetReached(reason)) = &result.state else {
                panic!("expected a budget terminal for the extra attempt");
            };
            assert!(reason.contains("cannot safely reserve"));
            false
        }
        RecoveryCase::PurgeWithoutConsent | RecoveryCase::PurgeWithoutAncestorConsent => {
            assert_eq!(
                result.state,
                RunState::Waiting("external reconciliation".into())
            );
            false
        }
        RecoveryCase::FailedReplacement => {
            let RunState::Terminal(Terminal::OutcomeUnknown(reason)) = &result.state else {
                panic!("expected terminal after failed replacement");
            };
            assert_eq!(reason, "model outcome recovery: REPLACEMENT_FAILED");
            true
        }
        RecoveryCase::Disabled | RecoveryCase::LostAgain => {
            assert!(matches!(
                result.state,
                RunState::Terminal(Terminal::OutcomeUnknown(_))
            ));
            true
        }
    };
    let exceptions = match case {
        RecoveryCase::ReplaceAndPurge
        | RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch
        | RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement => {
            assert!(result.transcript_purged());
            assert_eq!(result.settlement, Progress::Confirmed);
            assert!(result.settlement_retry.is_none());
            let original = operations.iter().find(|op| op.id == original.id).unwrap();
            assert_eq!(original.state, OperationState::Unknown);
            assert!(original.settled && !original.unknown_usage);
            assert!(original.request.input.is_null());
            model.late_result.store(true, Ordering::SeqCst);
            let lookups = model.lookups.load(Ordering::SeqCst);
            restarted.reconcile(&next).await.unwrap();
            assert_eq!(model.lookups.load(Ordering::SeqCst), lookups);
            for id in [&account, &parent] {
                let balance = successor.account(id).await.unwrap();
                assert_eq!(balance.unknown, 0);
                assert_eq!(balance.reserved, Amount::default());
                assert_eq!(
                    balance.used,
                    Amount::new(16, 16).checked_add(before.reserved).unwrap()
                );
            }
            if let (Some(old), Some(new)) = (&old_shared, &new_shared) {
                for (id, used) in [(old, before.reserved), (new, Amount::new(4, 4))] {
                    let balance = successor.account(id).await.unwrap();
                    assert_eq!(balance.reserved, Amount::default());
                    assert_eq!(balance.used, used);
                    assert_eq!(balance.unknown, 0);
                }
            }
            vec![OutcomeException {
                unknown_usage: false,
                unsettled: false,
                ..ambiguity()
            }]
        }
        RecoveryCase::Lookup => {
            assert_eq!(after.reserved, Amount::default());
            vec![]
        }
        RecoveryCase::Deadline | RecoveryCase::Cancel => {
            assert_eq!(after.reserved, before.reserved);
            vec![OutcomeException::unsettled(
                "model:4",
                OperationKind::Model,
                OperationState::Sent,
            )]
        }
        RecoveryCase::Budget => {
            assert_eq!(after.reserved, before.reserved);
            assert!(!latest.settled);
            let before_lookup = model.lookups.load(Ordering::SeqCst);
            model.late_result.store(true, Ordering::SeqCst);
            restarted.reconcile(&next).await.unwrap();
            assert_eq!(model.lookups.load(Ordering::SeqCst), before_lookup + 1);
            assert_eq!(model.calls.load(Ordering::SeqCst), 4);
            assert_eq!(successor.get(&run).await.unwrap().state, result.state);
            for id in [&account, &parent] {
                let totals = successor.account(id).await.unwrap();
                assert_eq!(totals.reserved, Amount::default());
                assert_eq!(totals.used, Amount::new(16, 16));
            }
            vec![]
        }
        RecoveryCase::LostAgain => {
            assert_eq!(
                after.reserved,
                before.reserved.checked_add(before.reserved).unwrap()
            );
            vec![
                ambiguity(),
                OutcomeException::unresolved(
                    "model:4",
                    OperationKind::Model,
                    AmbiguityReason::ResponseLost,
                )
                .at_attempt(2),
            ]
        }
        RecoveryCase::Replace
        | RecoveryCase::ReplaceWithSharedBudgetSwitch
        | RecoveryCase::DelayedTakeover
        | RecoveryCase::UnqueryableReceipt => {
            assert_eq!(after.reserved, before.reserved);
            if let (Some(old), Some(new)) = (&old_shared, &new_shared) {
                let original = successor.account(old).await.unwrap();
                let replacement = successor.account(new).await.unwrap();
                assert_eq!(original.reserved, before.reserved);
                assert_eq!(original.used, Amount::default());
                assert_eq!(original.unknown, 1);
                assert_eq!(replacement.reserved, Amount::default());
                assert_eq!(replacement.used, Amount::new(4, 4));
                assert_eq!(replacement.unknown, 0);
            }
            let captured = result.completion.clone().expect("output committed");
            let output = result.output.clone();
            model.late_result.store(true, Ordering::SeqCst);
            restarted.reconcile(&next).await.unwrap();
            assert_eq!(
                successor.get(&run).await.unwrap().completion,
                Some(captured)
            );
            assert_eq!(successor.get(&run).await.unwrap().output, output);
            let reconciled = successor.account(&account).await.unwrap();
            assert_eq!(reconciled.reserved, Amount::default());
            assert_eq!(reconciled.used, Amount::new(20, 20));
            if let (Some(old), Some(new)) = (&old_shared, &new_shared) {
                for id in [old, new] {
                    let balance = successor.account(id).await.unwrap();
                    assert_eq!(balance.reserved, Amount::default());
                    assert_eq!(balance.used, Amount::new(4, 4));
                    assert_eq!(balance.unknown, 0);
                }
            }
            vec![]
        }
        _ => {
            assert_eq!(after.reserved, before.reserved);
            vec![ambiguity()]
        }
    };
    if !exceptions.is_empty() {
        expect(
            &run,
            ExpectedOutcome {
                exceptions,
                terminal_unknown,
                operator_wait: false,
            },
        );
    }
}

struct RejectedModel {
    usage: Usage,
    status: u16,
    retryable: bool,
    sends: AtomicU64,
}

impl ModelPort for RejectedModel {
    fn limits(&self) -> ModelLimits {
        FakeModel::default().limits()
    }

    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        FakeModel::default().input_upper_bound(request)
    }

    async fn invoke(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<ExternalResult> {
        if self.sends.fetch_add(1, Ordering::SeqCst) > 0 {
            assert!(self.retryable);
            return Ok(InterruptedModel::decision());
        }
        Ok(ExternalResult::Failed {
            physical_evidence: None,
            code: format!("HTTP_{}", self.status),
            usage: self.usage.clone(),
            repair_hint: None,
            retry_after: self.retryable.then_some(1_000),
            provider_diagnostic: Some(ProviderDiagnostic {
                phase: ProviderFailurePhase::HttpError,
                send_certainty: ProviderSendCertainty::Sent,
                http_status: Some(self.status),
                provider_type: None,
                provider_code: None,
                provider_param: None,
                request_id: None,
            }),
        })
    }

    async fn lookup(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
}

pub async fn model_http_rejection<S: ControlStore + 'static>(store: Arc<S>) {
    use runtrell::test_outcomes::expect_operations;

    for (name, status, usage, initial_used, retryable) in [
        ("plain-400", 400, Usage::default(), 0, false),
        (
            "measured-400",
            400,
            Usage {
                model: "fake".into(),
                cached: Some(0),
                ..Usage::measured(3, 1, 4)
            },
            4,
            false,
        ),
        (
            "nonbillable-400",
            400,
            Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
            0,
            false,
        ),
        ("retryable-429", 429, Usage::default(), 0, true),
        ("retryable-503", 503, Usage::default(), 0, true),
    ] {
        let unresolved = usage.amount().is_err();
        let account = store
            .create_account_with_policy(
                "t",
                Amount::new(10_000, 10_000),
                None,
                AccountPolicy {
                    continue_with_unknown: retryable,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new("t", name, account.clone(), "judge"))
            .await
            .unwrap();
        let claim = store.claim(&run, "worker", 0, 10_000).await.unwrap();
        let clock = TestClock::default();
        let runtime = Runtime {
            store: store.clone(),
            model: RejectedModel {
                usage,
                status,
                retryable,
                sends: AtomicU64::default(),
            },
            tools: Vec::<BusinessTool>::new(),
            clock: clock.clone(),
            policy: RecoveryPolicy {
                allow_retry: false,
                shared_account: None,
            },
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        if unresolved {
            expect_operations(
                &run,
                [OutcomeException::unresolved_usage(
                    "model:1",
                    OperationKind::Model,
                    OperationState::Failed,
                    UsageIssue::Missing,
                )],
            );
        }
        let result = runtime.drive(&claim).await.unwrap();
        let first = store.operation(&run, "model:1").await.unwrap().unwrap();
        assert_eq!(first.state, OperationState::Failed, "{name}");
        assert_eq!(first.settled, !unresolved, "{name}");
        assert_eq!(first.unknown_usage, unresolved, "{name}");
        let totals = store.account(&account).await.unwrap();
        assert_eq!(
            totals.used,
            Amount::new(initial_used, initial_used),
            "{name}"
        );
        assert_eq!(
            totals.reserved,
            if unresolved {
                first.request.reserve
            } else {
                Amount::default()
            },
            "{name}"
        );
        if retryable {
            assert!(matches!(result.state, RunState::Waiting(_)), "{name}");
            clock.set(1_000);
            assert_eq!(
                runtime.drive(&claim).await.unwrap().state,
                RunState::Terminal(Terminal::Succeeded),
                "{name}"
            );
            assert_eq!(
                store.account(&account).await.unwrap().reserved,
                totals.reserved,
                "{name}"
            );
        } else {
            assert_eq!(
                result.state,
                RunState::Terminal(Terminal::Failed("invalid input: HTTP_400".into())),
                "{name}"
            );
        }
        assert_eq!(
            runtime.model.sends.load(Ordering::SeqCst),
            if retryable { 2 } else { 1 },
            "{name}"
        );
    }
}

/// Exercise reservation accounting independently of model request preparation.
pub async fn superseded_reservation_accounting(
    store: &impl ControlStore,
    fail_next: impl FnOnce(),
) {
    let policy = AccountPolicy {
        continue_with_unknown: true,
        settle_superseded_model_at_reservation: true,
        ..AccountPolicy::default()
    };
    let parent = store
        .create_account_with_policy("t", Amount::new(10_000, 10_000), None, policy.clone())
        .await
        .unwrap();
    let account = store
        .create_account_with_policy(
            "t",
            Amount::new(10_000, 10_000),
            Some(parent.clone()),
            policy,
        )
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "superseded-reservation",
            account.clone(),
            "",
        ))
        .await
        .unwrap();
    let old_claim = store.claim(&run, "original", 1, 4).await.unwrap();
    let model = models::resolve_binding(
        "openrouter/meta-llama/llama-3.1-8b-instruct",
        models::OperationKind::Completion,
        Some("deepinfra-byok"),
    )
    .unwrap();
    let pricing = model.pricing();
    let reserve = pricing.estimate(1000, 100).unwrap();
    let mut request = DispatchRequest::new(
        "generation",
        OperationKind::Model,
        model.id(),
        json!({}),
        reserve,
    );
    request.quantities.insert("requests".into(), 3);
    request.pricing = Some(Box::new(pricing.clone()));
    let original = store.begin(&old_claim, request.clone(), 2).await.unwrap();
    store.mark_sent(&old_claim, &original.id, 3).await.unwrap();
    let ambiguity = ExternalResult::ambiguous(
        AmbiguityEvidence::DispatchRecorded,
        AmbiguityReason::RecoveryUnconfirmed,
    );
    store
        .record(&old_claim, &original.id, ambiguity.clone(), 4)
        .await
        .unwrap();
    let claim = store.claim(&run, "replacement", 5, 1000).await.unwrap();
    request.attempt = 2;
    request.outcome_retry = true;
    let replacement = store.begin(&claim, request.clone(), 5).await.unwrap();
    store.mark_sent(&claim, &replacement.id, 6).await.unwrap();
    let mut usage = Usage {
        model: model.wire_model().into(),
        input: Some(1000),
        output: Some(100),
        quantities: [("requests".into(), 1)].into(),
        ..Usage::default()
    };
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
        receipt: "replacement".into(),
        period_start_ms: 0,
        period_end_ms: 30 * 86_400_000,
        charged_at_ms: 6,
        initial_pico_usd: 12_000_000,
    }));
    let billed = usage.amount().unwrap();
    let applied = ExternalResult::Applied {
        output: json!({}),
        usage,
        external_id: Some("replacement".into()),
        physical_evidence: None,
    };
    fail_next();
    assert!(
        store
            .record(&claim, &replacement.id, applied.clone(), 7)
            .await
            .is_err()
    );
    let after_failure = store.list_operations(&run).await.unwrap();
    assert!(after_failure.iter().all(|attempt| !attempt.settled));
    for id in [&account, &parent] {
        let balance = store.account(id).await.unwrap();
        assert_eq!(balance.unknown, 1);
        assert_eq!(balance.reserved, reserve.checked_add(reserve).unwrap());
        assert_eq!(balance.used, Amount::default());
    }
    for _ in 0..2 {
        store
            .record(&claim, &replacement.id, applied.clone(), 7)
            .await
            .unwrap();
    }
    assert_eq!(
        store
            .record(&old_claim, &original.id, applied.clone(), 8)
            .await,
        Err(Error::OwnershipLost)
    );
    assert_eq!(
        store.record(&claim, &original.id, applied, 8).await,
        Err(Error::Conflict)
    );
    let operations = store.list_operations(&run).await.unwrap();
    let saved = operations.iter().find(|op| op.id == original.id).unwrap();
    assert!(saved.transcript_purge_ready());
    assert_eq!(saved.state, OperationState::Unknown);
    assert_eq!(saved.result, Some(ambiguity));
    assert_eq!(
        store.get(&run).await.unwrap().settlement,
        Progress::Confirmed
    );
    for id in [account, parent] {
        let balance = store.account(&id).await.unwrap();
        assert_eq!(balance.used, reserve.checked_add(billed).unwrap());
        assert_eq!(balance.reserved, Amount::default());
        assert_eq!(balance.unknown, 0);
        assert_eq!(balance.quantity_used["requests"], 4);
        assert_eq!(balance.quantity_reserved["requests"], 0);
    }
    runtrell::test_outcomes::expect_operations(
        &run,
        [OutcomeException {
            unknown_usage: false,
            unsettled: false,
            ..OutcomeException::unresolved(
                "generation",
                OperationKind::Model,
                AmbiguityReason::RecoveryUnconfirmed,
            )
        }],
    );
}

/// What the ledger knows about the replaced attempt when its replacement settles.
#[derive(Clone, Copy, Debug)]
enum Original {
    /// The adapter or recovery stored an unknown outcome.
    Unknown(AmbiguityReason),
    /// An accepted job that the provider no longer has.
    LostJob,
    /// An observation whose usage cannot settle.
    PartialUsage,
    /// An observation whose usage the engine can settle.
    MeasuredUsage,
    /// An account chain without consent, settled by its owner from a partial
    /// observation.
    OwnerSettled,
}

/// The reason after this one. The match is exhaustive, so a new reason cannot
/// be left out of the contract.
fn next_reason(reason: AmbiguityReason) -> Option<AmbiguityReason> {
    use AmbiguityReason::*;
    match reason {
        InteractiveInputRequired => Some(TransportAfterPossibleWrite),
        TransportAfterPossibleWrite => Some(ResponseLost),
        ResponseLost => Some(ResponseDecode),
        ResponseDecode => Some(ResponseByteLimit),
        ResponseByteLimit => Some(ResponseIdentityUnverified),
        ResponseIdentityUnverified => Some(InvocationInterrupted),
        InvocationInterrupted => Some(ReceiptCommitUnconfirmed),
        ReceiptCommitUnconfirmed => Some(RecoveryUnconfirmed),
        RecoveryUnconfirmed => None,
    }
}

/// The unknown outcome stored for a reason, with evidence that fits it.
fn unknown_for(reason: AmbiguityReason) -> ExternalResult {
    match reason {
        AmbiguityReason::RecoveryUnconfirmed => ExternalResult::ambiguous(
            AmbiguityEvidence::DispatchRecorded,
            AmbiguityReason::RecoveryUnconfirmed,
        ),
        AmbiguityReason::ReceiptCommitUnconfirmed => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptWriteAttempted,
            AmbiguityReason::ReceiptCommitUnconfirmed,
        ),
        AmbiguityReason::InteractiveInputRequired => ExternalResult::ambiguous(
            AmbiguityEvidence::InvocationStarted,
            AmbiguityReason::InteractiveInputRequired,
        ),
        AmbiguityReason::InvocationInterrupted => ExternalResult::ambiguous(
            AmbiguityEvidence::InvocationStarted,
            AmbiguityReason::InvocationInterrupted,
        ),
        AmbiguityReason::TransportAfterPossibleWrite => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptObserved,
            AmbiguityReason::TransportAfterPossibleWrite,
        ),
        AmbiguityReason::ResponseLost => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptObserved,
            AmbiguityReason::ResponseLost,
        ),
        AmbiguityReason::ResponseDecode => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptObserved,
            AmbiguityReason::ResponseDecode,
        ),
        AmbiguityReason::ResponseByteLimit => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptObserved,
            AmbiguityReason::ResponseByteLimit,
        ),
        AmbiguityReason::ResponseIdentityUnverified => ExternalResult::ambiguous(
            AmbiguityEvidence::ReceiptObserved,
            AmbiguityReason::ResponseIdentityUnverified,
        ),
    }
}

fn applied_with(input: u64, output: Option<u64>, requests: u64) -> ExternalResult {
    ExternalResult::Applied {
        output: json!({}),
        usage: Usage {
            model: "model".into(),
            input: Some(input),
            output,
            micro_usd: output.map(|output| input + output),
            quantities: [("requests".into(), requests)].into(),
            ..Usage::default()
        },
        external_id: None,
        physical_evidence: None,
    }
}

/// An opted-in chain settles every replaced model attempt at its reservation,
/// whatever made the outcome unknown, unless measured usage can still settle it.
pub async fn superseded_unknown_settlement(store: &impl ControlStore, fail_next: impl Fn()) {
    let mut reason = Some(AmbiguityReason::InteractiveInputRequired);
    let mut originals = vec![
        Original::LostJob,
        Original::PartialUsage,
        Original::MeasuredUsage,
        Original::OwnerSettled,
    ];
    while let Some(current) = reason {
        originals.push(Original::Unknown(current));
        reason = next_reason(current);
    }
    for (index, original) in originals.into_iter().enumerate() {
        let run = Box::pin(superseded_original(store, &fail_next, index, original)).await;
        release_run_slot(store, &run).await;
    }
    let run = Box::pin(superseded_chain(store)).await;
    release_run_slot(store, &run).await;
}

/// An unfinished Run must not keep its admission slot for later contracts.
async fn release_run_slot(store: &impl ControlStore, run: &RunHandle) {
    store
        .release_slot(&format!("active:{}:{}", run.tenant, run.id))
        .await
        .unwrap();
}

async fn superseded_original(
    store: &impl ControlStore,
    fail_next: &impl Fn(),
    index: usize,
    case: Original,
) -> RunHandle {
    let tenant = format!("superseded-{index}");
    let policy = AccountPolicy {
        continue_with_unknown: true,
        settle_superseded_model_at_reservation: !matches!(case, Original::OwnerSettled),
        ..AccountPolicy::default()
    };
    let limit = Amount::new(10_000, 10_000);
    let parent = store
        .create_account_with_policy(&tenant, limit, None, policy.clone())
        .await
        .unwrap();
    let account = store
        .create_account_with_policy(&tenant, limit, Some(parent.clone()), policy)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(&tenant, &tenant, account.clone(), ""))
        .await
        .unwrap();
    let old_claim = store.claim(&run, "original", 1, 4).await.unwrap();
    let reserve = Amount::new(100, 100);
    let mut request = DispatchRequest::new(
        "generation",
        OperationKind::Model,
        "model",
        json!({}),
        reserve,
    );
    request.quantities.insert("requests".into(), 3);
    let original = store.begin(&old_claim, request.clone(), 2).await.unwrap();
    store.mark_sent(&old_claim, &original.id, 3).await.unwrap();
    let reason = match case {
        Original::Unknown(reason) => reason,
        Original::LostJob => AmbiguityReason::RecoveryUnconfirmed,
        Original::PartialUsage | Original::MeasuredUsage | Original::OwnerSettled => {
            AmbiguityReason::ResponseLost
        }
    };
    let ambiguity = unknown_for(reason);
    if matches!(case, Original::LostJob) {
        let accepted = ExternalResult::Accepted {
            external_id: "job".into(),
        };
        store
            .record(&old_claim, &original.id, accepted, 3)
            .await
            .unwrap();
    }
    store
        .record(&old_claim, &original.id, ambiguity.clone(), 3)
        .await
        .unwrap();
    let observed = match case {
        Original::PartialUsage | Original::OwnerSettled => Some(applied_with(5, None, 2)),
        Original::MeasuredUsage => Some(applied_with(5, Some(5), 2)),
        Original::Unknown(_) | Original::LostJob => None,
    };
    let claim = store.claim(&run, "replacement", 5, 100).await.unwrap();
    request.attempt = 2;
    request.outcome_retry = true;
    let replacement = store.begin(&claim, request.clone(), 5).await.unwrap();
    store.mark_sent(&claim, &replacement.id, 6).await.unwrap();
    if let Some(observed) = &observed {
        store
            .observe_result(&claim, &original.id, observed.clone(), 6)
            .await
            .unwrap();
    }
    let applied = applied_with(20, Some(10), 1);
    fail_next();
    assert!(
        store
            .record(&claim, &replacement.id, applied.clone(), 7)
            .await
            .is_err(),
        "{case:?}"
    );
    assert!(
        store
            .list_operations(&run)
            .await
            .unwrap()
            .iter()
            .all(|attempt| !attempt.settled),
        "{case:?}"
    );
    // A new worker writes both settlements after the failed transaction.
    let claim = store.claim(&run, "restarted", 200, 1000).await.unwrap();
    for _ in 0..2 {
        store
            .record(&claim, &replacement.id, applied.clone(), 201)
            .await
            .unwrap();
    }
    let billed = Amount::new(30, 30);
    if matches!(case, Original::MeasuredUsage) {
        for id in [&account, &parent] {
            let balance = store.account(id).await.unwrap();
            assert_eq!(balance.used, billed, "{case:?}");
            assert_eq!(balance.reserved, reserve, "{case:?}");
            assert_eq!(balance.unknown, 1, "{case:?}");
        }
        store
            .record(&claim, &original.id, observed.clone().unwrap(), 202)
            .await
            .unwrap();
        for id in [&account, &parent] {
            let balance = store.account(id).await.unwrap();
            assert_eq!(balance.used, Amount::new(40, 40), "{case:?}");
            assert_eq!(balance.reserved, Amount::default(), "{case:?}");
            assert_eq!(balance.unknown, 0, "{case:?}");
            assert_eq!(balance.quantity_used["requests"], 3, "{case:?}");
        }
        return run;
    }
    if matches!(case, Original::OwnerSettled) {
        let rate = 1_000_000;
        let price = Price {
            model: "model".into(),
            input: rate,
            cached: rate,
            output: rate,
            reasoning: rate,
            image_input: rate,
            image_output: rate,
            cached_image_input: rate,
        };
        store
            .settle_recovered(
                &run,
                &original.id,
                SettlementRecovery {
                    basis: "verified-usage".into(),
                    usage: Usage {
                        model: "model".into(),
                        input: Some(5),
                        output: Some(5),
                        quantities: [("requests".into(), 2)].into(),
                        ..Usage::default()
                    },
                    price: Some(price),
                },
                crate::owner_contracts::command("superseded-usage"),
                202,
            )
            .await
            .unwrap();
        let operations = store.list_operations(&run).await.unwrap();
        assert!(operations.iter().all(Operation::transcript_purge_ready));
        for id in [&account, &parent] {
            let balance = store.account(id).await.unwrap();
            assert_eq!(balance.used, Amount::new(40, 40), "{case:?}");
            assert_eq!(balance.reserved, Amount::default(), "{case:?}");
            assert_eq!(balance.unknown, 0, "{case:?}");
        }
        // Settling leaves the Run for its owner to resume.
        expect(
            &run,
            ExpectedOutcome {
                exceptions: vec![OutcomeException {
                    unknown_usage: false,
                    unsettled: false,
                    ambiguity: None,
                    usage_issue: None,
                    ..OutcomeException::unresolved("generation", OperationKind::Model, reason)
                }],
                terminal_unknown: false,
                operator_wait: true,
            },
        );
        return run;
    }
    let late = applied_with(5, Some(5), 2);
    assert_eq!(
        store.record(&claim, &original.id, late.clone(), 202).await,
        Err(Error::Conflict),
        "{case:?}"
    );
    assert_eq!(
        store.observe_result(&claim, &original.id, late, 202).await,
        Err(Error::Conflict),
        "{case:?}"
    );
    let saved = store
        .list_operations(&run)
        .await
        .unwrap()
        .into_iter()
        .find(|attempt| attempt.id == original.id)
        .unwrap();
    assert_eq!(saved.state, OperationState::Unknown, "{case:?}");
    assert_eq!(saved.result, Some(ambiguity), "{case:?}");
    assert!(saved.settled && !saved.unknown_usage, "{case:?}");
    assert!(saved.usage_observations.is_empty(), "{case:?}");
    assert!(saved.transcript_purge_ready(), "{case:?}");
    for id in [&account, &parent] {
        let balance = store.account(id).await.unwrap();
        assert_eq!(
            balance.used,
            reserve.checked_add(billed).unwrap(),
            "{case:?}"
        );
        assert_eq!(balance.reserved, Amount::default(), "{case:?}");
        assert_eq!(balance.unknown, 0, "{case:?}");
        assert_eq!(balance.quantity_used["requests"], 4, "{case:?}");
        assert_eq!(balance.quantity_reserved["requests"], 0, "{case:?}");
    }
    runtrell::test_outcomes::expect_operations(
        &run,
        [OutcomeException {
            unknown_usage: false,
            unsettled: false,
            ..OutcomeException::unresolved("generation", OperationKind::Model, reason)
        }],
    );
    run
}

/// A transient failure, its unknown retry and the replacement, then a second
/// logical call in the same Run: each replaced attempt settles exactly once.
async fn superseded_chain(store: &impl ControlStore) -> RunHandle {
    let account = store
        .create_account_with_policy(
            "superseded-chain",
            Amount::new(10_000, 10_000),
            None,
            AccountPolicy {
                continue_with_unknown: true,
                settle_superseded_model_at_reservation: true,
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "superseded-chain",
            "superseded",
            account.clone(),
            "",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 1, 1000).await.unwrap();
    let reserve = Amount::new(100, 100);
    let lost = ExternalResult::ambiguous(
        AmbiguityEvidence::ReceiptObserved,
        AmbiguityReason::ResponseLost,
    );
    let request = |key: &str, attempt, outcome_retry| {
        let mut request =
            DispatchRequest::new(key, OperationKind::Model, "model", json!({}), reserve);
        request.attempt = attempt;
        request.outcome_retry = outcome_retry;
        request
    };

    let first = store
        .begin(&claim, request("generation", 1, false), 2)
        .await
        .unwrap();
    store.mark_sent(&claim, &first.id, 2).await.unwrap();
    let transient = ExternalResult::Failed {
        physical_evidence: None,
        code: "HTTP_503".into(),
        usage: Usage::default(),
        retry_after: Some(1),
        repair_hint: None,
        provider_diagnostic: None,
    };
    assert_eq!(
        store.record(&claim, &first.id, transient, 3).await,
        Err(Error::UsageUnknown)
    );
    let calls = [("generation", 2), ("judgement", 1)];
    for (key, attempt) in calls {
        let original = store
            .begin(&claim, request(key, attempt, false), 4)
            .await
            .unwrap();
        store.mark_sent(&claim, &original.id, 4).await.unwrap();
        store
            .record(&claim, &original.id, lost.clone(), 5)
            .await
            .unwrap();
    }
    for (settled, (key, attempt)) in (1..).zip(calls) {
        let replacement = store
            .begin(&claim, request(key, attempt + 1, true), 6)
            .await
            .unwrap();
        store.mark_sent(&claim, &replacement.id, 6).await.unwrap();
        for _ in 0..2 {
            store
                .record(&claim, &replacement.id, applied_with(20, Some(10), 1), 7)
                .await
                .unwrap();
        }
        let balance = store.account(&account).await.unwrap();
        assert_eq!(balance.used, Amount::new(130 * settled, 130 * settled));
    }
    assert_eq!(
        store
            .begin(&claim, request("generation", 4, true), 8)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    // Only the known transient failure still waits for its usage.
    let balance = store.account(&account).await.unwrap();
    assert_eq!(balance.reserved, reserve);
    assert_eq!(balance.unknown, 1);
    let unsettled: Vec<_> = store
        .list_operations(&run)
        .await
        .unwrap()
        .into_iter()
        .filter(|op| !op.settled)
        .map(|op| op.id)
        .collect();
    assert_eq!(unsettled, [first.id]);
    let settled = |key, attempt| OutcomeException {
        attempt,
        unknown_usage: false,
        unsettled: false,
        ..OutcomeException::unresolved(key, OperationKind::Model, AmbiguityReason::ResponseLost)
    };
    runtrell::test_outcomes::expect_operations(
        &run,
        [
            OutcomeException {
                unknown_usage: true,
                usage_issue: Some(UsageIssue::Missing),
                ..OutcomeException::unsettled(
                    "generation",
                    OperationKind::Model,
                    OperationState::Failed,
                )
            },
            settled("generation", 2),
            settled("judgement", 1),
        ],
    );
    run
}

pub async fn tool_does_not_allow_outcome_replacement(store: &impl ControlStore) {
    let account = store
        .create_account_with_policy(
            "t",
            Amount::new(10, 10),
            None,
            AccountPolicy {
                continue_with_unknown: true,
                settle_superseded_model_at_reservation: true,
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "tool-outcome-retry", account.clone(), ""))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 1, 1000).await.unwrap();
    let mut request = DispatchRequest::new(
        "tool",
        OperationKind::Tool,
        "read",
        json!({}),
        Amount::new(1, 1),
    );
    let original = store.begin(&claim, request.clone(), 2).await.unwrap();
    store.mark_sent(&claim, &original.id, 3).await.unwrap();
    store
        .record(
            &claim,
            &original.id,
            ExternalResult::ambiguous(
                AmbiguityEvidence::DispatchRecorded,
                AmbiguityReason::RecoveryUnconfirmed,
            ),
            4,
        )
        .await
        .unwrap();
    request.attempt = 2;
    request.outcome_retry = true;
    assert_eq!(
        store.begin(&claim, request, 5).await.unwrap_err(),
        Error::Conflict
    );
    let balance = store.account(&account).await.unwrap();
    assert_eq!(balance.unknown, 1);
    assert_eq!(balance.reserved, Amount::new(1, 1));
    runtrell::test_outcomes::expect_operations(
        &run,
        [OutcomeException::unresolved(
            "tool",
            OperationKind::Tool,
            AmbiguityReason::RecoveryUnconfirmed,
        )],
    );
}
