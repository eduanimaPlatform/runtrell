// SPDX-License-Identifier: Apache-2.0
use runtrell::{
    acp::{
        self, AcpPolicy, CLIENT_REVIEWER, SessionHost, Turn, TurnContext, schema::NewSessionRequest,
    },
    assembly::RegisteredTool,
    mcp::{ConnectError, McpClient},
    memory::MemoryStore,
    *,
};
use runtrell_testkit::{BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, TestClock};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    net::TcpListener,
    process::Command,
};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use runtrell_testkit::acceptance_boundary_unattended::{
    modern_server, status_descriptor, unattended_interaction_refusals,
};

const TIMEOUT: Duration = Duration::from_secs(60);
const WORKSPACE: &str = "/workspace";

struct ReviewPolicy {
    enabled: bool,
}

impl Policy for ReviewPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn approval_routes(&self, _: &RunRecord, op: &Operation, _: &str) -> Vec<ApprovalRoute> {
        if !self.enabled || op.request.kind != OperationKind::Tool {
            return Vec::new();
        }
        [CLIENT_REVIEWER, "second-reviewer"]
            .into_iter()
            .map(|name| ApprovalRoute {
                name: name.into(),
                timeout_ms: 1_000,
                escalate_on_timeout: false,
            })
            .collect()
    }

    async fn review(&self, request: ApprovalRequest) -> Option<ApprovalDecision> {
        assert_eq!(request.route.name, "second-reviewer");
        Some(ApprovalDecision::AllowOnce)
    }
}

type RuntimeClaim = (
    Arc<
        Runtime<
            MemoryStore,
            FakeModel,
            RegisteredTool,
            AcpPolicy<ReviewPolicy>,
            TestClock,
            DecisionValidator,
            DecisionFinalizer,
        >,
    >,
    Claim,
);

struct RuntimeTurn(RuntimeClaim, bool);

impl Turn for RuntimeTurn {
    fn run(&self) -> &RunHandle {
        self.0.run()
    }

    async fn drive(&self) -> Result<RunRecord> {
        self.drive_with_stop(&DispatchStop::default()).await
    }

    async fn drive_with_stop(&self, stop: &DispatchStop) -> Result<RunRecord> {
        let mut record = Box::pin(self.0.drive_with_stop(stop)).await?;
        if self.1 && matches!(record.state, RunState::Terminal(_)) {
            record.state = RunState::Terminal(Terminal::Failed("fixture".into()));
            record.stop = Progress::Unknown;
        }
        Ok(record)
    }

    async fn cancel(&self) -> Result<RunRecord> {
        let mut record = Box::pin(self.0.cancel()).await?;
        if self.1 && self.0.0.clock.now() == 0 {
            record.stop = Progress::Unknown;
        }
        Ok(record)
    }
    async fn snapshot(&self) -> Result<Vec<Event>> {
        self.0.snapshot().await
    }
}

enum ToolSetup {
    Local(RegisteredTool),
    Unconfirmed(RegisteredTool),
    Mcp(&'static str),
    McpCancellation(SocketAddr),
}

struct Host {
    tool: ToolSetup,
    store: Arc<MemoryStore>,
    runs: Mutex<Vec<RunHandle>>,
    reviews: bool,
    clock: TestClock,
}

impl SessionHost for Host {
    type Session = RegisteredTool;
    type Turn = RuntimeTurn;

