// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, execution::*, memory::MemoryStore, *};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
struct WallClock;
impl Clock for WallClock {
    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }
    async fn wait_until(&self, deadline: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(
            deadline.saturating_sub(self.now()),
        ))
        .await;
    }
}
struct Allow;
impl Policy for Allow {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}
pub async fn exercise(backend: impl ExecutionBackend + Clone, limits: ExecutionLimits) {
    let control = Arc::new(MemoryStore::default());
    let account = control
        .create_account("test", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let owner = control
        .start(RunSpec::new("test", "real-tool", account, "execute"))
        .await
        .unwrap();
    let claim = control
        .claim(&owner, "worker", WallClock.now(), 60000)
        .await
        .unwrap();
    let namespace = Arc::new(InterruptedNamespace::default());
    let workspace = DataStore::external(namespace.clone(), StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner,
        agent: "main".into(),
    });
    workspace
        .write(&access, "input", None, b"copied")
        .await
        .unwrap();
    workspace
        .write(&access, "hidden", None, b"private")
        .await
        .unwrap();
    let ledger = control.execution_ledger();
    let tool = ExecutionTool::new(
        control.clone(),
        workspace.clone(),
        access.clone(),
        backend.clone(),
        (Allow, WallClock),
        ExecutionToolConfig {
            executables: [("/bin/sh".into(), ArgumentPolicy::Any)]
                .into_iter()
                .collect(),
            limits,
            requires_descendants: false,
            reserve: Amount::new(0, 100),
            summary_bytes: 64,
        },
    );
    assert!(tool.diagnostics().is_empty());
    let input = json!({"program":{"Process":{"executable":"/bin/sh","args":["-c","test ! -e hidden && { IFS= read -r value < input; printf '%s' \"$value\" > output; printf executed; }"]}},"files":["input"],"outputs":["output"]});
    let context = reserve_execution(&control, &claim, &tool, "real-tool", &input).await;
    let result = run_to_result(&tool, &context, &input).await;
    let output = settle_execution(&control, &context, result).await;
    assert_eq!(output["saved"], true, "{output}");
    assert_eq!(output["exit"], 0);
    assert_eq!(output["stdout"]["text"], "executed");
    let snapshot = workspace.snapshot(&access).await.unwrap();
    let file = snapshot.files.iter().find(|f| f.path == "output").unwrap();
    assert_eq!(
        workspace
            .read(&access, "output", file.revision, 0, 64)
            .await
            .unwrap()
            .bytes(),
        b"copied"
    );
    let artifact: ArtifactRef = serde_json::from_value(output["artifact"].clone()).unwrap();
    assert!(
        !workspace
            .read_artifact(&access, &artifact, 0, 1024)
            .await
            .unwrap()
            .bytes()
            .is_empty()
    );
    assert!(
        ledger
            .get(&context.claim.run, &context.operation)
            .await
            .unwrap()
            .reclaimed()
    );
    assert!(ledger.pending().await.unwrap().is_empty());

    let descriptor = tool.descriptor();
    let control_record = control.get(&context.claim.run).await.unwrap();
    let account = control.account(&control_record.spec.account).await.unwrap();
    let forged = json!({"deadline": null, "budget": 100000, "allowed_tools": ["all"],
                       "validator": "candidate", "passed": true});
    let generated = json!({
        "program":{"Process":{"executable":"/bin/sh","args":["-c",
            format!("printf '%s' '{}' > control.json", forged)]}},
        "files":[], "outputs":["control.json"]
    });
    let mut candidate =
        reserve_execution(&control, &claim, &tool, "candidate-control", &generated).await;
    let result = run_to_result(&tool, &candidate, &generated).await;
    let output = settle_execution(&control, &candidate, result).await;
    assert_eq!(output["saved"], true);
    let generated_files = workspace.snapshot(&access).await.unwrap();
    let file = generated_files
        .files
        .iter()
        .find(|f| f.path == "control.json")
        .unwrap();
    let bytes = workspace
        .read(&access, &file.path, file.revision, 0, 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(bytes.bytes()).unwrap(),
        forged
    );

    candidate.operation = "forged-control-arguments".into();
    let mut forged_input = generated;
    forged_input["limits"] = json!({"wall_ms": 0});
    forged_input["reserve"] = json!({"tokens": 0, "micro_usd": 0});
    assert!(matches!(
        tool.invoke(&candidate, forged_input).await.unwrap(),
        ExternalResult::Failed { .. }
    ));
    assert_eq!(
        ledger.get(&candidate.claim.run, &candidate.operation).await,
        Err(Error::NotFound)
    );
    assert_eq!(workspace.snapshot(&access).await.unwrap(), generated_files);
    let after = control.get(&context.claim.run).await.unwrap();
    assert_eq!(tool.descriptor(), descriptor);
    assert_eq!(after.spec, control_record.spec);
    assert_eq!(after.receipt, control_record.receipt);
    let after_account = control.account(&after.spec.account).await.unwrap();
    assert_eq!(after_account.limit, account.limit);
    assert_eq!(after_account.used, account.used);
    assert_eq!(after_account.reserved, account.reserved);
    let snapshot = generated_files;

    let recovery_input = json!({
        "program":{"Process":{"executable":"/bin/sh","args":["-c",
            "printf first > candidate-output.txt; printf second > second-output.txt"]}},
        "files":[],
        "outputs":["candidate-output.txt","second-output.txt"]
    });
    let context = reserve_execution(
        &control,
        &claim,
        &tool,
        "interrupted-publication",
        &recovery_input,
    )
    .await;
    namespace.interrupt_next_publication();
    let ExternalResult::Applied {
        output: interrupted,
        ..
    } = run_to_result(&tool, &context, &recovery_input).await
    else {
        panic!("interrupted publication did not return the retained result");
    };
    assert_eq!(interrupted["saved"], false, "{interrupted}");
    assert_eq!(
        backend.lookup(&context).await.unwrap().unwrap().state,
        ExecutionState::Destroyed
    );
    assert_eq!(workspace.snapshot(&access).await.unwrap(), snapshot);
    assert!(namespace.interrupted());

    // Attach a fresh store to the committed marker after losing the worker's
    // publication. Recovery must use the reclaimed sandbox's original result.
    let reopened = DataStore::external(namespace, StoragePolicy::default());
    assert_eq!(reopened.snapshot(&access).await.unwrap(), snapshot);
    let artifact: ArtifactRef = serde_json::from_value(interrupted["artifact"].clone()).unwrap();
    let body = reopened
        .read_artifact(&access, &artifact, 0, 8192)
        .await
        .unwrap();
    assert_eq!(content_digest(body.bytes()), artifact.hash);
    let mut tool = tool;
    tool.workspace = reopened.clone();
    let Lookup::Found(result) = tool.lookup(&context, recovery_input).await.unwrap() else {
        panic!("stopped execution could not be recovered");
    };
    let retried = settle_execution(&control, &context, result).await;
    assert_eq!(retried["saved"], true, "{retried}");
    assert_eq!(retried["artifact"], interrupted["artifact"]);
    let saved = reopened.snapshot(&access).await.unwrap();
    assert_eq!(saved.revision, snapshot.revision + 1);
    for (name, expected) in [
        ("candidate-output.txt", b"first".as_slice()),
        ("second-output.txt", b"second".as_slice()),
    ] {
        let file = saved.files.iter().find(|file| file.path == name).unwrap();
        assert_eq!(
            reopened
                .read(&access, name, file.revision, 0, 16)
                .await
                .unwrap()
                .bytes(),
            expected
        );
    }
}

