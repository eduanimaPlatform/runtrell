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

/// Close a Run using only durable attempt state after its owner's lease expires.
pub async fn terminate_at_reservation<S: ControlStore>(
    first: Arc<S>,
    reopened: Arc<S>,
    already_terminal: bool,
) -> RunHandle {
    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let shared = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new(
            "t",
            &format!("retired-definition-{already_terminal}"),
            account.clone(),
            "answer",
        ))
        .await
        .unwrap();
    let sender = first.claim(&run, "sender", 0, 10).await.unwrap();
    let reserve = Amount::new(17, 29);
    let kind = if already_terminal {
        OperationKind::Model
    } else {
        OperationKind::Tool
    };
    let mut request = DispatchRequest::new("lost-reply", kind, "fake", json!({}), reserve);
    request.recovery_until = Some(20);
    request.shared_budget_accounts = vec![shared.clone()];
    request.quantities.insert("calls".into(), 1);
    let op = first.begin(&sender, request, 0).await.unwrap();
    first.mark_sent(&sender, &op.id, 0).await.unwrap();
    let unsent = first
        .begin(
            &sender,
            DispatchRequest::new("unsent", OperationKind::Tool, "fake", json!({}), reserve),
            0,
        )
        .await
        .unwrap();
    let prior = Terminal::Failed("definition unavailable".into());
    if already_terminal {
        first
            .record(
                &sender,
                &op.id,
                ExternalResult::ambiguous(
                    AmbiguityEvidence::InvocationStarted,
                    AmbiguityReason::ResponseLost,
                ),
                1,
            )
            .await
            .unwrap();
        first.terminate(&sender, prior.clone(), 2).await.unwrap();
    } else {
        first
            .record(
                &sender,
                &op.id,
                ExternalResult::Accepted {
                    external_id: "running-job".into(),
                },
                1,
            )
            .await
            .unwrap();
    }

    // Use the same worker ID to prove a stale generation alone is refused.
    let successor = reopened.claim(&run, "sender", 10, 10).await.unwrap();
    let RenewOutcome::Renewed(renewed) = reopened.renew(&successor, 15, 10).await.unwrap() else {
        panic!("expected a renewed lease");
    };
    assert_eq!(
        reopened.terminate_at_reservation(&successor, 20).await,
        Err(Error::OwnershipLost)
    );
    assert_eq!(
        reopened.terminate_at_reservation(&sender, 25).await,
        Err(Error::OwnershipLost)
    );
    let other_worker = Claim {
        worker: "other".into(),
        ..renewed.clone()
    };
    assert_eq!(
        reopened.terminate_at_reservation(&other_worker, 25).await,
        Err(Error::OwnershipLost)
    );
    let balance = first.account(&shared).await.unwrap();
    assert_eq!(balance.reserved, reserve);
    assert_eq!(balance.used, Amount::default());
    assert_eq!(balance.unknown, u64::from(already_terminal));

    let terminal = if already_terminal {
        prior
    } else {
        Terminal::Cancelled("stop job".into())
    };
    assert_eq!(
        reopened.terminate_at_reservation(&renewed, 25).await,
        Err(Error::Pending("operation cleanup".into()))
    );
    assert_eq!(first.account(&shared).await.unwrap(), balance);
    if !already_terminal {
        let accepted = first.operation(&run, "lost-reply").await.unwrap().unwrap();
        assert_eq!(accepted.state, OperationState::Accepted);
        assert_eq!(
            accepted.accepted_external_id.as_deref(),
            Some("running-job")
        );
        assert!(!accepted.settled);
    }

    let maintenance = reopened
        .claim(&run, "maintenance", 10_000, 1)
        .await
        .unwrap();
    if !already_terminal {
        reopened
            .cancel_claim(&maintenance, "stop job", 10_000)
            .await
            .unwrap();
    }
    reopened
        .cleanup(&maintenance, Progress::Confirmed, Progress::Pending, 10_000)
        .await
        .unwrap();
    assert_eq!(
        first.terminate_at_reservation(&maintenance, 10_001).await,
        Err(Error::Pending("operation cleanup".into()))
    );
    let renewed = reopened
        .claim(&run, "maintenance", 20_000, 1)
        .await
        .unwrap();
    reopened
        .cleanup(&renewed, Progress::Confirmed, Progress::Confirmed, 20_000)
        .await
        .unwrap();
    let (closed, repeated) = tokio::join!(
        bx(|| reopened.terminate_at_reservation(&renewed, 20_001)),
        bx(|| first.terminate_at_reservation(&renewed, 20_001)),
    );
    closed.unwrap();
    repeated.unwrap();
    let record = first.get(&run).await.unwrap();
    assert_eq!(record.stop, Progress::Confirmed);
    assert_eq!(record.cleanup, Progress::Confirmed);
    assert_eq!(record.state, RunState::Terminal(terminal));
    assert_eq!(record.settlement, Progress::Confirmed);
    assert!(record.settlement_retry.is_none());
    let saved = first.list_operations(&run).await.unwrap();
    assert!(
        saved
            .iter()
            .any(|op| op.id == unsent.id && op.settled && op.state == OperationState::Failed)
    );
    assert!(
        saved
            .iter()
            .any(|attempt| attempt.id == op.id && attempt.transcript_purge_ready())
    );
    let result = ExternalResult::Applied {
        output: json!({}),
        external_id: None,
        usage: Usage::measured(2, 0, 3),
        physical_evidence: None,
    };
    assert_eq!(
        first.record(&sender, &op.id, result.clone(), 20_001).await,
        Err(Error::OwnershipLost)
    );
    let observer = reopened.claim(&run, "observer", 20_001, 1).await.unwrap();
    assert_eq!(
        reopened.record(&observer, &op.id, result, 20_001).await,
        Err(Error::Conflict)
    );
    for id in [account, shared] {
        let balance = first.account(&id).await.unwrap();
        assert_eq!(balance.reserved, Amount::default());
        assert_eq!(balance.used, reserve);
        assert_eq!(balance.quantity_reserved["calls"], 0);
        assert_eq!(balance.quantity_used["calls"], 1);
        assert_eq!(balance.unknown, 0);
    }
    let mut exception = if already_terminal {
        OutcomeException::unresolved(
            "lost-reply",
            OperationKind::Model,
            AmbiguityReason::ResponseLost,
        )
    } else {
        OutcomeException::unsettled("lost-reply", kind, OperationState::Unknown)
    };
    exception.unknown_usage = false;
    exception.unsettled = false;
    expect(
        &run,
        ExpectedOutcome {
            exceptions: vec![exception],
            ..ExpectedOutcome::default()
        },
    );
    run
}