    async fn open(&self, request: NewSessionRequest) -> Result<RegisteredTool> {
        use acp::schema::McpServer;
        if request.cwd.as_path() != std::path::Path::new(WORKSPACE) {
            return Err(Error::PermissionDenied);
        }
        match (&self.tool, request.mcp_servers.as_slice()) {
            (ToolSetup::Local(tool) | ToolSetup::Unconfirmed(tool), []) => Ok(tool.clone()),
            (setup, [McpServer::Stdio(server)])
                if server.name == "approved-status"
                    && server.command == std::path::Path::new("/approved/status")
                    && server.args.is_empty()
                    && server.env.is_empty() =>
            {
                // Resolve the approved descriptor to the fixture command
                // selected by the host. The client never supplies the launcher.
                let connection = match setup {
                    ToolSetup::Mcp(mode) => mcp_connection(mode).await,
                    ToolSetup::McpCancellation(address) => {
                        connect_mcp(modern_server("cancel", Some(*address))).await
                    }
                    ToolSetup::Local(_) | ToolSetup::Unconfirmed(_) => {
                        return Err(Error::PermissionDenied);
                    }
                };
                let tool = connection
                    .bind_tool("remote.status", status_descriptor())
                    .unwrap();
                Ok(RegisteredTool::new(tool))
            }
            _ => Err(Error::PermissionDenied),
        }
    }

    async fn prepare(
        &self,
        tool: Arc<RegisteredTool>,
        prompt: String,
        context: TurnContext,
    ) -> Result<RuntimeTurn> {
        let account = self
            .store
            .create_account("test", Amount::new(1_000, 1_000), None)
            .await?;
        let tool_name = tool.descriptor().name;
        let key = format!("test-turn-{}", self.runs.lock().unwrap().len());
        let run = self
            .store
            .start(RunSpec::new("test", &key, account, &prompt))
            .await?;
        self.runs.lock().unwrap().push(run.clone());
        let claim = self.store.claim(&run, "worker", 0, 10_000).await?;
        let runtime = Runtime {
            store: self.store.clone(),
            model: FakeModel::scripted(vec![
                FakeModel::calls(vec![ToolCall {
                    id: "model-call".into(),
                    name: tool_name,
                    arguments: json!({}),
                }]),
                FakeModel::decision(json!({"decision":"answered"})),
            ]),
            tools: vec![tool.as_ref().clone()],
            policy: context.policy(ReviewPolicy {
                enabled: self.reviews,
            }),
            clock: self.clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        Ok(RuntimeTurn(
            (Arc::new(runtime), claim),
            matches!(self.tool, ToolSetup::Unconfirmed(_)) && self.clock.now() == 0,
        ))
    }
}

struct Transcript(BufReader<DuplexStream>);

impl Transcript {
    async fn send(&mut self, message: Value) {
        self.0
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Value {
        let mut line = String::new();
        let bytes = tokio::time::timeout(TIMEOUT, self.0.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(bytes > 0, "ACP stream closed");
        serde_json::from_str(&line).unwrap()
    }

    async fn session(&mut self, id: u64) -> Value {
        self.new_session(id, json!([])).await
    }

    async fn mcp_session(&mut self, id: u64) -> Value {
        self.new_session(
            id,
            json!([{
                "name":"approved-status","command":"/approved/status","args":[],"env":[]
            }]),
        )
        .await
    }

    async fn new_session(&mut self, id: u64, servers: Value) -> Value {
        self.send(json!({
            "jsonrpc":"2.0", "id":id, "method":"session/new",
            "params":{"cwd":WORKSPACE,"mcpServers":servers}
        }))
        .await;
        let response = self.next().await;
        assert_eq!(response["id"], id);
        let session = &response["result"]["sessionId"];
        assert!(session.is_string(), "{response}");
        session.clone()
    }

    async fn prompt(&mut self, id: u64, session: &Value) {
        self.send(json!({
            "jsonrpc":"2.0", "id":id, "method":"session/prompt",
            "params":{"sessionId":session,"prompt":[{"type":"text","text":"Check status"}]}
        }))
        .await;
    }

    async fn cancel(&mut self, session: &Value) {
        self.send(json!({
            "jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":session}
        }))
        .await;
    }

    async fn permission(&mut self) -> (Value, Value) {
        let update = self.next().await;
        assert_eq!(update["method"], "session/update", "{update}");
        assert_eq!(update["params"]["update"]["sessionUpdate"], "tool_call");
        let tool = update["params"]["update"]["toolCallId"].clone();
        let request = self.next().await;
        assert_eq!(request["method"], "session/request_permission", "{request}");
        assert_eq!(request["params"]["toolCall"]["toolCallId"], tool);
        assert_eq!(
            request["params"]["options"],
            json!([
                {"optionId":"allow-once","name":"Allow once","kind":"allow_once"},
                {"optionId":"deny","name":"Deny","kind":"reject_once"},
                {"optionId":"escalate","name":"Send to next reviewer","kind":"reject_once"}
            ])
        );
        (request["id"].clone(), tool)
    }

    async fn select(&mut self, id: &Value, option: &str) {
        self.send(json!({
            "jsonrpc":"2.0", "id":id,
            "result":{"outcome":{"outcome":"selected","optionId":option}}
        }))
        .await;
    }

    async fn until_response(&mut self, id: u64) -> (Vec<Value>, Value) {
        let mut updates = Vec::new();
        loop {
            let message = self.next().await;
            if message["id"] == id {
                return (updates, message);
            }
            assert_eq!(message["method"], "session/update", "{message}");
            updates.push(message["params"]["update"].clone());
        }
    }
}

async fn start(
    tool: ToolSetup,
    reviews: bool,
) -> (
    Arc<Host>,
    Transcript,
    tokio::task::JoinHandle<agent_client_protocol::Result<()>>,
) {
    let host = Arc::new(Host {
        tool,
        store: Arc::new(MemoryStore::default()),
        runs: Mutex::default(),
        reviews,
        clock: TestClock::default(),
    });
    let (client, agent) = tokio::io::duplex(16384);
    let (input, output) = tokio::io::split(agent);
    let task = tokio::spawn(acp::serve(
        host.clone(),
        agent_client_protocol::ByteStreams::new(output.compat_write(), input.compat()),
    ));
    let mut transcript = Transcript(BufReader::new(client));
    transcript
        .send(json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}
        }))
        .await;
    let initialized = transcript.next().await;
    assert_eq!(initialized["result"]["protocolVersion"], 1, "{initialized}");
    assert_ne!(
        initialized["result"]["agentCapabilities"]["loadSession"],
        true
    );
    (host, transcript, task)
}

