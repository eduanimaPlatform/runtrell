// SPDX-License-Identifier: Apache-2.0
use crate::*;
use runtrell::test_outcomes::{ExpectedOutcome, OutcomeException, expect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryCase {
    Disabled,
    Lookup,
    Replace,
    UnqueryableReceipt,
    Budget,
    Deadline,
    Cancel,
    LostAgain,
}

struct RecoveryPolicy(bool);
impl Policy for RecoveryPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn allow_model_outcome_retry(&self, _: &RunRecord, _: &DispatchRequest) -> bool {
        self.0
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
                if self.case == RecoveryCase::LostAgain {
                    Ok(ExternalResult::ambiguous(
                        AmbiguityEvidence::InvocationStarted,
                        AmbiguityReason::ResponseLost,
                    ))
                } else {
                    Ok(Self::decision())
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
            consent.clone(),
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
    } else {
        30_000
    });
    if case == RecoveryCase::Budget {
        spec.budget = ReservationPolicy::Shrink {
            min_output_budget_tokens: 1,
        };
    }
    let run = store.start(spec).await.unwrap();
    let clock = TestClock::default();
    let model = InterruptedModel {
        calls: Arc::default(),
        lookups: Arc::default(),
        interrupted: Arc::default(),
        late_result: Arc::default(),
        case,
    };
    let tool = BusinessTool::new("read");
    let runtime = |store| Runtime {
        store,
        model: model.clone(),
        policy: RecoveryPolicy(case != RecoveryCase::Disabled),
        clock: clock.clone(),
        tools: vec![tool.clone()],
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let claim = store.claim(&run, "first", 0, 20).await.unwrap();
    let first = runtime(store.clone());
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
    if case == RecoveryCase::Cancel {
        store.cancel(&run, "operator cancelled").await.unwrap();
    }

    clock.set(20);
    let next = successor
        .claim(&run, "replacement", 20, 20_000)
        .await
        .unwrap();
    let restarted = runtime(successor.clone());
    let mut result = restarted.drive(&next).await.unwrap();
    if accepted {
        assert!(matches!(result.state, RunState::Waiting(_)));
        assert_eq!(model.calls.load(Ordering::SeqCst), 4);
    }
    if matches!(result.state, RunState::Waiting(_)) {
        clock.set(1_020);
        result = restarted.drive(&next).await.unwrap();
    }
    let replacement_sent = matches!(
        case,
        RecoveryCase::Replace | RecoveryCase::UnqueryableReceipt | RecoveryCase::LostAgain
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
        RecoveryCase::Lookup | RecoveryCase::Replace | RecoveryCase::UnqueryableReceipt => {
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
        RecoveryCase::Disabled | RecoveryCase::LostAgain => {
            assert!(matches!(
                result.state,
                RunState::Terminal(Terminal::OutcomeUnknown(_))
            ));
            true
        }
    };
    let exceptions = match case {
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
        RecoveryCase::Replace | RecoveryCase::UnqueryableReceipt => {
            assert_eq!(after.reserved, before.reserved);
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
