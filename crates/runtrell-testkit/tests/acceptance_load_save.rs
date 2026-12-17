// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, execution::*, memory::MemoryStore, *};
use runtrell_testkit::*;
use serde_json::{Value, json};
use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::{Arc, Mutex, atomic::Ordering},
    task::Poll,
};
use tokio::sync::{Notify, Semaphore};

struct BlockedSave {
    inner: DataStore,
    entered: Arc<Notify>,
    release: Arc<Semaphore>,
}

impl WorkspaceStore for BlockedSave {
    async fn snapshot(&self, a: &Access) -> Result<WorkspaceSnapshot> {
        self.inner.snapshot(a).await
    }
    async fn list(
        &self,
        a: &Access,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<Page<FileVersion>> {
        self.inner.list(a, cursor, limit).await
    }
    async fn read_reserved(
        &self,
        a: &Access,
        path: &str,
        revision: u64,
        offset: u64,
        length: usize,
        reservation: Option<preparation::MemoryReservation>,
    ) -> Result<ByteRange> {
        self.inner
            .read_reserved(a, path, revision, offset, length, reservation)
            .await
    }
    async fn write(
        &self,
        a: &Access,
        path: &str,
        expected: Option<u64>,
        bytes: &[u8],
    ) -> Result<FileVersion> {
        self.inner.write(a, path, expected, bytes).await
    }
    async fn delete(&self, a: &Access, path: &str, expected: u64) -> Result<()> {
        self.inner.delete(a, path, expected).await
    }
    async fn search(
        &self,
        a: &Access,
        query: &str,
        cursor: Option<String>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Page<Match>> {
        self.inner.search(a, query, cursor, limit, max_bytes).await
    }
    async fn merge(
        &self,
        a: &Access,
        base: &WorkspaceSnapshot,
        changes: Vec<Change>,
    ) -> Result<WorkspaceSnapshot> {
        self.inner.merge(a, base, changes).await
    }
}

impl ArtifactStore for BlockedSave {
    async fn stage_named(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: &[u8],
        now: u64,
    ) -> Result<Staged> {
        ArtifactStore::stage_named(&self.inner, a, spec, bytes, now).await
    }
    async fn staged(&self, a: &Access, id: &str) -> Result<Staged> {
        ArtifactStore::staged(&self.inner, a, id).await
    }
    async fn save(&self, a: &Access, staged: Staged, now: u64) -> Result<ArtifactRef> {
        self.entered.notify_one();
        let _permit = self.release.acquire().await.unwrap();
        self.inner.save(a, staged, now).await
    }
    async fn put(
        &self,
        a: &Access,
        bytes: &[u8],
        class: DataClass,
        now: u64,
    ) -> Result<ArtifactRef> {
        self.inner.put(a, bytes, class, now).await
    }
    async fn read_artifact_reserved(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        offset: u64,
        length: usize,
        reservation: Option<preparation::MemoryReservation>,
    ) -> Result<ByteRange> {
        self.inner
            .read_artifact_reserved(a, artifact, offset, length, reservation)
            .await
    }
    async fn save_prepared(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: preparation::PreparedBytes,
        now: u64,
    ) -> Result<ArtifactRef> {
        self.inner.save_prepared(a, spec, bytes, now).await
    }
    async fn delete_artifact(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        now: u64,
    ) -> Result<Progress> {
        self.inner.delete_artifact(a, artifact, now).await
    }
}

impl StandardToolStore for BlockedSave {
    fn policy(&self) -> &StoragePolicy {
        self.inner.policy()
    }
    async fn exact_replace(
        &self,
        a: &Access,
        expected: u64,
        edits: Vec<ExactEdit>,
    ) -> Result<WorkspaceSnapshot> {
        self.inner.exact_replace(a, expected, edits).await
    }
    async fn store_output(
        &self,
        a: &Access,
        operation: &str,
        value: Value,
        inline_limit: usize,
        now: u64,
    ) -> Result<StoredOutput> {
        self.inner
            .store_output(a, operation, value, inline_limit, now)
            .await
    }
}

struct BlockedStop {
    inner: FakeExecutionBackend,
    operation: Mutex<Option<String>>,
    entered: Notify,
    release: Semaphore,
}

impl BlockedStop {
    fn blocks(&self, c: &ToolContext) -> bool {
        self.operation.lock().unwrap().as_ref() == Some(&c.operation)
    }
}

impl ExecutionBackend for BlockedStop {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    async fn acquire(&self, c: &ToolContext, request: &ExecutionRequest) -> Result<ExecutionRef> {
        if matches!(&request.program, Program::Process { args, .. } if args == &["keep-ready"]) {
            *self.operation.lock().unwrap() = Some(c.operation.clone());
        }
        self.inner.acquire(c, request).await
    }

    async fn start(&self, c: &ToolContext, execution: &ExecutionRef) -> Result<()> {
        if self.blocks(c) {
            return Ok(());
        }
        self.inner.start(c, execution).await
    }

    async fn lookup(&self, c: &ToolContext) -> Result<Option<Observation>> {
        self.inner.lookup(c).await
    }

    async fn cancel(&self, c: &ToolContext) -> Result<()> {
        if self.blocks(c) {
            // Delivery of cancellation does not acknowledge physical stop.
            return Ok(());
        }
        self.inner.cancel(c).await
    }

    async fn stop(&self, c: &ToolContext) -> Result<Progress> {
        if self.blocks(c) {
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
        }
        self.inner.stop(c).await
    }

    async fn destroy(&self, c: &ToolContext) -> Result<Progress> {
        self.inner.destroy(c).await
    }
}

async fn poll_once<F: Future>(mut f: Pin<&mut F>) -> Poll<F::Output> {
    poll_fn(|cx| Poll::Ready(f.as_mut().poll(cx))).await
}

#[tokio::test]
async fn cancellation_enforces_stop_deadline_while_execution_output_save_is_blocked() {
    let _outcomes = test_outcomes::guard();
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("t", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "save", account.clone(), "input");
    spec.deadline = Some(10);
    let run = store.start(spec).await.unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let access = Access::owner(Namespace {
        owner: run.clone(),
        agent: "main".into(),
    });
    let data = DataStore::memory(StoragePolicy::default());
    data.write(&access, "input", None, b"source").await.unwrap();
    let base = data.snapshot(&access).await.unwrap();
    let backend = FakeExecutionBackend::default();
    backend.fail_cleanup.store(true, Ordering::SeqCst);
    *backend.output.lock().unwrap() =
        Some(json!({"stdout": [], "stderr": [], "exit": 0, "files": {"out": b"result".to_vec()}}));
    let ledger = MemoryExecutionLedger::default();
    let clock = TestClock::default();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let tool = ExecutionTool::new(
        store.clone(),
        BlockedSave {
            inner: data.clone(),
            entered: entered.clone(),
            release: release.clone(),
        },
        access.clone(),
        ledger.clone(),
        BlockedStop {
            inner: backend,
            operation: Mutex::new(None),
            entered: Notify::new(),
            release: Semaphore::new(0),
        },
        (FakePolicy::default(), clock.clone()),
        ExecutionToolConfig {
            executables: [("fake".into(), ArgumentPolicy::Any)].into_iter().collect(),
            limits: ExecutionLimits {
                stop_ms: 3,
                ..ExecutionLimits::default()
            },
            requires_descendants: false,
            reserve: Amount::new(0, 100),
            summary_bytes: 4,
        },
    );
    let descriptor = tool.descriptor();
    let input = json!({"program":{"Process":{"executable":"fake","args":[]}},"files":["input"],"outputs":["out"]});
    let mut request = DispatchRequest::new(
        "execute",
        OperationKind::Sandbox,
        &descriptor.name,
        input.clone(),
        descriptor.reserve,
    );
    request.version = descriptor.version.clone();
    request.account_binding = descriptor.account.clone();
    request.scope = Some(runtrell::file_tools::catalog_digest(&descriptor));
    request.timeout = Some(descriptor.timeout);
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: vec![tool],
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let tool = &runtime.tools[0];
    // A second execution still owns its resources when cancellation starts.
    // The first execution's Artifact save cannot release or block its stop.
    let mut second_request = request.clone();
    second_request.key = "still-acquired".into();
    let mut second_input = input.clone();
    second_input["program"]["Process"]["args"] = json!(["keep-ready"]);
    second_request.input = second_input.clone();
    assert!(matches!(
        runtime
            .dispatch(
                &claim,
                second_request,
                &descriptor.permission,
                |context| async move { tool.invoke(&context, second_input).await },
                |_| async { panic!("new operation must invoke before lookup") },
            )
            .await
            .unwrap(),
        ExternalResult::Accepted { .. }
    ));
    let second = store
        .operation(&run, "still-acquired")
        .await
        .unwrap()
        .unwrap();

    let first_input = input.clone();
    let lookup_input = input.clone();
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request.clone(),
                &descriptor.permission,
                |context| async move { tool.invoke(&context, first_input).await },
                |context| async move { tool.lookup(&context, lookup_input).await },
            )
            .await
            .unwrap(),
        ambiguous_fixture()
    );
    let op = store.operation(&run, "execute").await.unwrap().unwrap();
    let physical = ledger.get(&run, &op.id).await.unwrap();
    assert!(physical.resources[&Resource::Cpu].released);
    assert!(!physical.resources[&Resource::Disk].released);
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 2);
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::new(0, 200)
    );

    let mut reconcile = std::pin::pin!(runtime.reconcile(&claim));
    // The late response has been collected and disk reclaimed, but publication is blocked.
    tokio::select! {
        () = entered.notified() => {}
        _ = &mut reconcile => panic!("reconciliation returned before saving the execution output"),
    }
    assert!(ledger.get(&run, &op.id).await.unwrap().reclaimed());
    clock.set(1);
    let mut stop = std::pin::pin!(runtime.cancel(&claim, "requested"));
    assert!(poll_once(stop.as_mut()).await.is_pending());
    let mut entered_stop = std::pin::pin!(tool.backend.entered.notified());
    assert_eq!(poll_once(entered_stop.as_mut()).await, Poll::Ready(()));
    let cancelled = store.get(&run).await.unwrap();
    assert_eq!(
        cancelled.state,
        RunState::Terminal(Terminal::Cancelled("requested".into()))
    );
    assert_eq!(
        store.check(&claim, 2, true).await.unwrap_err(),
        Error::Closed
    );
    clock.set(3);
    assert!(poll_once(stop.as_mut()).await.is_pending());
    clock.set(4);
    // The timer wins even though neither the stop nor the save has been released.
    let Poll::Ready(result) = poll_once(stop.as_mut()).await else {
        panic!("cancellation remained blocked at the stop deadline");
    };
    assert_eq!(result.unwrap_err(), Error::UsageUnknown);
    let at_deadline = store.get(&run).await.unwrap();
    assert_eq!(at_deadline.state, cancelled.state);
    assert_ne!(at_deadline.stop, Progress::Confirmed);
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 2);
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::new(0, 200)
    );
    let physical = ledger.get(&run, &second.id).await.unwrap();
    assert!(!physical.resources[&Resource::Cpu].released);
    assert!(!physical.resources[&Resource::Disk].released);
    assert_eq!(data.snapshot(&access).await.unwrap(), base);

    request.key = "forbidden-after-cancel".into();
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request,
                &descriptor.permission,
                |_| async { panic!("terminal Run must not start new work") },
                |_| async { panic!("terminal Run has no existing operation to recover") },
            )
            .await,
        Err(Error::Closed)
    );

    // Confirm the retry while the Artifact save is still blocked. Settlement
    // can resume afterward without changing the terminal outcome.
    *tool.backend.operation.lock().unwrap() = None;
    let mut retry = std::pin::pin!(runtime.cancel(&claim, "requested"));
    assert!(poll_once(retry.as_mut()).await.is_pending());
    let stopped = store.get(&run).await.unwrap();
    assert_eq!(stopped.stop, Progress::Confirmed);
    assert_eq!(stopped.state, cancelled.state);
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::new(0, 200)
    );
    release.add_permits(3);
    let (reconciled, retried) = tokio::join!(&mut reconcile, &mut retry);
    reconciled.unwrap();
    retried.unwrap();
    let current = store.get(&run).await.unwrap();
    assert_eq!(current.state, stopped.state);
    assert_eq!(current.settlement, Progress::Confirmed);
    assert_eq!(data.snapshot(&access).await.unwrap(), base);
    let settled = store
        .operation(&run, &op.request.key)
        .await
        .unwrap()
        .unwrap();
    assert!(settled.settled);
    assert_eq!(settled.send_count, 1);
    let Some(ExternalResult::Applied { output, .. }) = settled.result else {
        panic!("the late response must settle the original operation");
    };
    assert_eq!(output["saved"], false);
    let artifact: ArtifactRef = serde_json::from_value(output["artifact"].clone()).unwrap();
    let bytes = data
        .read_artifact(&access, &artifact, 0, 4096)
        .await
        .unwrap();
    let collected: Value = serde_json::from_slice(bytes.bytes()).unwrap();
    assert_eq!(collected["files"]["out"], json!(b"result".to_vec()));
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 0);
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    assert!(runtime.model.requests.lock().unwrap().is_empty());
}