async fn close(
    transcript: Transcript,
    task: tokio::task::JoinHandle<agent_client_protocol::Result<()>>,
) {
    drop(transcript);
    tokio::time::timeout(TIMEOUT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn operations(host: &Host, turn: usize) -> Vec<Operation> {
    let run = host.runs.lock().unwrap()[turn].clone();
    host.store.list_operations(&run).await.unwrap()
}

#[tokio::test]
async fn acp_v1_official_sdk_completes_approved_prompt() {
    use agent_client_protocol::{
        ByteStreams, Client,
        schema::ProtocolVersion,
        v1::schema::{
            ContentBlock, InitializeRequest, PermissionOptionKind, PromptRequest,
            RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
            SelectedPermissionOutcome, SessionNotification, SessionUpdate, StopReason, TextContent,
        },
    };

    let tool = BusinessTool::new("status");
    let calls = tool.calls.clone();
    let host = Arc::new(Host {
        tool: ToolSetup::Local(RegisteredTool::new(tool)),
        store: Arc::new(MemoryStore::default()),
        runs: Mutex::default(),
        reviews: true,
        clock: TestClock::default(),
    });
    let (client, agent) = tokio::io::duplex(16384);
    let (input, output) = tokio::io::split(agent);
    let agent = tokio::spawn(acp::serve(
        host.clone(),
        ByteStreams::new(output.compat_write(), input.compat()),
    ));

    let messages = Arc::new(Mutex::new(Vec::new()));
    let updates = messages.clone();
    let permissions = Arc::new(Mutex::new(Vec::new()));
    let received_permissions = permissions.clone();
    let (input, output) = tokio::io::split(client);
    let prompted_session = tokio::time::timeout(
        TIMEOUT,
        Client
            .v1()
            .on_receive_notification(
                async move |notification: SessionNotification, _| {
                    if let SessionUpdate::AgentMessageChunk(chunk) = notification.update {
                        updates.lock().unwrap().push(chunk.content);
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, _| {
                    let allowed = request
                        .options
                        .iter()
                        .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                        .expect("the agent must offer one-time approval");
                    received_permissions
                        .lock()
                        .unwrap()
                        .push((request.session_id, request.tool_call.tool_call_id));
                    responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                            allowed.option_id.clone(),
                        )),
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(
                ByteStreams::new(output.compat_write(), input.compat()),
                async |connection| {
                    let initialized = connection
                        .send_request(InitializeRequest::new(ProtocolVersion::V1))
                        .block_task()
                        .await?;
                    assert_eq!(initialized.protocol_version, ProtocolVersion::V1);
                    let session = connection
                        .send_request(NewSessionRequest::new(WORKSPACE))
                        .block_task()
                        .await?;
                    let response = connection
                        .send_request(PromptRequest::new(
                            session.session_id.clone(),
                            vec![ContentBlock::Text(TextContent::new("Check status"))],
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(response.stop_reason, StopReason::EndTurn);
                    Ok(session.session_id)
                },
            ),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(TIMEOUT, agent)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let operations = operations(&host, 0).await;
    let permissions = permissions.lock().unwrap();
    let [(requested_session, tool_call)] = permissions.as_slice() else {
        panic!("expected exactly one permission request, got {permissions:?}");
    };
    assert_eq!(requested_session, &prompted_session);
    let operation = operations
        .iter()
        .find(|operation| operation.id == tool_call.0.as_ref())
        .expect("the permission request must identify a stored operation");
    let [approval] = operation.approvals.as_slice() else {
        panic!("expected exactly one approval for the tool call");
    };
    assert_eq!(approval.decision, Some(ApprovalDecision::AllowOnce));
    assert_eq!(operation.send_count, 1);
    let messages = messages.lock().unwrap();
    assert!(matches!(
        messages.as_slice(),
        [ContentBlock::Text(text)] if text.text.contains("answered")
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn acp_escalation_and_deny_are_bound_to_the_active_tool_call() {
    let tool = BusinessTool::new("status");
    let calls = tool.calls.clone();
    let (host, mut client, agent) = start(ToolSetup::Local(RegisteredTool::new(tool)), true).await;
    let session = client.session(2).await;
    let other = client.session(3).await;
    assert_ne!(session, other);

    client.prompt(4, &session).await;
    let (permission, id) = client.permission().await;
    client.cancel(&other).await;
    client.prompt(5, &other).await;
    assert_eq!(client.next().await["error"]["data"]["reason"], "agent_busy");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    client.select(&permission, "escalate").await;
    let (updates, done) = client.until_response(4).await;
    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    assert_eq!(updates.len(), 3, "{updates:?}");
    assert_eq!(updates[0]["toolCallId"], id);
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["toolCallId"], id);
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(updates[2]["sessionUpdate"], "agent_message_chunk");
    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert!(matches!(
        op.approvals[0].decision,
        Some(ApprovalDecision::Escalate { .. })
    ));
    assert_eq!(op.approvals[1].decision, Some(ApprovalDecision::AllowOnce));
    assert_eq!(op.send_count, 1);

    client.prompt(6, &session).await;
    let (permission, id) = client.permission().await;
    client.select(&permission, "deny").await;
    let (updates, done) = client.until_response(6).await;
    assert_eq!(done["error"]["data"]["reason"], "run_did_not_complete");
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["status"], "failed");
    let op = operations(&host, 1)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Deny));
    assert_eq!(op.send_count, 0);

    close(client, agent).await;
}

#[tokio::test]
async fn acp_cancel_during_permission_confirms_stop_without_sending() {
    let (host, mut client, agent) = start(
        ToolSetup::Local(RegisteredTool::new(BusinessTool::new("status"))),
        true,
    )
    .await;
    let session = client.session(2).await;
    client.prompt(3, &session).await;
    let (permission, id) = client.permission().await;
    client.cancel(&session).await;
    client
        .send(json!({
            "jsonrpc":"2.0","id":permission,"result":{"outcome":{"outcome":"cancelled"}}
        }))
        .await;
    let (_, done) = client.until_response(3).await;
    assert_eq!(done["result"]["stopReason"], "cancelled", "{done}");
    assert_eq!(
        done["result"]["_meta"]["runtrell/cancellationAccepted"],
        true
    );
    assert_eq!(done["result"]["_meta"]["runtrell/stopConfirmed"], true);
    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Cancelled));
    assert_eq!(op.send_count, 0);
    close(client, agent).await;
}

#[tokio::test]
async fn acp_disconnect_closes_the_pending_review() {
    let (host, mut client, agent) = start(
        ToolSetup::Local(RegisteredTool::new(BusinessTool::new("status"))),
        true,
    )
    .await;
    let session = client.session(2).await;
    client.prompt(3, &session).await;
    let (_, id) = client.permission().await;
    close(client, agent).await;
    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Cancelled));
    assert_eq!(op.send_count, 0);
}

fn stdio_server(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-ec", script])
        .env_clear()
        .env("PATH", "/usr/bin:/bin");
    command
}

#[tokio::test]
async fn stdio_rejects_legacy_only_server_without_fallback() {
    let command = stdio_server(
        r#"
        read -r line
        case "$line" in *'"server/discover"'*'2026-07-28'*) ;; *) exit 2;; esac
        id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"Method not found"}}\n' "$id"
        while read -r line; do :; done
    "#,
    );
    assert!(matches!(
        McpClient::connect_stdio(command, TIMEOUT).await,
        Err(ConnectError::Discovery)
    ));
}

