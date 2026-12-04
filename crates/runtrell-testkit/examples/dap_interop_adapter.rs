// SPDX-License-Identifier: Apache-2.0
//! Credential-free stdio adapter for the external DAP client test.
use runtrell::{
    Amount, BudgetAuthority, OperationKind, OperationStore, Policy, Result, RunHandle, RunRecord,
    RunSpec, RunState, RunStore, Runtime, Scheduler, Terminal, ToolCall, dap, memory::MemoryStore,
};
use runtrell_testkit::{BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, TestClock};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::io::BufReader;

struct DebugPolicy(Arc<dap::Control>);

impl Policy for DebugPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn debugger(&self) -> Option<&dap::Control> {
        Some(&self.0)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("test", Amount::new(1_000, 1_000), None)
        .await
        .unwrap();
    let control = dap::Control::new(Duration::from_secs(5));
    let spec = RunSpec::new("test", "dap", account, "Debugger fixture");
    let worker = drive(store.clone(), control.clone());
    let server = dap::serve(
        BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
        store,
        control,
        spec,
    );
    tokio::time::timeout(Duration::from_secs(12), async {
        let ((), result) = tokio::join!(worker, server);
        result.unwrap();
    })
    .await
    .expect("DAP test session did not finish");
}

async fn drive(store: Arc<MemoryStore>, control: Arc<dap::Control>) {
    let entry = loop {
        if let Some(entry) = store.dequeue(0).await.unwrap() {
            break entry;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let run = RunHandle {
        tenant: entry.tenant,
        id: entry.key.split_once(':').unwrap().1.into(),
    };
    let claim = store.claim(&run, "debug", 0, 10_000).await.unwrap();
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::scripted(vec![
            FakeModel::calls(vec![ToolCall {
                id: "test-call".into(),
                name: "test-tool".into(),
                arguments: json!({}),
            }]),
            FakeModel::decision(json!({ "decision": "answered" })),
        ]),
        tools: vec![BusinessTool::new("test-tool")],
        policy: DebugPolicy(control),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let record = Box::pin(runtime.drive(&claim)).await.unwrap();
    assert_eq!(record.state, RunState::Terminal(Terminal::Succeeded));
    assert!(
        store
            .list_operations(&run)
            .await
            .unwrap()
            .iter()
            .any(|op| op.request.kind == OperationKind::Tool)
    );
}
