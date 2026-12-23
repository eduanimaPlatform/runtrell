// SPDX-License-Identifier: Apache-2.0
use runtrell::{memory::MemoryStore, *};
use runtrell_testkit::SendBody;
use runtrell_testkit::*;
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct Host {
    clock: TestClock,
    observations: ObservationStream,
    replies: Mutex<VecDeque<Option<ApprovalDecision>>>,
    requests: Mutex<Vec<ApprovalRequest>>,
    expire: bool,
    late: bool,
    hold: bool,
    escalate_on_timeout: bool,
    revoke_on_answer: bool,
    revoked: AtomicBool,
}
impl Policy for Host {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        if self.revoked.load(Ordering::SeqCst) {
            Err(Error::PermissionDenied)
        } else {
            Ok(())
        }
    }
    fn observations(&self) -> Option<&ObservationStream> {
        Some(&self.observations)
    }
    fn approval_routes(&self, _: &RunRecord, op: &Operation, _: &str) -> Vec<ApprovalRoute> {
        if op.request.kind != OperationKind::Tool {
            return vec![];
        }
        ["user", "auto_review"]
            .map(|name| ApprovalRoute {
                name: name.into(),
                timeout_ms: 10,
                escalate_on_timeout: self.escalate_on_timeout && name == "user",
            })
            .into()
    }
    async fn review(&self, request: ApprovalRequest) -> Option<ApprovalDecision> {
        self.requests.lock().unwrap().push(request.clone());
        if self.hold {
            std::future::pending::<()>().await;
        }
        if self.escalate_on_timeout && request.route.name == "user" {
            self.clock.set(request.deadline);
            std::future::pending::<()>().await;
        }
        let reply = self.replies.lock().unwrap().pop_front();
        if self.expire && reply.is_none() {
            self.clock.set(request.deadline);
            std::future::pending::<()>().await;
        }
        if self.late {
            self.clock.set(request.deadline);
        }
        self.revoked.store(self.revoke_on_answer, Ordering::SeqCst);
        reply.flatten()
    }
}

type TestRuntime = Runtime<
    MemoryStore,
    FakeModel,
    BusinessTool,
    Host,
    TestClock,
    DecisionValidator,
    DecisionFinalizer,
>;

async fn fixture() -> (TestRuntime, Claim, String) {
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("tenant", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("tenant", "request", account.clone(), "input"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let clock = TestClock::default();
    let runtime = Runtime {
        store,
        model: FakeModel::default(),
        tools: Vec::new(),
        policy: Host {
            clock: clock.clone(),
            observations: ObservationStream::new(64),
            replies: Mutex::default(),
            requests: Mutex::default(),
            expire: false,
            late: false,
            hold: false,
            escalate_on_timeout: false,
            revoke_on_answer: false,
            revoked: AtomicBool::new(false),
        },
        clock,
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    (runtime, claim, account)
}

fn action() -> DispatchRequest {
    let mut request = DispatchRequest::new(
        "action",
        OperationKind::Tool,
        "tool",
        json!({"value": 1}),
        Amount::new(10, 10),
    );
    request.scope = Some("catalog".into());
    request
}

fn escalate() -> Option<ApprovalDecision> {
    Some(ApprovalDecision::Escalate {
        reason: "second review".into(),
    })
}

fn contract(
    replies: Vec<Option<ApprovalDecision>>,
    expire: bool,
    late: bool,
    expected: ApprovalDecision,
    delivered: bool,
    routes: usize,
) {
    block_on(async {
        let (mut runtime, claim, account) = fixture().await;
        let store = &runtime.store;
        let run = claim.run.clone();
        runtime.policy.replies = Mutex::new(replies.into());
        runtime.policy.expire = expire;
        runtime.policy.late = late;
        let mut observation = runtime.policy.observations.subscribe();
        let req = action();
        let sent = AtomicUsize::new(0);
        for _ in 0..2 {
            let receipt = runtime
                .dispatch(
                    &claim,
                    req.clone(),
                    "invoke",
                    |_| async {
                        sent.fetch_add(1, Ordering::SeqCst);
                        Ok(ExternalResult::Applied {
                            physical_evidence: None,
                            output: json!(true),
                            usage: Usage::measured(1, 0, 1),
                            external_id: None,
                        })
                    },
                    |_| async { panic!("settled operation looked up") },
                )
                .await
                .unwrap();
            assert_eq!(matches!(receipt, ExternalResult::Applied { .. }), delivered);
        }
        assert_eq!(sent.load(Ordering::SeqCst), usize::from(delivered));
        let op = store.operation(&run, "action").await.unwrap().unwrap();
        assert_eq!(op.approvals.len(), routes);
        assert_eq!(op.approvals.last().unwrap().decision, Some(expected));
        let requests = runtime.policy.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), routes);
        assert_eq!(requests[0].run, run);
        assert_eq!(requests[0].operation, op.id);
        assert_eq!(requests[0].catalog_revision, "catalog");
        assert_eq!(requests[0].input_digest, digest(&req.input));
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::new(0, 0)
        );
        runtime.cancel(&claim, "stop").await.unwrap();
        runtime.cancel(&claim, "stop").await.unwrap();
        let mut events = vec![];
        while let Ok(event) = observation.try_recv() {
            events.push(event);
        }
        assert!(
            events
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.kind, EventKind::RunFinished(_)))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.kind, EventKind::ItemCompleted(_)))
                .count(),
            1
        );
    });
}