async fn mcp_connection(mode: &str) -> Arc<McpClient> {
    let command = if mode == "official" {
        let path = std::env::var_os("RUNTRELL_MCP_PEER")
            .expect("build the mcp_stdio_peer example and set RUNTRELL_MCP_PEER");
        let mut command = Command::new(path);
        command.env_clear();
        command
    } else {
        modern_server(mode, None)
    };
    connect_mcp(command).await
}

async fn connect_mcp(command: Command) -> Arc<McpClient> {
    let connection = Arc::new(McpClient::connect_stdio(command, TIMEOUT).await.unwrap());
    assert_eq!(
        connection.tools().keys().collect::<Vec<_>>(),
        ["remote.status"]
    );
    connection
}

#[tokio::test]
async fn mcp_tool_dispatch_through_acp_uses_a_single_approved_send() {
    assert_mcp_dispatch("fast").await;
}

#[tokio::test]
#[ignore = "requires the mcp_stdio_peer example executable"]
async fn official_mcp_peer_dispatches_one_approved_stdio_call() {
    assert_mcp_dispatch("official").await;
}

async fn assert_mcp_dispatch(mode: &'static str) {
    let (host, mut client, agent) = start(ToolSetup::Mcp(mode), true).await;
    let session = client.mcp_session(2).await;
    client.prompt(3, &session).await;
    let (permission, id) = client.permission().await;

    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert_eq!(op.send_count, 0);
    client.select(&permission, "allow-once").await;
    let (_, done) = client.until_response(3).await;
    assert_eq!(done["result"]["stopReason"], "end_turn", "{done}");
    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.id == id)
        .unwrap();
    assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::AllowOnce));
    assert_eq!(op.send_count, 1);
    let Some(ExternalResult::Applied { output, .. }) = op.result else {
        panic!("expected the MCP result, got {:?}", op.result);
    };
    assert_eq!(output["content"][0]["text"], "available");
    close(client, agent).await;
}