/// A result saved after lease expiry must be reconciled before reservation closure.
pub async fn reservation_closure_preserves_late_result<S: ControlStore>(
    store: Arc<S>,
    reopened: Arc<S>,
    reject: bool,
) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            &format!("late-result-{reject}"),
            account.clone(),
            "answer",
        ))
        .await
        .unwrap();
    let sender = store.claim(&run, "sender", 0, 10).await.unwrap();
    let reserve = Amount::new(5, 5);
    let op = store
        .begin(
            &sender,
            DispatchRequest::new("tool", OperationKind::Tool, "fake", json!({}), reserve),
            0,
        )
        .await
        .unwrap();
    store.mark_sent(&sender, &op.id, 1).await.unwrap();
    store
        .terminate(
            &sender,
            Terminal::Failed("definition unavailable".into()),
            2,
        )
        .await
        .unwrap();
    store
        .cleanup(&sender, Progress::Confirmed, Progress::Confirmed, 3)
        .await
        .unwrap();
    let usage = Usage::measured(8, 0, 9);
    let result = if reject {
        ExternalResult::Failed {
            code: "TOOL_FAILURE".into(),
            usage,
            retry_after: None,
            repair_hint: None,
            provider_diagnostic: None,
            physical_evidence: None,
        }
    } else {
        ExternalResult::Applied {
            output: json!({}),
            external_id: None,
            usage,
            physical_evidence: None,
        }
    };
    let stale = if reject {
        store.record(&sender, &op.id, result.clone(), 10).await
    } else {
        store
            .observe_result(&sender, &op.id, result.clone(), 10)
            .await
    };
    assert_eq!(stale, Err(Error::OwnershipLost));
    let before = store.get(&run).await.unwrap();
    let balance = store.account(&account).await.unwrap();
    assert_eq!(
        reopened.terminate_at_reservation(&sender, 10).await,
        Err(Error::Pending("operation settlement".into()))
    );
    assert_eq!(store.get(&run).await.unwrap(), before);
    assert_eq!(store.account(&account).await.unwrap(), balance);
    let successor = reopened.claim(&run, "successor", 10, 1).await.unwrap();
    let observations = reopened.late_results(&successor, 10).await.unwrap();
    let [observation] = observations.as_slice() else {
        panic!("expected one late result");
    };
    assert_eq!(observation.operation, op.id);
    assert_eq!(observation.result, result);
    let expected_charge = if reject {
        assert_eq!(
            store.reject_late_result(&sender, observation, 10).await,
            Err(Error::OwnershipLost)
        );
        for _ in 0..2 {
            reopened
                .reject_late_result(&successor, observation, 10)
                .await
                .unwrap();
        }
        assert_eq!(store.account(&account).await.unwrap(), balance);
        assert_eq!(
            store.record(&sender, &op.id, result, 10).await,
            Err(Error::OwnershipLost)
        );
        assert!(
            reopened
                .late_results(&successor, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let mut exception =
            OutcomeException::unsettled("tool", OperationKind::Tool, OperationState::Unknown);
        exception.unsettled = false;
        expect(
            &run,
            ExpectedOutcome {
                exceptions: vec![exception],
                ..ExpectedOutcome::default()
            },
        );
        reserve
    } else {
        reopened
            .record(&successor, &op.id, result, 10)
            .await
            .unwrap();
        Amount::new(8, 9)
    };
    reopened
        .terminate_at_reservation(&successor, 11)
        .await
        .unwrap();
    let final_balance = store.account(&account).await.unwrap();
    assert_eq!(final_balance.used, expected_charge);
    assert_eq!(final_balance.reserved, Amount::default());
}

/// Even a terminal Run with no attempts has cleanup obligations.
pub async fn reservation_closure_checks_empty_run<S: ControlStore>(store: Arc<S>) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "empty-run", account.clone(), "answer"))
        .await
        .unwrap();
    let mut child = RunSpec::new("t", "child-run", account, "answer");
    child.parent = Some(run.clone());
    let child = store.start(child).await.unwrap();
    let mut claim = store.claim(&run, "worker", 0, 1).await.unwrap();
    let terminal = Terminal::Failed("definition unavailable".into());
    store.terminate(&claim, terminal.clone(), 0).await.unwrap();
    let mut outcomes = Vec::new();
    for (now, stop, cleanup, pending) in [
        (
            0,
            Progress::Pending,
            Progress::Confirmed,
            "operation cleanup",
        ),
        (
            1,
            Progress::Confirmed,
            Progress::Pending,
            "operation cleanup",
        ),
        (
            2,
            Progress::Confirmed,
            Progress::Confirmed,
            "child Run cleanup",
        ),
    ] {
        if now > 0 {
            claim = store.claim(&run, "worker", now, 1).await.unwrap();
        }
        store.cleanup(&claim, stop, cleanup, now).await.unwrap();
        let before = store.get(&run).await.unwrap();
        outcomes.push((
            store.terminate_at_reservation(&claim, now + 1).await,
            Err(Error::Pending(pending.into())),
        ));
        assert_eq!(store.get(&run).await.unwrap(), before);
    }
    let child_claim = store.claim(&child, "child", 3, 1).await.unwrap();
    store.terminate(&child_claim, terminal, 3).await.unwrap();
    let before = store.get(&run).await.unwrap();
    store.terminate_at_reservation(&claim, 3).await.unwrap();
    assert_eq!(store.get(&run).await.unwrap(), before);
    let (actual, expected): (Vec<_>, Vec<_>) = outcomes.into_iter().unzip();
    assert_eq!(actual, expected);
}

