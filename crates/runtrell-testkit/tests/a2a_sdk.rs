// SPDX-License-Identifier: Apache-2.0
use runtrell::{
    Amount, BudgetAuthority, ObservationStream, Result, RunHandle, RunSpec, RunState, RunStore,
    Runtime, Terminal, a2a, memory::MemoryStore,
};
use runtrell_testkit::{
    BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
};
use serde_json::json;
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{io::AsyncBufReadExt, net::TcpListener, process::Command};

struct Host(String);

impl a2a::Host for Host {
    async fn authenticate(&self, bearer: &str) -> Option<a2a::Identity> {
        (bearer == "interop-caller").then(|| a2a::Identity {
            tenant: "test".into(),
            principal: bearer.into(),
        })
    }

    fn configure(&self, identity: &a2a::Identity, _: &str, text: &str) -> Result<RunSpec> {
        assert_eq!(text, "Summarize this note.");
        let mut spec = RunSpec::new(&identity.tenant, "configured", self.0.clone(), text);
        spec.deadline = Some(4_000_000_000_000);
        Ok(spec)
    }
}

#[tokio::test]
#[ignore = "requires the pinned A2A SDK in RUNTRELL_A2A_PYTHON"]
async fn a2a_v1_python_sdk_reads_text_results_over_jsonrpc_and_sse() {
    let python = std::env::var_os("RUNTRELL_A2A_PYTHON").expect("path to pinned SDK interpreter");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/protocol-interop/a2a/client.py");
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("test", Amount::new(1_000, 1_000), None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let router = a2a::router(
        store.clone(),
        Host(account),
        Arc::new(ObservationStream::new(8)),
        &format!("{base_url}/a2a"),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut peer = Command::new(python)
        .arg("-I")
        .arg(script)
        .arg(base_url)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut lines = tokio::io::BufReader::new(peer.stdout.take().unwrap()).lines();
        let run = RunHandle {
            tenant: "test".into(),
            id: lines.next_line().await.unwrap().expect("SDK task snapshot"),
        };
        let claim = store.claim(&run, "interop", 0, 10_000).await.unwrap();
        let runtime = Runtime {
            store,
            model: FakeModel::scripted(vec![FakeModel::decision(json!({"decision":"answered"}))]),
            tools: Vec::<BusinessTool>::new(),
            policy: FakePolicy::default(),
            clock: TestClock::default(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        assert_eq!(
            Box::pin(runtime.drive(&claim)).await.unwrap().state,
            RunState::Terminal(Terminal::Succeeded)
        );
        assert!(peer.wait().await.unwrap().success());
    })
    .await
    .expect("A2A SDK timed out");
    server.abort();
}