#[tokio::test]
async fn mcp_tool_is_never_sent_without_an_approval_route() {
    let (host, mut client, agent) = start(ToolSetup::Mcp("fast"), false).await;
    let session = client.mcp_session(2).await;
    client.prompt(3, &session).await;
    client.until_response(3).await;
    let op = operations(&host, 0)
        .await
        .into_iter()
        .find(|op| op.request.kind == OperationKind::Tool)
        .unwrap();
    assert_eq!(
        op.approvals[0].request.route.name,
        "runtime:missing-reviewer"
    );
    assert_eq!(op.approvals[0].decision, Some(ApprovalDecision::Deny));
    assert!(op.settled);
    assert_eq!(op.send_count, 0);
    close(client, agent).await;
}

#[tokio::test]
async fn unattended_mcp_input_request_and_interactive_setup_do_not_wait_for_input() {
    let _outcomes = runtrell::test_outcomes::guard();
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("test", Amount::new(100, 100), None)
        .await
        .unwrap();
    unattended_interaction_refusals(store, "test", account, TestClock::default()).await;
}

#[tokio::test]
async fn acp_cancellation_of_mcp_send_does_not_claim_physical_stop() {
    let control = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (host, mut client, agent) = start(
        ToolSetup::McpCancellation(control.local_addr().unwrap()),
        true,
    )
    .await;
    let session = client.mcp_session(2).await;
    client.prompt(3, &session).await;
    let (permission, _) = client.permission().await;
    client.select(&permission, "allow-once").await;
    let dispatch = client.next().await;
    assert_eq!(dispatch["params"]["update"]["status"], "in_progress");
    let (mut peer, _) = tokio::time::timeout(TIMEOUT, control.accept())
        .await
        .expect("the MCP peer must receive tools/call")
        .unwrap();
    client.cancel(&session).await;
    let run = host.runs.lock().unwrap()[0].clone();
    tokio::time::timeout(TIMEOUT, async {
        while host.store.get(&run).await.unwrap().cancel.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the runtime must persist cancellation while the MCP call is outstanding");
    peer.write_all(b"release\n").await.unwrap();
    let (_, done) = client.until_response(3).await;
    assert_eq!(done["result"]["stopReason"], "cancelled", "{done}");
    assert_eq!(
        done["result"]["_meta"]["runtrell/cancellationAccepted"],
        true
    );
    assert_eq!(done["result"]["_meta"]["runtrell/stopConfirmed"], false);
    client.prompt(4, &session).await;
    let (_, blocked) = client.until_response(4).await;
    assert_eq!(blocked["error"]["data"]["reason"], "agent_busy");
    assert_eq!(host.runs.lock().unwrap().len(), 1);
    let ops = operations(&host, 0).await;
    assert_eq!(
        ops.iter()
            .find(|op| op.request.kind == OperationKind::Tool)
            .unwrap()
            .send_count,
        1
    );
    close(client, agent).await;
}

#[tokio::test]
async fn mcp_list_change_invalidates_existing_catalog_binding() {
    let connection = mcp_connection("dynamic").await;
    let tool = connection
        .bind_tool("remote.status", status_descriptor())
        .unwrap();
    let (_, mut client, agent) = start(ToolSetup::Local(RegisteredTool::new(tool)), true).await;
    let session = client.session(2).await;
    client.prompt(3, &session).await;
    let (permission, _) = client.permission().await;
    client.select(&permission, "allow-once").await;
    let (_, response) = client.until_response(3).await;
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");

    tokio::time::timeout(TIMEOUT, async {
        loop {
            match connection.bind_tool("remote.status", status_descriptor()) {
                Err(Error::Closed) => break,
                Ok(_) => tokio::task::yield_now().await,
                Err(error) => panic!("unexpected binding error: {error}"),
            }
        }
    })
    .await
    .expect("tool list change must invalidate the catalog");
    close(client, agent).await;
}

struct DispatchFixture {
    rejection: Option<Error>,
}

impl Tool for DispatchFixture {
    fn descriptor(&self) -> ToolDescriptor {
        BusinessTool::new("fixture").descriptor()
    }

    fn requires_dispatch_preparation(&self) -> bool {
        self.rejection.is_some()
    }

    async fn prepare_dispatch(&self, _: &ToolContext, _: &Value) -> Result<()> {
        Err(self
            .rejection
            .clone()
            .expect("fixture preparation rejection"))
    }

    async fn invoke(&self, context: &ToolContext, _: Value) -> Result<ExternalResult> {
        assert!(self.rejection.is_none());
        if context.attempt == 1 {
            Ok(ExternalResult::Failed {
                code: "TRANSIENT".into(),
                usage: Usage::measured(0, 0, 0),
                retry_after: Some(2),
                repair_hint: None,
                physical_evidence: None,
                provider_diagnostic: None,
            })
        } else {
            Ok(ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage: Usage::measured(0, 0, 0),
                external_id: None,
            })
        }
    }

    async fn lookup(&self, _: &ToolContext, _: Value) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
}

#[tokio::test]
async fn regression_acp_keeps_prompt_during_retry_backoff() {
    verify_acp_retry(false).await;
}

#[tokio::test]
async fn acp_can_cancel_during_retry_backoff() {
    verify_acp_retry(true).await;
}

async fn verify_acp_retry(cancel: bool) {
    let tool = RegisteredTool::new(DispatchFixture { rejection: None });
    let (host, mut client, agent) = start(ToolSetup::Local(tool), false).await;
    let session = client.session(2).await;
    client.prompt(3, &session).await;
    let run = tokio::time::timeout(TIMEOUT, async {
        loop {
            let run = host.runs.lock().unwrap().first().cloned();
            if let Some(run) = run {
                let record = host.store.get(&run).await.unwrap();
                if matches!(record.state, RunState::Waiting(_) | RunState::Terminal(_)) {
                    break run;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let stop_reason = if cancel {
        client.cancel(&session).await;
        "cancelled"
    } else {
        host.clock.set(2);
        "end_turn"
    };
    let (_, response) = client.until_response(3).await;
    assert_eq!(response["result"]["stopReason"], stop_reason, "{response}");
    assert_eq!(host.store.get(&run).await.unwrap().cancel.is_some(), cancel);
    close(client, agent).await;
}

#[tokio::test]
async fn acp_blocks_prompts_until_the_previous_stop_is_confirmed() {
    let tool = RegisteredTool::new(BusinessTool::new("fixture"));
    let (host, mut client, agent) = start(ToolSetup::Unconfirmed(tool), false).await;
    let session = client.session(2).await;
    client.prompt(3, &session).await;
    let (_, response) = client.until_response(3).await;
    assert_eq!(response["error"]["data"]["reason"], "run_did_not_complete");
    let next_session = client.session(4).await;
    client.prompt(5, &next_session).await;
    let (_, blocked) = client.until_response(5).await;
    assert_eq!(blocked["error"]["data"]["reason"], "agent_busy");
    assert_eq!(host.runs.lock().unwrap().len(), 1);

    host.clock.set(1);
    client.prompt(6, &next_session).await;
    let (_, resumed) = client.until_response(6).await;
    assert_eq!(resumed["result"]["stopReason"], "end_turn");
    assert_eq!(host.runs.lock().unwrap().len(), 2);
    close(client, agent).await;
}

#[tokio::test]
async fn regression_tool_preparation_rejections_reach_the_model_without_sending() {
    for (error, code) in [
        (
            Error::Unsupported("document format".into()),
            "UNSUPPORTED_OPERATION",
        ),
        (Error::RequestByteLimit, "REQUEST_BYTE_LIMIT"),
    ] {
        let tool = RegisteredTool::new(DispatchFixture {
            rejection: Some(error),
        });
        let (host, mut client, agent) = start(ToolSetup::Local(tool), false).await;
        let session = client.session(2).await;
        client.prompt(3, &session).await;
        let (_, response) = client.until_response(3).await;
        assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
        let tool = operations(&host, 0)
            .await
            .into_iter()
            .find(|op| op.request.kind == OperationKind::Tool)
            .unwrap();
        assert_eq!(tool.send_count, 0);
        assert!(tool.settled);
        assert!(
            matches!(tool.result, Some(ExternalResult::Failed { code: actual, usage, .. })
            if actual == code && usage.non_billable == Some(NonBillableReason::RejectedBeforeExecution))
        );
        close(client, agent).await;
    }
}
