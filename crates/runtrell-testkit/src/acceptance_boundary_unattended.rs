// SPDX-License-Identifier: Apache-2.0
use crate::{
    BusinessTool, DecisionFinalizer, DecisionValidator, FakeExecutionBackend, FakeModel, TestClock,
};
use runtrell::{
    assembly::RegisteredTool,
    execution::{ExecutionLedger, ExecutionRequest, MemoryExecutionLedger},
    mcp::McpClient,
    memory::MemoryStore,
    *,
};
use serde_json::json;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(5);

pub fn modern_server(mode: &str, control: Option<SocketAddr>) -> Command {
    let mut command = Command::new(if control.is_some() {
        "/bin/bash"
    } else {
        "/bin/sh"
    });
    command.env_clear().env("PATH", "/usr/bin:/bin").args(["-ec",
        r#"
        request() {
            read -r line
            case "$line" in *'2026-07-28'*) ;; *) exit 2;; esac
            case "$line" in *"\"$1\""*) ;; *) exit 3;; esac
            id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
            test -n "$id"
        }
        respond() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
        request server/discover
        if [ "$MODE" = dynamic ]; then
            respond '{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":true}},"ttlMs":0,"cacheScope":"private"}'
            request subscriptions/listen
            subscription=$id
            printf '{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"toolsListChanged":true},"_meta":{"io.modelcontextprotocol/subscriptionId":%s}}}\n' "$subscription"
        else
            respond '{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private"}'
        fi
        request tools/list
        respond '{"resultType":"complete","tools":[],"nextCursor":"page-2"}'
        request tools/list
        case "$line" in *'"cursor":"page-2"'*) ;; *) exit 4;; esac
        respond '{"resultType":"complete","tools":[{"name":"remote.status","description":"Status","inputSchema":{"type":"object"}}]}'
        request tools/call
        case "$line" in *'"name":"remote.status"'*'"arguments":{}'*) ;; *) exit 5;; esac
        if [ "$MODE" = cancel ]; then
            # Opening the control stream acknowledges receipt of tools/call.
            exec 3<>"/dev/tcp/127.0.0.1/$CONTROL_PORT"
            read -r release <&3
            test "$release" = release
            printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"No tool result available"}}\n' "$id"
        elif [ "$MODE" = input-required ]; then
            respond '{"resultType":"input_required","inputRequests":{"details":{"method":"elicitation/create","params":{"message":"Enter a label","requestedSchema":{"type":"object","properties":{"label":{"type":"string"}},"required":["label"]}}}}}'
        else
            respond '{"resultType":"complete","content":[{"type":"text","text":"available"}]}'
            if [ "$MODE" = dynamic ]; then
                printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{"_meta":{"io.modelcontextprotocol/subscriptionId":%s}}}\n' "$subscription"
            fi
        fi
        while read -r line; do :; done
    "#,
    ]);
    if let Some(address) = control {
        command.env("CONTROL_PORT", address.port().to_string());
    }
    command.env("MODE", mode);
    command
}

pub fn status_descriptor() -> ToolDescriptor {
    let mut descriptor = BusinessTool::new("status").descriptor();
    descriptor.timeout = 3_000;
    descriptor
}

/// Exercise unattended refusal after a host has admitted the test account.
/// The caller supplies the outcome guard so the MCP ambiguity is accounted for.
pub async fn unattended_interaction_refusals(
    store: Arc<MemoryStore>,
    tenant: &str,
    account: String,
    clock: TestClock,
) {
    struct UnattendedPolicy;
    impl Policy for UnattendedPolicy {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }

        fn approval_routes(&self, _: &RunRecord, op: &Operation, _: &str) -> Vec<ApprovalRoute> {
            if op.request.kind == OperationKind::Tool {
                vec![ApprovalRoute {
                    name: "host-allowlisted-status".into(),
                    timeout_ms: 100,
                    escalate_on_timeout: false,
                }]
            } else {
                Vec::new()
            }
        }

        async fn review(&self, _: ApprovalRequest) -> Option<ApprovalDecision> {
            Some(ApprovalDecision::AllowOnce)
        }
    }

    let run = store
        .start(RunSpec::new(
            tenant,
            "unattended-interaction",
            account,
            "inspect",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", clock.now(), 100).await.unwrap();
    let peer = Arc::new(
        McpClient::connect_stdio(modern_server("input-required", None), TIMEOUT)
            .await
            .unwrap(),
    );
    let tool = peer
        .bind_tool("remote.status", status_descriptor())
        .unwrap();
    let rt = Runtime {
        store: store.clone(),
        model: FakeModel::scripted(vec![FakeModel::calls(vec![ToolCall {
            id: "unattended-status".into(),
            name: tool.descriptor().name,
            arguments: json!({}),
        }])]),
        policy: UnattendedPolicy,
        clock,
        tools: vec![RegisteredTool::new(tool)],
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let mut setup = ExecutionRequest::process("fixture-setup", vec![]);
    setup.setup = true;
    setup.interactive = true;
    let ledger = MemoryExecutionLedger::default();
    let backend = FakeExecutionBackend::default();
    assert!(matches!(
        rt.execute_backend(&claim, "setup", setup, Amount::default(), &ledger, &backend)
            .await,
        Err(Error::Unsupported(_))
    ));
    assert!(store.operation(&run, "setup").await.unwrap().is_none());
    assert!(ledger.pending().await.unwrap().is_empty());
    let result = tokio::time::timeout(TIMEOUT, rt.drive(&claim))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result.state,
        RunState::Terminal(Terminal::OutcomeUnknown(_))
    ));
    let operations = store.list_operations(&run).await.unwrap();
    let operation = operations
        .iter()
        .find(|op| op.request.kind == OperationKind::Tool)
        .unwrap();
    assert_eq!(operation.send_count, 1);
    assert_eq!(
        operation.approvals[0].decision,
        Some(ApprovalDecision::AllowOnce)
    );
    let outcome = operation
        .result
        .as_ref()
        .or(operation.unsettled_result.as_ref())
        .and_then(ExternalResult::ambiguity)
        .unwrap();
    assert_eq!(outcome.reason(), AmbiguityReason::InteractiveInputRequired);
    assert_eq!(outcome.evidence(), &AmbiguityEvidence::ReceiptObserved);
    runtrell::test_outcomes::expect(
        &run,
        runtrell::test_outcomes::ExpectedOutcome {
            terminal_unknown: true,
            exceptions: vec![runtrell::test_outcomes::OutcomeException::unresolved(
                &operation.request.key,
                OperationKind::Tool,
                AmbiguityReason::InteractiveInputRequired,
            )],
            ..runtrell::test_outcomes::ExpectedOutcome::default()
        },
    );
}