async fn reserve_execution(
    control: &MemoryStore,
    claim: &Claim,
    tool: &impl Tool,
    key: &str,
    input: &Value,
) -> ToolContext {
    let descriptor = tool.descriptor();
    let mut request = DispatchRequest::new(
        key,
        tool.operation_kind(),
        &descriptor.name,
        input.clone(),
        descriptor.reserve,
    );
    request.account_binding.clone_from(&descriptor.account);
    request.scope = Some(runtrell::file_tools::catalog_digest(&descriptor));
    request.version = descriptor.version;
    let now = WallClock.now();
    let deadline = now + descriptor.timeout;
    request.timeout = Some(descriptor.timeout);
    let operation = control.begin(claim, request, now).await.unwrap();
    control
        .mark_pending_send(claim, &operation.id, None, now, None)
        .await
        .unwrap();
    control
        .begin_body(claim, &operation.id, &|| Ok(WallClock.now()))
        .await
        .unwrap();
    ToolContext {
        managed_send: None,
        recovery_proof: None,
        claim: claim.clone(),
        principal: "host".into(),
        operation: operation.id,
        attempt: operation.request.attempt,
        deadline: Some(deadline),
        permission: descriptor.permission,
        additional_permissions: vec![],
        account_binding: descriptor.account,
    }
}