/// Keep the Run, its transcript, and its budget intact until executions are reclaimed.
pub async fn reservation_closure_waits_for_execution_reclamation(
    store: &impl runtrell::execution::ExecutionStore,
) {
    use runtrell::execution::*;

    let ledger = store.execution_ledger();
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    for (name, unsent, transcript) in [
        ("unsent", true, TranscriptPolicy::PurgeOnTerminal),
        ("empty", false, TranscriptPolicy::Retain),
        ("ordinary", false, TranscriptPolicy::PurgeOnTerminal),
    ] {
        let mut spec = RunSpec::new("t", name, account.clone(), "run body");
        spec.transcript = transcript;
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "worker", 0, 10).await.unwrap();
        let context = ToolContext {
            claim: claim.clone(),
            operation: "execution".into(),
            principal: "host".into(),
            attempt: 1,
            deadline: None,
            permission: "execute".into(),
            additional_permissions: vec![],
            account_binding: "host".into(),
            managed_send: None,
            recovery_proof: None,
        };
        let intent =
            ExecutionRecord::intent(&context, ExecutionRequest::process("test-only", vec![]));
        let saved = ledger.insert(intent.clone()).await.unwrap();
        let operation = if unsent {
            Some(
                store
                    .begin(
                        &claim,
                        DispatchRequest::new(
                            "tool",
                            OperationKind::Tool,
                            "fake",
                            json!("attempt body"),
                            Amount::new(5, 5),
                        ),
                        0,
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        if !unsent {
            store
                .terminate(&claim, Terminal::DeadlineReached, 1)
                .await
                .unwrap();
        }
        let before = store.get(&run).await.unwrap();
        if !unsent {
            assert_eq!(before.state, RunState::Terminal(Terminal::DeadlineReached));
        }
        let budget = store.account(&account).await.unwrap();
        assert_eq!(
            store.terminate_at_reservation(&claim, 10).await,
            Err(Error::Pending("execution not reclaimed".into())),
            "{name}"
        );
        assert_eq!(store.get(&run).await.unwrap(), before);
        assert!(!before.transcript_purged());
        assert_eq!(before.spec.input, "run body");
        assert_eq!(store.account(&account).await.unwrap(), budget);
        assert_eq!(store.operation(&run, "tool").await.unwrap(), operation);
        assert_eq!(ledger.get(&run, &context.operation).await.unwrap(), saved);

        let mut reclaimed = saved;
        reclaimed.observe(Observation {
            execution: ExecutionRef {
                owner: run.clone(),
                id: context.operation.clone(),
                runtime_version: "test".into(),
            },
            state: ExecutionState::Destroyed,
            result: None,
            failure: None,
            cost_micro_usd: Some(0),
            released_resources: [
                Resource::Cpu,
                Resource::Memory,
                Resource::Pid,
                Resource::Disk,
                Resource::Volume,
            ]
            .into(),
        });
        assert!(ledger.cas(0, reclaimed).await.unwrap().reclaimed());
        store.terminate_at_reservation(&claim, 10).await.unwrap();
        let after = store.get(&run).await.unwrap();
        if unsent {
            expect(
                &run,
                ExpectedOutcome {
                    terminal_unknown: true,
                    ..ExpectedOutcome::default()
                },
            );
            assert!(after.transcript_purged());
            assert_eq!(
                ledger.get(&run, &context.operation).await,
                Err(Error::NotFound)
            );
            assert_eq!(ledger.insert(intent).await, Err(Error::Closed));
            assert!(
                store
                    .operation(&run, "tool")
                    .await
                    .unwrap()
                    .unwrap()
                    .settled
            );
            let budget = store.account(&account).await.unwrap();
            assert_eq!(budget.used, Amount::default());
            assert_eq!(budget.reserved, Amount::default());
        } else {
            assert_eq!(after, before);
        }
    }
}

/// A reclaimed Sandbox can close at its reserve without inventing measured cost.
pub async fn reservation_closure_reclaimed_sandbox(
    first: &impl runtrell::execution::ExecutionStore,
    reopened: &impl runtrell::execution::ExecutionStore,
) {
    use runtrell::execution::*;

    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new("t", "sandbox-close", account.clone(), "run"))
        .await
        .unwrap();
    let claim = first.claim(&run, "worker", 0, 10).await.unwrap();
    let reserve = Amount::new(0, 15);
    let op = first
        .begin(
            &claim,
            DispatchRequest::new(
                "sandbox",
                OperationKind::Sandbox,
                "fake",
                json!({}),
                reserve,
            ),
            0,
        )
        .await
        .unwrap();
    first.mark_sent(&claim, &op.id, 1).await.unwrap();
    let context = ToolContext {
        claim: claim.clone(),
        operation: op.id.clone(),
        principal: "host".into(),
        attempt: 1,
        deadline: None,
        permission: "execute".into(),
        additional_permissions: vec![],
        account_binding: "host".into(),
        managed_send: None,
        recovery_proof: None,
    };
    let ledger = first.execution_ledger();
    first
        .terminate(&claim, Terminal::DeadlineReached, 2)
        .await
        .unwrap();
    first
        .cleanup(&claim, Progress::Confirmed, Progress::Confirmed, 3)
        .await
        .unwrap();
    let before = first.account(&account).await.unwrap();
    assert!(matches!(
        reopened.terminate_at_reservation(&claim, 10).await,
        Err(Error::Pending(_))
    ));
    assert_eq!(first.account(&account).await.unwrap(), before);
    let mut record = ledger
        .insert(ExecutionRecord::intent(
            &context,
            ExecutionRequest::process("test-only", vec![]),
        ))
        .await
        .unwrap();
    let mut observation = Observation {
        execution: ExecutionRef {
            owner: run.clone(),
            id: op.id.clone(),
            runtime_version: "test".into(),
        },
        state: ExecutionState::Stopped,
        result: None,
        failure: None,
        cost_micro_usd: None,
        released_resources: [Resource::Cpu, Resource::Memory, Resource::Pid].into(),
    };
    record.observe(observation.clone());
    let record = ledger.cas(0, record).await.unwrap();
    assert!(matches!(
        reopened.terminate_at_reservation(&claim, 10).await,
        Err(Error::Pending(_))
    ));
    assert_eq!(first.account(&account).await.unwrap(), before);
    assert_eq!(ledger.get(&run, &op.id).await.unwrap(), record);

    let mut destroyed = record;
    observation.state = ExecutionState::Destroyed;
    observation
        .released_resources
        .extend([Resource::Disk, Resource::Volume]);
    destroyed.observe(observation);
    assert!(!ledger.cas(1, destroyed).await.unwrap().reclaimed());

    reopened.terminate_at_reservation(&claim, 10).await.unwrap();
    first.terminate_at_reservation(&claim, 11).await.unwrap();
    let execution = ledger.get(&run, &op.id).await.unwrap();
    assert!(execution.reclaimed());
    assert_eq!(execution.observation.unwrap().cost_micro_usd, None);
    assert_eq!(
        first.get(&run).await.unwrap().settlement,
        Progress::Confirmed
    );
    let balance = first.account(&account).await.unwrap();
    assert_eq!(balance.used, reserve);
    assert_eq!(balance.reserved, Amount::default());
    let mut exception =
        OutcomeException::unsettled("sandbox", OperationKind::Sandbox, OperationState::Unknown);
    exception.unsettled = false;
    expect(
        &run,
        ExpectedOutcome {
            exceptions: vec![exception],
            ..Default::default()
        },
    );
}

/// Extension settlement charges only the pinned increment after confirmed cleanup.
pub async fn reservation_closure_resource_extension<S: ControlStore>(first: &S, reopened: &S) {
    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new("t", "extension-close", account.clone(), "run"))
        .await
        .unwrap();
    let claim = first.claim(&run, "worker", 0, 10).await.unwrap();
    let source = first
        .begin(
            &claim,
            DispatchRequest::new(
                "create",
                OperationKind::Tool,
                "cache",
                json!({}),
                Amount::new(0, 30),
            ),
            0,
        )
        .await
        .unwrap();
    first.mark_sent(&claim, &source.id, 1).await.unwrap();
    first
        .record(
            &claim,
            &source.id,
            ExternalResult::Applied {
                output: json!({}),
                external_id: Some("cache-a".into()),
                usage: Usage {
                    resource_expires_at_ms: Some(5),
                    ..Usage::measured(0, 0, 30)
                },
                physical_evidence: None,
            },
            2,
        )
        .await
        .unwrap();
    let request =
        DispatchRequest::extend_resource(&source, "cache-a", 5, 50, json!({}), Amount::new(0, 40));
    let op = first.begin(&claim, request, 3).await.unwrap();
    first.mark_sent(&claim, &op.id, 4).await.unwrap();
    first
        .terminate(&claim, Terminal::DeadlineReached, 5)
        .await
        .unwrap();
    assert_eq!(
        reopened.terminate_at_reservation(&claim, 10).await,
        Err(Error::Pending("operation cleanup".into()))
    );
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::new(0, 40)
    );
    let claim = reopened.claim(&run, "cleanup", 10, 1).await.unwrap();
    reopened
        .cleanup(&claim, Progress::Confirmed, Progress::Confirmed, 10)
        .await
        .unwrap();
    reopened.terminate_at_reservation(&claim, 11).await.unwrap();
    first.terminate_at_reservation(&claim, 12).await.unwrap();
    let balance = first.account(&account).await.unwrap();
    assert_eq!(balance.reserved, Amount::default());
    assert_eq!(balance.used, Amount::new(0, 70));
    let mut exception = OutcomeException::unsettled(
        &op.request.key,
        OperationKind::Tool,
        OperationState::Unknown,
    );
    exception.unsettled = false;
    expect(
        &run,
        ExpectedOutcome {
            exceptions: vec![exception],
            ..Default::default()
        },
    );
}

