// SPDX-License-Identifier: Apache-2.0
use runtrell::{execution::*, memory::MemoryStore, *};
use runtrell_testkit::{FakeExecutionBackend, FakeModel, block_on, runtime};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[derive(Clone, Copy)]
enum BackendEvent {
    Running,
    StartupFailure,
    Disconnected,
    EnvironmentLost,
    TimedOut,
}

struct BoundaryBackend {
    fixture: FakeExecutionBackend,
    acquire_waiting: AtomicBool,
    version: &'static str,
    event: BackendEvent,
    observation: Mutex<Option<Observation>>,
    acquisitions: AtomicUsize,
    starts: AtomicUsize,
    lookups: AtomicUsize,
    stopped: Mutex<Vec<ToolContext>>,
}

impl BoundaryBackend {
    fn new(version: &'static str, event: BackendEvent) -> Self {
        Self {
            fixture: FakeExecutionBackend::default(),
            acquire_waiting: AtomicBool::new(false),
            version,
            event,
            observation: Mutex::new(None),
            acquisitions: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
            stopped: Mutex::new(Vec::new()),
        }
    }
}

impl ExecutionBackend for BoundaryBackend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            runtime_version: self.version.into(),
            isolation: Isolation::Untrusted,
            ..self.fixture.capabilities()
        }
    }

    async fn acquire(&self, ctx: &ToolContext, request: &ExecutionRequest) -> Result<ExecutionRef> {
        self.supports(request)?;
        self.acquisitions.fetch_add(1, Ordering::SeqCst);
        let execution = ExecutionRef {
            owner: ctx.claim.run.clone(),
            id: ctx.operation.clone(),
            runtime_version: self.version.into(),
        };
        *self.observation.lock().unwrap() = Some(Observation {
            execution: execution.clone(),
            state: ExecutionState::Ready,
            result: None,
            failure: None,
            cost_micro_usd: Some(0),
            released_resources: Default::default(),
        });
        std::future::poll_fn(|_| {
            if self.acquire_waiting.load(Ordering::SeqCst) {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(())
            }
        })
        .await;
        Ok(execution)
    }

    async fn start(&self, _: &ToolContext, execution: &ExecutionRef) -> Result<()> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let mut observation = self.observation.lock().unwrap();
        let current = observation.as_mut().unwrap();
        assert_eq!(&current.execution, execution);
        current.state = ExecutionState::Running;
        let failure = match self.event {
            BackendEvent::StartupFailure => Some("START_REJECTED"),
            BackendEvent::TimedOut => Some("DEADLINE_EXCEEDED"),
            _ => None,
        };
        if let Some(code) = failure {
            current.state = ExecutionState::Stopped;
            current.failure = Some(code.into());
            current
                .released_resources
                .extend([Resource::Cpu, Resource::Memory, Resource::Pid]);
        }
        Ok(())
    }

    async fn lookup(&self, _: &ToolContext) -> Result<Option<Observation>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if matches!(self.event, BackendEvent::Disconnected) {
            return Err(Error::Storage);
        }
        let mut observation = self.observation.lock().unwrap().clone();
        if matches!(self.event, BackendEvent::EnvironmentLost)
            && let Some(observation) = observation.as_mut()
        {
            observation.state = ExecutionState::Unknown;
            observation.failure = Some("ENVIRONMENT_LOST".into());
            observation.cost_micro_usd = None;
        }
        Ok(observation)
    }

    async fn cancel(&self, _: &ToolContext) -> Result<()> {
        let mut observation = self.observation.lock().unwrap();
        if let Some(current) = observation.as_mut() {
            current.state = ExecutionState::Stopped;
            current.failure = Some("CANCELLED".into());
            current
                .released_resources
                .extend([Resource::Cpu, Resource::Memory, Resource::Pid]);
        }
        Ok(())
    }

    async fn stop(&self, ctx: &ToolContext) -> Result<Progress> {
        self.stopped.lock().unwrap().push(ctx.clone());
        self.cancel(ctx).await?;
        Ok(Progress::Confirmed)
    }

    async fn destroy(&self, _: &ToolContext) -> Result<Progress> {
        let mut observation = self.observation.lock().unwrap();
        let current = observation.as_mut().unwrap();
        assert_eq!(current.state, ExecutionState::Stopped);
        current.state = ExecutionState::Destroyed;
        current
            .released_resources
            .extend([Resource::Disk, Resource::Volume]);
        Ok(Progress::Confirmed)
    }
}

async fn claimed(store: &MemoryStore, key: &str) -> (Claim, String) {
    let account = store
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("tenant", key, account.clone(), "execute"))
        .await
        .unwrap();
    (store.claim(&run, "first", 0, 100).await.unwrap(), account)
}

#[derive(Default)]
struct ExecutionPolicy {
    revoked: AtomicBool,
    stop_enabled: AtomicBool,
}