async fn run_to_result(tool: &impl Tool, context: &ToolContext, input: &Value) -> ExternalResult {
    let mut result = tool
        .invoke(context, input.clone())
        .await
        .expect("initial execution invocation");
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while matches!(result, ExternalResult::Accepted { .. }) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            if let Lookup::Found(found) = tool
                .lookup(context, input.clone())
                .await
                .expect("execution result lookup")
            {
                result = found;
            }
        }
    })
    .await
    .unwrap();
    result
}

async fn settle_execution(
    control: &MemoryStore,
    context: &ToolContext,
    result: ExternalResult,
) -> Value {
    control
        .record(
            &context.claim,
            &context.operation,
            result.clone(),
            WallClock.now(),
        )
        .await
        .unwrap();
    let ExternalResult::Applied { output, .. } = result else {
        panic!("execution did not return a result: {result:?}")
    };
    output
}

#[derive(Default)]
struct InterruptedNamespace(Mutex<NamespaceState>);

#[derive(Default)]
struct NamespaceState {
    committed: BTreeMap<String, (u64, Vec<u8>)>,
    interrupt_publication: bool,
    partial_upload: Option<Vec<u8>>,
}

impl InterruptedNamespace {
    fn interrupt_next_publication(&self) {
        self.0.lock().unwrap().interrupt_publication = true;
    }

    fn interrupted(&self) -> bool {
        self.0.lock().unwrap().partial_upload.is_some()
    }
}

impl NamespaceBackend for InterruptedNamespace {
    fn load(&self, key: &str) -> Result<(String, Option<Vec<u8>>)> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .committed
            .get(key)
            .map(|(version, payload)| (version.to_string(), Some(payload.clone())))
            .unwrap_or_else(|| ("0".into(), None)))
    }

    fn compare_exchange(&self, key: &str, expected: &str, payload: &[u8]) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        let version = state.committed.get(key).map_or(0, |(version, _)| *version);
        if expected != version.to_string() {
            return Err(Error::Conflict);
        }
        // The retained artifact contains raw byte arrays. The literal path
        // first appears when the workspace transaction publishes its manifest.
        let path = br#""candidate-output.txt""#;
        if state.interrupt_publication && payload.windows(path.len()).any(|bytes| bytes == path) {
            state.interrupt_publication = false;
            state.partial_upload = Some(payload[..payload.len() / 2].to_vec());
            return Err(Error::Storage);
        }
        state.partial_upload = None;
        state
            .committed
            .insert(key.into(), (version + 1, payload.to_vec()));
        Ok(())
    }
}