/// Closing child receipts and the parent's remaining reservation is atomic.
pub async fn reservation_closure_child_receipts<S: ControlStore>(
    first: &S,
    reopened: &S,
    fail_next_write: impl FnOnce(),
) {
    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let parent = first
        .start(RunSpec::new("t", "parent-close", account.clone(), "run"))
        .await
        .unwrap();
    let claim = first.claim(&parent, "worker", 0, 10).await.unwrap();
    let reserve = Amount::new(5, 5);
    let send = first
        .begin(
            &claim,
            DispatchRequest::new("a-send", OperationKind::Tool, "fake", json!({}), reserve),
            0,
        )
        .await
        .unwrap();
    first.mark_sent(&claim, &send.id, 1).await.unwrap();
    let mut children = Vec::new();
    for name in ["child-one", "child-two"] {
        let child = first
            .admit_child(
                &claim,
                name,
                RunSpec::new("t", name, account.clone(), "child"),
                1,
            )
            .await
            .unwrap();
        let child_claim = first.claim(&child, name, 1, 20).await.unwrap();
        children.push((child, child_claim, name));
    }
    first
        .terminate(&claim, Terminal::Failed("definition unavailable".into()), 2)
        .await
        .unwrap();
    first
        .cleanup(&claim, Progress::Confirmed, Progress::Confirmed, 3)
        .await
        .unwrap();
    let (child, child_claim, _) = &children[0];
    let op = first
        .begin(
            child_claim,
            DispatchRequest::new(
                "child-send",
                OperationKind::Tool,
                "fake",
                json!({}),
                reserve,
            ),
            2,
        )
        .await
        .unwrap();
    first.mark_sent(child_claim, &op.id, 3).await.unwrap();
    first
        .terminate(child_claim, Terminal::DeadlineReached, 4)
        .await
        .unwrap();
    first
        .cleanup(child_claim, Progress::Confirmed, Progress::Confirmed, 5)
        .await
        .unwrap();
    assert_eq!(
        first.get(child).await.unwrap().settlement,
        Progress::Pending
    );

    let before = first.get(&parent).await.unwrap();
    let attempts = first.list_operations(&parent).await.unwrap();
    let pending_balance = first.account(&account).await.unwrap();
    assert_eq!(
        reopened.terminate_at_reservation(&claim, 10).await,
        Err(Error::Pending("child Run cleanup".into()))
    );
    assert_eq!(first.get(&parent).await.unwrap(), before);
    assert_eq!(first.list_operations(&parent).await.unwrap(), attempts);
    assert_eq!(first.account(&account).await.unwrap(), pending_balance);

    let (_, other_claim, _) = &children[1];
    let (settled, terminated) = tokio::join!(
        bx(|| first.terminate_at_reservation(child_claim, 21)),
        bx(|| reopened.terminate(other_claim, Terminal::DeadlineReached, 11)),
    );
    settled.unwrap();
    terminated.unwrap();
    let balance = first.account(&account).await.unwrap();

    fail_next_write();
    assert_eq!(
        reopened.terminate_at_reservation(&claim, 22).await,
        Err(Error::Storage)
    );
    assert_eq!(first.get(&parent).await.unwrap(), before);
    assert_eq!(first.list_operations(&parent).await.unwrap(), attempts);
    assert_eq!(first.account(&account).await.unwrap(), balance);
    let probe = SlotRequest {
        provider_quota_group: None,
        key: "probe".into(),
        tenant: parent.tenant.clone(),
        run: parent.id.clone(),
        kind: OperationKind::ChildRun,
    };
    assert_eq!(first.acquire(probe.clone()).await, Err(Error::Backpressure));

    let (left, right) = tokio::join!(
        bx(|| first.terminate_at_reservation(&claim, 23)),
        bx(|| reopened.terminate_at_reservation(&claim, 23)),
    );
    left.unwrap();
    right.unwrap();
    first.acquire(probe.clone()).await.unwrap();
    first.release_slot(&probe.key).await.unwrap();
    for (child, _, name) in &children {
        let receipt = first.operation(&parent, name).await.unwrap().unwrap();
        assert!(receipt.settled);
        assert_eq!(receipt.child_handle().unwrap(), *child);
        assert_eq!(
            receipt.usage_outcome(),
            UsageOutcome::Measured(&Usage::measured(0, 0, 0))
        );
    }
    assert_eq!(
        first.get(&parent).await.unwrap().settlement,
        Progress::Confirmed
    );
    let balance = first.account(&account).await.unwrap();
    assert_eq!(balance.reserved, Amount::default());
    assert_eq!(balance.used, Amount::new(10, 10));
    for (run, key) in [(&parent, "a-send"), (child, "child-send")] {
        let mut exception =
            OutcomeException::unsettled(key, OperationKind::Tool, OperationState::Unknown);
        exception.unsettled = false;
        expect(
            run,
            ExpectedOutcome {
                exceptions: vec![exception],
                ..Default::default()
            },
        );
    }
}