#[test]
fn deny() {
    contract(
        vec![Some(ApprovalDecision::Deny)],
        false,
        false,
        ApprovalDecision::Deny,
        false,
        1,
    );
}
#[test]
fn escalate_then_allow_and_do_not_resend() {
    contract(
        vec![escalate(), Some(ApprovalDecision::AllowOnce)],
        false,
        false,
        ApprovalDecision::AllowOnce,
        true,
        2,
    );
}
#[test]
fn escalate_then_expire() {
    contract(
        vec![escalate()],
        true,
        false,
        ApprovalDecision::Expired,
        false,
        2,
    );
}
#[test]
fn disconnect() {
    contract(
        vec![None],
        false,
        false,
        ApprovalDecision::Disconnected,
        false,
        1,
    );
}
#[test]
fn timeout() {
    contract(vec![], true, false, ApprovalDecision::Expired, false, 1);
}
#[test]
fn late_answer() {
    contract(
        vec![Some(ApprovalDecision::AllowOnce)],
        false,
        true,
        ApprovalDecision::Expired,
        false,
        1,
    );
}

#[test]
fn driver_and_store_agree_after_model_and_tool_items() {
    block_on(async {
        let (mut runtime, claim, _) = fixture().await;
        runtime.model = FakeModel::scripted(vec![
            FakeModel::calls(vec![ToolCall {
                id: "tool-1".into(),
                name: "tool".into(),
                arguments: json!({}),
            }]),
            FakeModel::decision(json!({"decision": "answered"})),
        ]);
        runtime.tools = vec![BusinessTool::new("tool")];
        runtime.policy.replies = Mutex::new([Some(ApprovalDecision::AllowOnce)].into());
        let mut stream = runtime.policy.observations.subscribe();
        let run = runtime.drive(&claim).await.unwrap();
        assert_eq!(run.state, RunState::Terminal(Terminal::Succeeded));
        runtime.drive(&claim).await.unwrap();
        assert_eq!(runtime.tools[0].calls.load(Ordering::SeqCst), 1);
        let mut live = Vec::new();
        while let Ok(event) = stream.try_recv() {
            live.push((event.operation, event.kind));
        }
        let committed = committed_observations(runtime.store.as_ref(), &claim.run)
            .await
            .unwrap();
        assert_eq!(live.len(), committed.len());
        for event in committed {
            assert!(live.contains(&(event.operation, event.kind)));
        }
    });
}