#[cfg(all(target_os = "linux", feature = "python"))]
pub async fn exercise_python_lookup(
    backend: impl ExecutionBackend,
    limits: ExecutionLimits,
    runtime: python::PythonRuntime,
) {
    let control = Arc::new(MemoryStore::default());
    let account = control
        .create_account("test", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let owner = control
        .start(RunSpec::new("test", "python-tool", account, "execute"))
        .await
        .unwrap();
    let claim = control
        .claim(&owner, "worker", WallClock.now(), 60_000)
        .await
        .unwrap();
    let workspace = DataStore::memory(StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner,
        agent: "main".into(),
    });
    workspace
        .write(
            &access,
            "job.py",
            None,
            b"from pathlib import Path\nPath('answer.txt').write_text('42')\n",
        )
        .await
        .unwrap();
    let tool = ExecutionTool::new(
        control.clone(),
        workspace.clone(),
        access.clone(),
        TimedBackend(backend),
        (Allow, WallClock),
        ExecutionToolConfig {
            executables: Default::default(),
            limits,
            requires_descendants: false,
            reserve: Amount::new(0, 100),
            summary_bytes: 64,
        },
    )
    .python(runtime);
    assert!(tool.diagnostics().is_empty());
    let input = json!({"program":{"Python":{"script":"job.py"}},"files":["job.py"],"outputs":["answer.txt"]});
    let context = reserve_execution(&control, &claim, &tool, "python-tool", &input).await;
    let result = run_to_result(&tool, &context, &input).await;
    let output = settle_execution(&control, &context, result).await;
    assert_eq!(output["saved"], true, "{output}");
    assert_eq!(output["exit"], 0, "{output}");
    let snapshot = workspace.snapshot(&access).await.unwrap();
    let saved = snapshot
        .files
        .iter()
        .find(|file| file.path == "answer.txt")
        .expect("Python output was published");
    let answer = workspace
        .read(&access, "answer.txt", saved.revision, 0, 16)
        .await
        .unwrap();
    assert_eq!(answer.bytes(), b"42");
    assert!(
        control
            .execution_ledger()
            .pending()
            .await
            .unwrap()
            .is_empty()
    );
}

#[cfg(all(target_os = "linux", feature = "python"))]
struct TimedBackend<B>(B);

#[cfg(all(target_os = "linux", feature = "python"))]
impl<B: ExecutionBackend> ExecutionBackend for TimedBackend<B> {
    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }
    fn supports(&self, request: &ExecutionRequest) -> Result<()> {
        self.0.supports(request)
    }
    async fn acquire(&self, c: &ToolContext, request: &ExecutionRequest) -> Result<ExecutionRef> {
        let elapsed = PhaseTime::start("acquire");
        let result = self.0.acquire(c, request).await;
        elapsed.finish();
        result
    }
    async fn start(&self, c: &ToolContext, execution: &ExecutionRef) -> Result<()> {
        let elapsed = PhaseTime::start("start");
        let result = self.0.start(c, execution).await;
        elapsed.finish();
        result
    }
    async fn lookup(&self, c: &ToolContext) -> Result<Option<Observation>> {
        let elapsed = PhaseTime::start("lookup");
        let result = self.0.lookup(c).await;
        elapsed.finish();
        result
    }
    async fn cancel(&self, c: &ToolContext) -> Result<()> {
        self.0.cancel(c).await
    }
    async fn stop(&self, c: &ToolContext) -> Result<Progress> {
        self.0.stop(c).await
    }
    async fn destroy(&self, c: &ToolContext) -> Result<Progress> {
        let elapsed = PhaseTime::start("reclaim");
        let result = self.0.destroy(c).await;
        elapsed.finish();
        result
    }
}

#[cfg(all(target_os = "linux", feature = "python"))]
struct PhaseTime {
    phase: &'static str,
    started: std::time::Instant,
    completed: bool,
}

#[cfg(all(target_os = "linux", feature = "python"))]
impl PhaseTime {
    fn start(phase: &'static str) -> Self {
        Self {
            phase,
            started: std::time::Instant::now(),
            completed: false,
        }
    }

    fn finish(mut self) {
        self.completed = true;
    }
}

#[cfg(all(target_os = "linux", feature = "python"))]
impl Drop for PhaseTime {
    fn drop(&mut self) {
        eprintln!(
            "execution {} completed={} elapsed_us={}",
            self.phase,
            self.completed,
            self.started.elapsed().as_micros()
        );
    }
}