/// Preserve incomplete usage and settle its completed measurement once.
pub async fn reservation_closure_preserves_partial_usage<S: ControlStore>(store: Arc<S>) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "partial-usage",
            account.clone(),
            "answer",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "sender", 0, 10).await.unwrap();
    let reserve = Amount::new(5, 5);
    let mut request = DispatchRequest::new("tool", OperationKind::Tool, "fake", json!({}), reserve);
    request.recovery_until = Some(20);
    let op = store.begin(&claim, request, 0).await.unwrap();
    store.mark_sent(&claim, &op.id, 0).await.unwrap();
    let result = |usage| ExternalResult::Applied {
        output: json!({}),
        external_id: None,
        usage,
        physical_evidence: None,
    };
    let mut partial = Usage::measured(8, 0, 9);
    partial.micro_usd = None;
    store
        .observe_result(&claim, &op.id, result(partial.clone()), 1)
        .await
        .unwrap();
    store
        .terminate(&claim, Terminal::Failed("definition unavailable".into()), 2)
        .await
        .unwrap();
    store
        .cleanup(&claim, Progress::Confirmed, Progress::Confirmed, 3)
        .await
        .unwrap();
    let before = store.get(&run).await.unwrap();
    let balance = store.account(&account).await.unwrap();
    assert_eq!(
        store.terminate_at_reservation(&claim, 10).await,
        Err(Error::Pending("operation settlement".into()))
    );
    assert_eq!(store.get(&run).await.unwrap(), before);
    assert_eq!(store.account(&account).await.unwrap(), balance);
    let saved = store.operation(&run, "tool").await.unwrap().unwrap();
    assert_eq!(saved.unsettled_result, Some(result(partial.clone())));
    assert_eq!(saved.usage_observations, vec![partial]);

    let claim = store.claim(&run, "observer", 10, 1).await.unwrap();
    let complete = result(Usage::measured(8, 0, 9));
    for _ in 0..2 {
        store
            .record(&claim, &op.id, complete.clone(), 10)
            .await
            .unwrap();
    }
    store.terminate_at_reservation(&claim, 11).await.unwrap();
    let balance = store.account(&account).await.unwrap();
    assert_eq!(balance.used, Amount::new(8, 9));
    assert_eq!(balance.reserved, Amount::default());
}