impl Policy for ExecutionPolicy {
    fn provider_quota_group(&self, _: &RunRecord, _: &DispatchRequest) -> Result<Option<String>> {
        Ok(Some("execution".into()))
    }

    fn authorize(&self, _: &RunRecord, target: &str, permission: &str) -> Result<()> {
        let allowed = match (target, permission) {
            ("original", "cancel") => self.stop_enabled.load(Ordering::SeqCst),
            ("original" | "replacement", "execute") => !self.revoked.load(Ordering::SeqCst),
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}

#[test]
fn revocation_during_acquire_stops_the_bound_environment() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };

    block_on(async {
        let store = Arc::new(MemoryStore::new(Capacity {
            provider_quota: [("execution".into(), 1)].into(),
            ..Capacity::default()
        }));
        let (claim, _) = claimed(&store, "revoked-acquire").await;
        let base = runtime(store.clone(), FakeModel::default(), vec![]);
        let rt = Runtime {
            policy: ExecutionPolicy::default(),
            store: base.store,
            model: base.model,
            tools: base.tools,
            clock: base.clock,
            validator: base.validator,
            finalizer: base.finalizer,
        };
        rt.policy.stop_enabled.store(true, Ordering::SeqCst);
        let ledger = MemoryExecutionLedger::default();
        let backend = BoundaryBackend::new("original", BackendEvent::Running);
        backend.acquire_waiting.store(true, Ordering::SeqCst);
        let mut request = ExecutionRequest::process("fixture-only", vec![]);
        request.limits.isolation = Isolation::Untrusted;
        let mut acquire = pin!(rt.execute_backend(
            &claim,
            "code",
            request,
            Amount::new(0, 5),
            &ledger,
            &backend,
        ));
        assert!(
            acquire
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert_eq!(backend.acquisitions.load(Ordering::SeqCst), 1);
        rt.policy.revoked.store(true, Ordering::SeqCst);
        backend.acquire_waiting.store(false, Ordering::SeqCst);
        let _ = acquire.await;
        let op = store.operation(&claim.run, "code").await.unwrap().unwrap();
        let stops = backend.stopped.lock().unwrap();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].operation, op.id);
        assert_eq!(stops[0].permission, "cancel");
        assert_eq!(stops[0].claim, claim);
        assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
        assert_eq!(backend.lookups.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn changed_sandbox_binding_cannot_replace_a_revoked_retained_process() {
    block_on(async {
        let store = Arc::new(MemoryStore::new(Capacity {
            provider_quota: [("execution".into(), 1)].into(),
            ..Capacity::default()
        }));
        let (claim, _) = claimed(&store, "revoked-process").await;
        let base = runtime(store.clone(), FakeModel::default(), vec![]);
        let rt = Runtime {
            store: base.store,
            model: base.model,
            tools: base.tools,
            clock: base.clock,
            validator: base.validator,
            finalizer: base.finalizer,
            policy: ExecutionPolicy::default(),
        };
        let ledger = MemoryExecutionLedger::default();
        let original = BoundaryBackend::new("original", BackendEvent::Running);
        let replacement = BoundaryBackend::new("replacement", BackendEvent::Running);
        let mut request = ExecutionRequest::process("fixture-only", vec![]);
        request.limits.isolation = Isolation::Untrusted;
        let reserve = Amount::new(0, 5);
        assert!(matches!(
            rt.execute_backend(&claim, "code", request.clone(), reserve, &ledger, &original)
                .await
                .unwrap(),
            ExternalResult::Accepted { .. }
        ));
        let op = store.operation(&claim.run, "code").await.unwrap().unwrap();
        assert_eq!(
            ledger
                .get(&claim.run, &op.id)
                .await
                .unwrap()
                .observation
                .unwrap()
                .state,
            ExecutionState::Running
        );

        let successor = store
            .claim(&claim.run, "successor", 101, 100)
            .await
            .unwrap();
        rt.clock.set(101);
        rt.policy.revoked.store(true, Ordering::SeqCst);
        assert_eq!(
            rt.execute_backend(
                &successor,
                "code",
                request.clone(),
                reserve,
                &ledger,
                &replacement
            )
            .await,
            Err(Error::Conflict)
        );
        assert_eq!(replacement.acquisitions.load(Ordering::SeqCst), 0);
        assert!(replacement.stopped.lock().unwrap().is_empty());
        let lookups = original.lookups.load(Ordering::SeqCst);
        assert_eq!(
            rt.execute_backend(
                &successor,
                "code",
                request.clone(),
                reserve,
                &ledger,
                &original
            )
            .await,
            Err(Error::PermissionDenied)
        );
        assert!(original.stopped.lock().unwrap().is_empty());
        assert!(
            !ledger
                .get(&claim.run, &op.id)
                .await
                .unwrap()
                .cancel_requested
        );
        rt.policy.stop_enabled.store(true, Ordering::SeqCst);
        assert!(
            rt.execute_backend(&claim, "code", request.clone(), reserve, &ledger, &original)
                .await
                .is_err()
        );
        assert!(original.stopped.lock().unwrap().is_empty());
        assert_eq!(
            rt.execute_backend(&successor, "code", request, reserve, &ledger, &original)
                .await,
            Err(Error::PermissionDenied)
        );
        assert_eq!(original.starts.load(Ordering::SeqCst), 1);
        assert_eq!(original.acquisitions.load(Ordering::SeqCst), 1);
        assert_eq!(original.lookups.load(Ordering::SeqCst), lookups);
        {
            let requests = original.stopped.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].claim, successor);
            assert_eq!(requests[0].operation, op.id);
            assert_eq!(requests[0].permission, "cancel");
            assert!(requests[0].managed_send.is_none());
        }
        let retained = ledger.get(&claim.run, &op.id).await.unwrap();
        assert!(retained.cancel_requested);
        let observation = retained.observation.unwrap();
        assert!(matches!(
            observation.state,
            ExecutionState::Stopped | ExecutionState::Destroyed
        ));
        assert!(observation.released_resources.contains(&Resource::Cpu));
        assert!(observation.result.is_none());
    });
}

#[test]
fn isolated_execution_distinguishes_failure_and_uncertainty_without_fallback() {
    block_on(async {
        for (key, event, confirmed_failure) in [
            (
                "startup",
                BackendEvent::StartupFailure,
                Some("START_REJECTED"),
            ),
            ("disconnect", BackendEvent::Disconnected, None),
            ("environment-loss", BackendEvent::EnvironmentLost, None),
            ("timeout", BackendEvent::TimedOut, Some("DEADLINE_EXCEEDED")),
        ] {
            let store = Arc::new(MemoryStore::default());
            let (claim, account) = claimed(&store, key).await;
            let rt = runtime(store.clone(), FakeModel::default(), vec![]);
            let backend = BoundaryBackend::new("isolated", event);
            let ledger = MemoryExecutionLedger::default();
            let marker = std::env::temp_dir().join(format!(
                "runtrell-isolation-fallback-{}-{key}",
                std::process::id()
            ));
            assert!(!marker.exists());
            let mut request = ExecutionRequest::process(
                "/bin/sh",
                vec![
                    "-c".into(),
                    r#"printf fallback > "$1""#.into(),
                    "fixture".into(),
                    marker.to_str().unwrap().into(),
                ],
            );
            request.limits.isolation = Isolation::Untrusted;
            let reserve = Amount::new(0, 5);
            let first = rt
                .execute_backend(&claim, "code", request.clone(), reserve, &ledger, &backend)
                .await
                .unwrap();
            if let Some(expected_code) = confirmed_failure {
                assert!(
                    matches!(first, ExternalResult::Failed { ref code, .. } if code == expected_code)
                );
                assert!(ledger.pending().await.unwrap().is_empty());
                assert_eq!(
                    store.account(&account).await.unwrap().reserved,
                    Amount::default()
                );
            } else {
                assert!(
                    first.ambiguity().is_some() || matches!(first, ExternalResult::Accepted { .. })
                );
                assert_eq!(store.account(&account).await.unwrap().reserved, reserve);
                let recovered = rt
                    .execute_backend(&claim, "code", request, reserve, &ledger, &backend)
                    .await;
                match event {
                    BackendEvent::Disconnected => assert_eq!(recovered, Err(Error::UsageUnknown)),
                    BackendEvent::EnvironmentLost => {
                        assert!(matches!(recovered, Ok(ExternalResult::Accepted { .. })))
                    }
                    _ => unreachable!(),
                }
                let operation = store.operation(&claim.run, "code").await.unwrap().unwrap();
                assert_eq!(
                    operation.lookup_failure,
                    matches!(event, BackendEvent::Disconnected).then_some(LookupFailure::Transport)
                );
                let pending = ledger.get(&claim.run, &operation.id).await.unwrap();
                assert!(!pending.reclaimed());
                match event {
                    BackendEvent::Disconnected => assert!(pending.observation.is_none()),
                    BackendEvent::EnvironmentLost => {
                        let observation = pending.observation.unwrap();
                        assert_eq!(observation.state, ExecutionState::Unknown);
                        assert_eq!(observation.failure.as_deref(), Some("ENVIRONMENT_LOST"));
                        assert!(observation.released_resources.is_empty());
                    }
                    _ => unreachable!(),
                }
            }
            assert!(!marker.exists());
            assert_eq!(backend.acquisitions.load(Ordering::SeqCst), 1);
            assert_eq!(backend.starts.load(Ordering::SeqCst), 1);
            assert_eq!(store.operations(&claim.run).await.unwrap().len(), 1);
        }
    });
}
