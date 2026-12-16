// SPDX-License-Identifier: Apache-2.0
use runtrell::test_outcomes::{OutcomeException, expect_operations};
use runtrell::{assembly::RegisteredTool, data::*, execution::*, memory::MemoryStore, *};
use runtrell_testkit::*;
use serde_json::json;
use std::{
    future::pending,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::sync::{Notify, Semaphore};

#[derive(Clone, Default)]
struct ExecutionPolicy {
    execute_revoked: Arc<AtomicBool>,
    reconcile_revoked: Arc<AtomicBool>,
}

impl Policy for ExecutionPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, permission: &str) -> Result<()> {
        if permission == "execute" && self.execute_revoked.load(Ordering::SeqCst)
            || permission == "reconcile" && self.reconcile_revoked.load(Ordering::SeqCst)
        {
            return Err(Error::PermissionDenied);
        }
        Ok(())
    }
}

struct PausedExecution {
    backend: FakeExecutionBackend,
    acquiring: Notify,
    acquired: Semaphore,
    running: Notify,
    acquisitions: AtomicUsize,
    starts: AtomicUsize,
    lookups: AtomicUsize,
    pause_lookup: bool,
    looking_up: Notify,
    lookup_ready: Semaphore,
    destroys: AtomicUsize,
    stops: Mutex<Vec<ToolContext>>,
}

#[derive(Clone)]
struct RecordedBackend(Arc<PausedExecution>);

impl ExecutionBackend for RecordedBackend {
    fn capabilities(&self) -> Capabilities {
        self.0.backend.capabilities()
    }

    async fn acquire(&self, context: &ToolContext, req: &ExecutionRequest) -> Result<ExecutionRef> {
        assert_eq!(self.0.acquisitions.fetch_add(1, Ordering::SeqCst), 0);
        let execution = self.0.backend.acquire(context, req).await?;
        self.0.acquiring.notify_one();
        self.0.acquired.acquire().await.unwrap().forget();
        Ok(execution)
    }

    async fn start(&self, _: &ToolContext, _: &ExecutionRef) -> Result<()> {
        self.0.starts.fetch_add(1, Ordering::SeqCst);
        self.0.running.notify_one();
        pending().await
    }

    async fn lookup(&self, context: &ToolContext) -> Result<Option<Observation>> {
        let count = self.0.lookups.fetch_add(1, Ordering::SeqCst);
        let mut observation = self.0.backend.lookup(context).await?;
        if self.0.pause_lookup {
            match count {
                0 => observation.as_mut().unwrap().state = ExecutionState::Running,
                1 => {
                    self.0.looking_up.notify_one();
                    self.0.lookup_ready.acquire().await.unwrap().forget();
                    let execution = &observation.as_ref().unwrap().execution;
                    self.0.backend.start(context, execution).await?;
                    observation = self.0.backend.lookup(context).await?;
                }
                _ => {}
            }
        }
        Ok(observation)
    }

    async fn cancel(&self, context: &ToolContext) -> Result<()> {
        self.0.backend.cancel(context).await
    }

    async fn stop(&self, context: &ToolContext) -> Result<Progress> {
        self.0.stops.lock().unwrap().push(context.clone());
        self.0.backend.stop(context).await
    }

    async fn destroy(&self, context: &ToolContext) -> Result<Progress> {
        self.0.destroys.fetch_add(1, Ordering::SeqCst);
        self.0.backend.destroy(context).await
    }
}

#[tokio::test]
async fn registered_execution_requests_stop_when_revoked_during_acquire() {
    stops_after_revocation(false, false, false, false).await;
}

#[tokio::test]
async fn registered_execution_requests_stop_when_successor_finds_revocation() {
    stops_after_revocation(true, false, false, false).await;
}

#[tokio::test]
async fn registered_execution_rechecks_after_poll_lookup() {
    stops_after_revocation(true, true, false, false).await;
}

#[tokio::test]
async fn direct_execution_rechecks_after_poll_lookup() {
    stops_after_revocation(true, true, true, false).await;
}

#[tokio::test]
async fn registered_execution_rechecks_reconcile_after_poll_lookup() {
    stops_after_revocation(true, true, false, true).await;
}