/// Allow all usage-window cases to retain their final claims in the test store.
pub fn reservation_closure_usage_window_capacity() -> Capacity {
    let mut capacity = Capacity::default();
    capacity.global.insert(OperationKind::Run, 32);
    capacity.tenant.insert(OperationKind::Run, 32);
    capacity
}

/// Close partially metered attempts once their pinned recovery window has ended.
pub async fn reservation_closure_after_usage_window<S: ControlStore>(
    first: &S,
    reopen: impl AsyncFn() -> Arc<S>,
) {
    for source in [
        "receipt",
        "observation",
        "applied",
        "failed",
        "storage-limit",
        "image-missing-usage",
        "svg-inconsistent",
        "svg-cost-mismatch",
        "svg-with-invalid-primary",
        "svg-token-sum-overflow",
        "primary-cost-overflow",
        "overflow",
        "unmarked-overflow",
        "invalid",
        "unmarked-invalid",
        "mixed",
    ] {
        for complete in [false, true] {
            if complete
                && matches!(
                    source,
                    "storage-limit"
                        | "image-missing-usage"
                        | "svg-inconsistent"
                        | "svg-cost-mismatch"
                        | "svg-with-invalid-primary"
                        | "svg-token-sum-overflow"
                        | "primary-cost-overflow"
                        | "overflow"
                        | "unmarked-overflow"
                        | "invalid"
                        | "unmarked-invalid"
                        | "mixed"
                )
            {
                continue;
            }
            let account = first
                .create_account("t", Amount::new(100, 100), None)
                .await
                .unwrap();
            let run = first
                .start(RunSpec::new(
                    "t",
                    &format!("usage-window-{source}-{complete}"),
                    account.clone(),
                    "answer",
                ))
                .await
                .unwrap();
            let claim = first.claim(&run, "sender", 0, 10).await.unwrap();
            let reserve = Amount::new(5, 5);
            let target = if source.starts_with("svg-") || source == "image-missing-usage" {
                "image.generate"
            } else {
                "fake"
            };
            let mut request =
                DispatchRequest::new("tool", OperationKind::Tool, target, json!({}), reserve);
            request.recovery_until = Some(20);
            request.quantities.insert("calls".into(), 1);
            let op = first.begin(&claim, request, 0).await.unwrap();
            first.mark_sent(&claim, &op.id, 1).await.unwrap();

            let result = |usage| {
                if source == "failed" {
                    ExternalResult::Failed {
                        code: "TOOL_FAILURE".into(),
                        usage,
                        retry_after: None,
                        repair_hint: None,
                        provider_diagnostic: None,
                        physical_evidence: None,
                    }
                } else {
                    ExternalResult::Applied {
                        output: json!({"finished": true}),
                        external_id: None,
                        usage,
                        physical_evidence: None,
                    }
                }
            };
            let mut usage = Usage::measured(2, 0, 3);
            usage.quantities.insert("calls".into(), 1);
            if !complete {
                match source {
                    "receipt" => usage.output = None,
                    "observation" => {
                        usage.quantities.clear();
                    }
                    "applied" | "storage-limit" => {
                        usage.input = Some(8);
                        usage.micro_usd = None;
                    }
                    "failed" => {
                        usage.output = None;
                        usage.micro_usd = Some(9);
                        usage.quantities.insert("calls".into(), 2);
                    }
                    "image-missing-usage" => {
                        usage = Usage {
                            issue: Some(UsageIssue::Missing),
                            ..Usage::default()
                        };
                    }
                    "svg-inconsistent"
                    | "svg-cost-mismatch"
                    | "svg-with-invalid-primary"
                    | "svg-token-sum-overflow" => {
                        usage = Usage::measured(8, 0, 9);
                        usage.quantities.insert("calls".into(), 2);
                        let mut svg = SvgUsage {
                            model: Some("author".into()),
                            input: Some(4),
                            output: Some(3),
                            total: Some(7),
                            reported: json!({
                                "model": "author", "input_tokens": 4,
                                "output_tokens": 3, "total_tokens": 7
                            }),
                            micro_usd: Some(7),
                            price: Some(SvgAuthorPrice {
                                model: "author".into(),
                                input: 1_000_000,
                                output: 1_000_000,
                                reasoning_in_output: true,
                            }),
                            ..Default::default()
                        };
                        match source {
                            "svg-inconsistent" => {
                                svg.total = Some(8);
                                svg.reported["total_tokens"] = json!(8);
                                svg.micro_usd = None;
                                svg.price = None;
                            }
                            "svg-cost-mismatch" => svg.micro_usd = Some(99),
                            "svg-token-sum-overflow" => {
                                svg.input = Some(u64::MAX - 3);
                                svg.total = Some(u64::MAX);
                                svg.reported["input_tokens"] = json!(u64::MAX - 3);
                                svg.reported["total_tokens"] = json!(u64::MAX);
                                svg.micro_usd = None;
                                svg.price = None;
                            }
                            _ => usage.issue = Some(UsageIssue::Invalid),
                        }
                        usage.svg_usage = Some(Box::new(svg));
                    }
                    "primary-cost-overflow" => {
                        usage = Usage::measured(8, 0, 0);
                        usage.micro_usd = None;
                        usage.issue = Some(UsageIssue::ArithmeticOverflow);
                        usage.quantities.insert("calls".into(), 2);
                    }
                    "overflow" | "unmarked-overflow" => {
                        usage.input = Some(u64::MAX);
                        usage.output = Some(1);
                        usage.micro_usd = Some(99);
                        usage.quantities.insert("calls".into(), 99);
                        if source == "overflow" {
                            usage.issue = Some(UsageIssue::ArithmeticOverflow);
                        }
                    }
                    "invalid" | "unmarked-invalid" | "mixed" => {
                        usage.input = Some(90);
                        usage.micro_usd = Some(99);
                        usage.quantities.insert("calls".into(), 99);
                        if source == "unmarked-invalid" {
                            usage.cached = Some(91);
                        } else {
                            usage.issue = Some(UsageIssue::Invalid);
                        }
                    }
                    _ => unreachable!(),
                }
            }
            if matches!(source, "receipt" | "storage-limit" | "mixed") {
                first
                    .observe_usage_receipt(&claim, &op.id, usage.clone(), 2)
                    .await
                    .unwrap();
                if source == "mixed" {
                    let mut observed = Usage::measured(8, 0, 7);
                    observed.output = None;
                    observed.quantities.insert("calls".into(), 2);
                    first
                        .observe_result(&claim, &op.id, result(observed), 2)
                        .await
                        .unwrap();
                }
                if source == "storage-limit" {
                    let mut observed = Usage::measured(1, 0, 7);
                    observed.output = None;
                    first
                        .observe_result(&claim, &op.id, result(observed), 2)
                        .await
                        .unwrap();
                    first.settle_storage_limit(&claim, &op.id, 2).await.unwrap();
                }
            } else if !complete && matches!(source, "applied" | "failed" | "image-missing-usage") {
                assert_eq!(
                    first.record(&claim, &op.id, result(usage.clone()), 2).await,
                    Err(Error::UsageUnknown)
                );
            } else {
                first
                    .observe_result(&claim, &op.id, result(usage.clone()), 2)
                    .await
                    .unwrap();
            }
            first
                .terminate(&claim, Terminal::Failed("definition unavailable".into()), 3)
                .await
                .unwrap();
            first
                .cleanup(&claim, Progress::Confirmed, Progress::Confirmed, 4)
                .await
                .unwrap();

            let reopened = reopen().await;
            let before = first.get(&run).await.unwrap();
            let balance = first.account(&account).await.unwrap();
            let saved = first.operation(&run, "tool").await.unwrap().unwrap();
            assert_eq!(
                reopened.terminate_at_reservation(&claim, 19).await,
                Err(Error::Pending("operation settlement".into()))
            );
            assert_eq!(reopened.get(&run).await.unwrap(), before);
            assert_eq!(reopened.account(&account).await.unwrap(), balance);
            assert_eq!(
                reopened.operation(&run, "tool").await.unwrap(),
                Some(saved.clone())
            );
            if source == "mixed" {
                assert_eq!(saved.usage_receipt.as_deref(), Some(&usage));
                assert_eq!(saved.usage_observations.len(), 1);
            } else if source.starts_with("svg-")
                || matches!(
                    source,
                    "overflow"
                        | "primary-cost-overflow"
                        | "unmarked-overflow"
                        | "invalid"
                        | "unmarked-invalid"
                )
            {
                assert_eq!(saved.usage_observations, vec![usage.clone()]);
            }

            if complete {
                assert_eq!(
                    reopened.terminate_at_reservation(&claim, 20).await,
                    Err(Error::Pending("operation settlement".into()))
                );
                let current = reopened.claim(&run, "observer", 20, 1).await.unwrap();
                if source == "receipt" {
                    reopened
                        .settle_storage_limit(&current, &op.id, 20)
                        .await
                        .unwrap();
                } else {
                    reopened
                        .record(&current, &op.id, result(usage), 20)
                        .await
                        .unwrap();
                }
                let balance = first.account(&account).await.unwrap();
                assert_eq!(balance.used, Amount::new(2, 3));
                assert_eq!(balance.reserved, Amount::default());
                continue;
            }

            let (left, right) = tokio::join!(
                first.terminate_at_reservation(&claim, 20),
                reopened.terminate_at_reservation(&claim, 20),
            );
            assert_eq!(left, Ok(()), "{source}");
            assert_eq!(right, Ok(()), "{source}");
            let closed = reopened.operation(&run, "tool").await.unwrap().unwrap();
            let mut exception =
                OutcomeException::unsettled("tool", OperationKind::Tool, OperationState::Unknown);
            exception.unsettled = false;
            exception.usage_issue = match source {
                "applied" => Some(UsageIssue::PricingUnavailable),
                "storage-limit" => Some(UsageIssue::Incomplete),
                "failed" => Some(UsageIssue::Incomplete),
                "observation" => Some(UsageIssue::SettlementUnverified),
                "overflow" | "primary-cost-overflow" => Some(UsageIssue::ArithmeticOverflow),
                "image-missing-usage" => Some(UsageIssue::Missing),
                "svg-inconsistent"
                | "svg-cost-mismatch"
                | "svg-with-invalid-primary"
                | "svg-token-sum-overflow"
                | "unmarked-overflow"
                | "invalid"
                | "unmarked-invalid" => Some(UsageIssue::Invalid),
                "mixed" => Some(UsageIssue::Incomplete),
                _ => None,
            };
            expect_operations(&run, vec![exception]);
            assert_eq!(closed.state, OperationState::Unknown);
            assert!(closed.settled);
            assert!(!closed.unknown_usage);
            assert_eq!(closed.finished_at, Some(20));
            assert_eq!(closed.usage_receipt, saved.usage_receipt);
            assert_eq!(closed.usage_observations, saved.usage_observations);
            assert_eq!(closed.unsettled_result, saved.unsettled_result);
            assert_eq!(closed.result, saved.result);
            let after = reopened.get(&run).await.unwrap();
            assert_eq!(after.state, before.state);
            assert_eq!(after.settlement, Progress::Confirmed);
            assert_eq!(after.revision, before.revision + 1);
            let charged = reopened.account(&account).await.unwrap();
            assert_eq!(
                charged.used,
                match source {
                    "applied" => Amount::new(8, 5),
                    "storage-limit" | "mixed" => Amount::new(8, 7),
                    "failed" => Amount::new(5, 9),
                    "svg-inconsistent" | "svg-token-sum-overflow" => Amount::new(8, 9),
                    "svg-cost-mismatch" => Amount::new(15, 9),
                    "primary-cost-overflow" => Amount::new(8, 5),
                    "overflow" | "unmarked-overflow" => Amount::new(5, 99),
                    _ => reserve,
                },
                "{source}",
            );
            assert_eq!(charged.reserved, Amount::default());
            assert_eq!(charged.unknown, 0);
            let tokens_overflowed = matches!(
                source,
                "overflow" | "unmarked-overflow" | "svg-token-sum-overflow"
            );
            assert_eq!(charged.exhausted, tokens_overflowed, "{source}");
            assert_eq!(
                charged.admission(false),
                if tokens_overflowed {
                    Err(Error::BudgetAtLimit)
                } else {
                    Ok(())
                },
                "{source}",
            );
            assert_eq!(
                charged.quantity_used["calls"],
                match source {
                    "failed"
                    | "mixed"
                    | "svg-inconsistent"
                    | "svg-cost-mismatch"
                    | "svg-token-sum-overflow"
                    | "primary-cost-overflow" => 2,
                    "overflow" | "unmarked-overflow" | "unmarked-invalid" => 99,
                    _ => 1,
                },
                "{source}",
            );
            assert_eq!(charged.quantity_reserved["calls"], 0);

            let mut actual = Usage::measured(30, 0, 40);
            actual.quantities.insert("calls".into(), 3);
            let actual = result(actual);
            assert_eq!(
                first.record(&claim, &op.id, actual.clone(), 21).await,
                Err(Error::OwnershipLost)
            );
            let current = reopened.claim(&run, "observer", 21, 1).await.unwrap();
            let late = reopened.late_results(&current, 21).await.unwrap();
            assert_eq!(late.len(), 1);
            assert_eq!(late[0].result, actual);
            assert_eq!(
                reopened.record(&current, &op.id, actual, 21).await,
                Err(Error::Conflict)
            );
            assert_eq!(first.account(&account).await.unwrap(), charged);
            assert_eq!(first.operation(&run, "tool").await.unwrap(), Some(closed));
        }
    }
}