#[test]
fn revoke_permission_while_reviewing() {
    block_on(async {
        let (mut runtime, claim, account) = fixture().await;
        runtime.policy.revoke_on_answer = true;
        runtime.policy.replies = Mutex::new([Some(ApprovalDecision::AllowOnce)].into());
        let result = runtime
            .dispatch(
                &claim,
                action(),
                "invoke",
                |_| async { panic!("revoked operation invoked") },
                |_| async { panic!("unsent operation looked up") },
            )
            .await;
        assert_eq!(result, Err(Error::PermissionDenied));
        let op = runtime
            .store
            .operation(&claim.run, "action")
            .await
            .unwrap()
            .unwrap();
        assert!(op.approvals[0].invalidated);
        assert_eq!(
            runtime.store.account(&account).await.unwrap().reserved,
            Amount::new(0, 0)
        );
    });
}

#[test]
fn cancellation_expires_a_pending_request() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    block_on(async {
        let (mut runtime, claim, account) = fixture().await;
        runtime.policy.hold = true;
        let mut dispatch = std::pin::pin!(runtime.dispatch(
            &claim,
            action(),
            "invoke",
            |_| async { panic!("cancelled operation invoked") },
            |_| async { panic!("unsent operation looked up") }
        ));
        assert_eq!(
            dispatch
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        );
        let accepted = runtime.request_cancellation(&claim, "stop").await.unwrap();
        assert_eq!(
            accepted.cancellation_status(),
            Some(CancellationStatus::StopConfirmed)
        );
        runtime.clock.set(10);
        assert_eq!(dispatch.await, Err(Error::Closed));
        runtime.reconcile(&claim).await.unwrap();
        let op = runtime
            .store
            .operation(&claim.run, "action")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Cancelled));
        assert_eq!(
            runtime.store.account(&account).await.unwrap().reserved,
            Amount::new(0, 0)
        );
    });
}

#[test]
fn cancellation_acceptance_does_not_confirm_a_sent_operation_has_stopped() {
    block_on(async {
        let (runtime, claim, _) = fixture().await;
        let op = runtime.store.begin(&claim, action(), 0).await.unwrap();
        runtime.store.mark_sent(&claim, &op.id, 0).await.unwrap();
        let accepted = runtime.request_cancellation(&claim, "stop").await.unwrap();
        assert_eq!(
            accepted.cancellation_status(),
            Some(CancellationStatus::Accepted)
        );
        runtime
            .store
            .cleanup(&claim, Progress::Confirmed, Progress::Pending, 0)
            .await
            .unwrap();
        runtime
            .store
            .cleanup(&claim, Progress::Unknown, Progress::Pending, 0)
            .await
            .unwrap();
        let run = runtime.store.get(&claim.run).await.unwrap();
        assert_eq!(
            run.cancellation_status(),
            Some(CancellationStatus::StopConfirmed)
        );
    });
}

#[test]
fn first_route_timeout_can_escalate() {
    block_on(async {
        let (mut runtime, claim, _) = fixture().await;
        runtime.policy.escalate_on_timeout = true;
        runtime.policy.replies = Mutex::new([Some(ApprovalDecision::AllowOnce)].into());
        runtime
            .dispatch(
                &claim,
                action(),
                "invoke",
                |_| async {
                    Ok(ExternalResult::Applied {
                        physical_evidence: None,
                        output: json!(true),
                        usage: Usage::measured(1, 0, 1),
                        external_id: None,
                    })
                },
                |_| async { panic!("unsent operation looked up") },
            )
            .await
            .unwrap();
        let op = runtime
            .store
            .operation(&claim.run, "action")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Expired));
        assert_eq!(op.approvals[1].decision, Some(ApprovalDecision::AllowOnce));
        assert_eq!(op.send_count, 1);
    });
}