async fn stops_after_revocation(
    takeover: bool,
    pause_lookup: bool,
    direct: bool,
    reconcile_only: bool,
) {
    let _outcomes = test_outcomes::guard();
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("tenant", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "tenant",
            "revoked-execution",
            account,
            "execute",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "first", 0, 100).await.unwrap();
    let access = Access::owner(Namespace {
        owner: run.clone(),
        agent: "main".into(),
    });
    let workspace = DataStore::memory(StoragePolicy::default());
    let base = workspace.snapshot(&access).await.unwrap();
    let backend = Arc::new(PausedExecution {
        backend: FakeExecutionBackend::default(),
        acquiring: Notify::new(),
        acquired: Semaphore::new(0),
        running: Notify::new(),
        acquisitions: AtomicUsize::new(0),
        starts: AtomicUsize::new(0),
        lookups: AtomicUsize::new(0),
        pause_lookup,
        looking_up: Notify::new(),
        lookup_ready: Semaphore::new(0),
        destroys: AtomicUsize::new(0),
        stops: Mutex::new(vec![]),
    });
    let ledger = MemoryExecutionLedger::default();
    let policy = ExecutionPolicy::default();
    let clock = TestClock::default();
    let tool = ExecutionTool::new(
        store.clone(),
        workspace.clone(),
        access.clone(),
        ledger.clone(),
        RecordedBackend(backend.clone()),
        (policy.clone(), clock.clone()),
        ExecutionToolConfig {
            executables: [("fake".into(), ArgumentPolicy::Any)].into(),
            limits: ExecutionLimits::default(),
            requires_descendants: false,
            reserve: Amount::new(0, 5),
            summary_bytes: 32,
        },
    );
    let model = FakeModel::scripted(vec![FakeModel::calls(vec![ToolCall {
        id: "code".into(),
        name: tool.descriptor().name,
        arguments: json!({"program":{"Process":{"executable":"fake","args":[]}},"files":[],"outputs":["result"]}),
    }])]);
    let runtime = Runtime {
        store: store.clone(),
        model: model.clone(),
        tools: vec![RegisteredTool::new(tool)],
        policy: policy.clone(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };

    let run_execution = |claim: Claim| {
        let runtime = &runtime;
        let ledger = &ledger;
        let backend = RecordedBackend(backend.clone());
        async move {
            if direct {
                runtime
                    .execute_backend(
                        &claim,
                        "direct",
                        ExecutionRequest::process("fake", vec![]),
                        Amount::new(0, 5),
                        ledger,
                        &backend,
                    )
                    .await
                    .map(|_| ())
            } else {
                runtime.drive(&claim).await.map(|_| ())
            }
        }
    };
    let mut first = Box::pin(run_execution(claim.clone()));
    tokio::select! {
        () = backend.acquiring.notified() => {}
        result = &mut first => panic!("drive completed before acquire waited: {result:?}"),
    }
    let op = store
        .list_operations(&run)
        .await
        .unwrap()
        .into_iter()
        .find(|op| op.request.kind == OperationKind::Sandbox)
        .unwrap();
    assert_eq!(op.send_count, 1);
    let stop_claim = if takeover {
        backend.acquired.add_permits(1);
        tokio::select! {
            () = backend.running.notified() => {}
            result = &mut first => panic!("drive completed before execution started: {result:?}"),
        }
        drop(first);
        clock.set(claim.lease_until);
        let successor = store
            .claim(&run, "successor", clock.now(), 100)
            .await
            .unwrap();
        let mut recovery = Box::pin(async {
            if reconcile_only {
                runtime.reconcile(&successor).await
            } else {
                run_execution(successor.clone()).await
            }
        });
        if pause_lookup {
            tokio::select! {
                () = backend.looking_up.notified() => {}
                result = &mut recovery => panic!("recovery completed before lookup waited: {result:?}"),
            }
        }
        if reconcile_only {
            policy.reconcile_revoked.store(true, Ordering::SeqCst);
        } else {
            policy.execute_revoked.store(true, Ordering::SeqCst);
        }
        backend.lookup_ready.add_permits(1);
        let result = recovery.await;
        assert_eq!(backend.destroys.load(Ordering::SeqCst), 0);
        if direct || reconcile_only {
            assert_eq!(result, Err(Error::PermissionDenied));
        } else {
            result.unwrap();
        }
        successor
    } else {
        policy.execute_revoked.store(true, Ordering::SeqCst);
        backend.acquired.add_permits(1);
        first.await.unwrap();
        claim
    };

    {
        let expected = if takeover {
            OutcomeException::unsettled(
                &op.request.key,
                OperationKind::Sandbox,
                OperationState::Sent,
            )
        } else {
            OutcomeException::unresolved(
                &op.request.key,
                OperationKind::Sandbox,
                AmbiguityReason::InvocationInterrupted,
            )
        };
        expect_operations(&run, [expected]);
        let stops = backend.stops.lock().unwrap();
        if reconcile_only {
            assert!(stops.is_empty());
        } else {
            let stop = stops
                .first()
                .expect("revocation must stop the bound environment");
            assert_eq!(stop.permission, "cancel");
            assert_eq!(stop.claim, stop_claim);
            assert_eq!(stop.operation, op.id);
            assert!(stop.managed_send.is_none());
            assert_eq!(stops.len(), 1);
        }
    }
    assert_eq!(backend.starts.load(Ordering::SeqCst), usize::from(takeover));
    assert_eq!(
        backend.lookups.load(Ordering::SeqCst),
        if pause_lookup { 2 } else { 0 }
    );
    assert_eq!(backend.destroys.load(Ordering::SeqCst), 0);
    let record = ledger.get(&run, &op.id).await.unwrap();
    assert_eq!(record.cancel_requested, !reconcile_only);
    assert!(!record.resources[&Resource::Disk].released);
    if reconcile_only {
        assert!(record.observation.is_none());
    } else {
        assert!(record.observation.unwrap().result.is_none());
    }
    assert_eq!(workspace.snapshot(&access).await.unwrap(), base);
    assert_eq!(model.requests.lock().unwrap().len(), usize::from(!direct));
    assert!(
        !store
            .operation(&run, &op.request.key)
            .await
            .unwrap()
            .unwrap()
            .settled
    );
}