/// Return a reservation that never sent anything, even without a billable attempt.
pub async fn reservation_closure_with_no_send<S: ControlStore>(store: Arc<S>) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "unsent-only", account.clone(), "answer"))
        .await
        .unwrap();
    let claim = store.claim(&run, "sender", 0, 10).await.unwrap();
    let mut request = DispatchRequest::new(
        "tool",
        OperationKind::Tool,
        "fake",
        json!({}),
        Amount::new(5, 5),
    );
    request.quantities.insert("calls".into(), 1);
    store.begin(&claim, request, 0).await.unwrap();
    store.terminate_at_reservation(&claim, 10).await.unwrap();
    let closed = store.get(&run).await.unwrap();
    let outcome = Terminal::OutcomeUnknown("operation outcome unresolved".into());
    assert_eq!(closed.state, RunState::Terminal(outcome));
    expect(
        &run,
        ExpectedOutcome {
            terminal_unknown: true,
            ..ExpectedOutcome::default()
        },
    );
    assert_eq!(closed.delivery, Delivery::None);
    assert_eq!(closed.settlement, Progress::Confirmed);
    assert_eq!(closed.stop, Progress::NotRequired);
    assert_eq!(closed.cleanup, Progress::NotRequired);
    store.terminate_at_reservation(&claim, 10).await.unwrap();
    assert_eq!(store.get(&run).await.unwrap(), closed);
    let saved = store.operation(&run, "tool").await.unwrap().unwrap();
    assert!(saved.settled);
    assert_eq!(saved.send_count, 0);
    let balance = store.account(&account).await.unwrap();
    assert_eq!(balance.used, Amount::default());
    assert_eq!(balance.reserved, Amount::default());
    assert_eq!(
        balance
            .quantity_used
            .get("calls")
            .copied()
            .unwrap_or_default(),
        0
    );
    assert_eq!(
        balance
            .quantity_reserved
            .get("calls")
            .copied()
            .unwrap_or_default(),
        0
    );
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
        (
            "response-after-takeover-at-image-limit",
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
        let takeover = stage == "response-after-takeover-at-image-limit";
        let response_entered = Arc::new(tokio::sync::Notify::new());
        let response_release = Arc::new(tokio::sync::Notify::new());
        if takeover {
            let entered = response_entered.clone();
            f.provider.on_response = Some(Arc::new(move || entered.notify_one()));
            f.provider.response_release = Some(response_release.clone());
        } else if expected_first_error == Some(Error::OwnershipLost) {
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
        let runtime = f.runtime(faulty.clone());
        let drive = runtime.drive(&first);
        let (result, successor) = if takeover {
            let acquire = async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    response_entered.notified(),
                )
                .await
                .expect("the response must wait until the next worker claims the Run");
                f.clock.set(10);
                let successor = store.claim(&f.handle, "second", 10, 100).await.unwrap();
                response_release.notify_one();
                successor
            };
            let (result, successor) = tokio::join!(drive, acquire);
            (result, Some(successor))
        } else {
            (drive.await, None)
        };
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
            if takeover {
                let attempt = f.op(&*store).await;
                assert_eq!(attempt.usage_receipt.as_deref(), Some(&f.provider.usage));
                assert!(!attempt.settled);
                assert_eq!(
                    store.settle_storage_limit(&first, &attempt.id, 10).await,
                    Err(Error::OwnershipLost)
                );
            }
            let successor = match successor {
                Some(successor) => successor,
                None => store.claim(&f.handle, "second", 10, 100).await.unwrap(),
            };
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
