// SPDX-License-Identifier: Apache-2.0
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use http_body_util::BodyExt;
use runtrell::{a2a, dap, memory::MemoryStore, *};
use runtrell_testkit::{BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, TestClock};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tower::ServiceExt;

struct Host(String, TranscriptPolicy);

impl a2a::Host for Host {
    async fn authenticate(&self, bearer: &str) -> Option<a2a::Identity> {
        let (tenant, principal) = match bearer {
            "alice" | "bob" => ("test", bearer),
            "other-tenant" => ("other", "alice"),
            _ => return None,
        };
        Some(a2a::Identity {
            tenant: tenant.into(),
            principal: principal.into(),
        })
    }

    fn configure(&self, identity: &a2a::Identity, _: &str, text: &str) -> Result<RunSpec> {
        let mut spec = RunSpec::new(&identity.tenant, "configured", self.0.clone(), text);
        spec.deadline = Some(4_000_000_000_000);
        spec.transcript = self.1;
        Ok(spec)
    }
}

async fn account() -> (Arc<MemoryStore>, String) {
    let store = Arc::new(MemoryStore::default());
    let account = store
        .create_account("test", Amount::new(1_000, 1_000), None)
        .await
        .unwrap();
    (store, account)
}

async fn rpc(router: &Router, token: &str, method: &str, params: Value) -> Response {
    router
        .clone()
        .oneshot(
            Request::post("/a2a")
                .header("authorization", format!("Bearer {token}"))
                .header("a2a-version", "1.0")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn payload(response: Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

async fn sse(body: &mut Body) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let text = std::str::from_utf8(&frame).unwrap();
    serde_json::from_str(text.strip_prefix("data: ").unwrap().trim_end()).unwrap()
}

#[tokio::test]
async fn regression_a2a_rejects_purging_successful_output() {
    let (store, account) = account().await;
    for policy in [
        TranscriptPolicy::PurgeOnSuccess,
        TranscriptPolicy::PurgeOnTerminal,
    ] {
        let router = a2a::router(
            store.clone(),
            Host(account.clone(), policy),
            Arc::new(ObservationStream::new(8)),
            "https://agent.example/a2a",
        );
        let response = payload(
            rpc(
                &router,
                "alice",
                "SendMessage",
                json!({
                    "message":{"messageId":"purge","role":"ROLE_USER","parts":[{"text":"hello"}]},
                    "configuration":{"returnImmediately":true}
                }),
            )
            .await,
        )
        .await;
        assert!(response["error"].is_object(), "{response}");
    }
}

#[tokio::test]
async fn a2a_authenticated_duplicate_reconnect_and_cancel_transcript() {
    let (store, account) = account().await;
    let new_router = || {
        a2a::router(
            store.clone(),
            Host(account.clone(), TranscriptPolicy::default()),
            Arc::new(ObservationStream::new(8)),
            "https://agent.example/a2a",
        )
    };
    let router = new_router();
    let discovery = router
        .clone()
        .oneshot(
            Request::get("/.well-known/agent-card.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        payload(discovery).await["supportedInterfaces"][0]["protocolVersion"],
        "1.0"
    );
    let mut send = json!({"message":{"messageId":"same","role":"ROLE_USER","parts":[{"text":"hello"}]},
        "configuration":{"returnImmediately":true}});
    assert_eq!(
        rpc(&router, "invalid", "SendMessage", send.clone())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (first, second) = tokio::join!(
        rpc(&router, "alice", "SendStreamingMessage", send.clone()),
        rpc(&router, "alice", "SendMessage", send.clone())
    );
    assert_eq!(first.headers()["content-type"], "text/event-stream");
    let mut body = first.into_body();
    let first = sse(&mut body).await;
    let task = &first["result"]["task"];
    assert_eq!(task, &payload(second).await["result"]["task"]);
    let id = task["id"].as_str().unwrap().to_owned();
    drop(body);
    drop(router);

    // Recreate the router and observation stream to model a restarted HTTP worker.
    let router = new_router();
    let query = json!({"id":id});
    for token in ["bob", "other-tenant"] {
        for method in ["GetTask", "SubscribeToTask", "CancelTask"] {
            assert_eq!(
                payload(rpc(&router, token, method, query.clone()).await).await["error"]["code"],
                -32001
            );
        }
    }
    send["message"]["parts"][0]["text"] = json!("changed");
    assert_eq!(
        payload(rpc(&router, "alice", "SendMessage", send).await).await["error"]["code"],
        -32602
    );
    assert_eq!(
        payload(rpc(&router, "alice", "GetTask", query.clone()).await).await["result"],
        *task
    );
    let mut stream = rpc(&router, "alice", "SubscribeToTask", query.clone())
        .await
        .into_body();
    assert_eq!(sse(&mut stream).await["result"]["task"], *task);

    let (cancel, duplicate) = tokio::join!(
        rpc(&router, "alice", "CancelTask", query.clone()),
        rpc(&router, "alice", "CancelTask", query.clone())
    );
    for response in [cancel, duplicate] {
        assert_eq!(
            payload(response).await["result"]["status"]["state"],
            "TASK_STATE_CANCELED"
        );
    }
    assert_eq!(
        sse(&mut stream).await["result"]["statusUpdate"]["status"]["state"],
        "TASK_STATE_CANCELED"
    );
    assert!(stream.frame().await.is_none());
    assert_eq!(
        payload(rpc(&router, "alice", "SubscribeToTask", query.clone()).await).await["error"]["code"],
        -32004
    );
    assert_eq!(
        payload(rpc(&router, "alice", "GetTask", query).await).await["result"]["status"]["state"],
        "TASK_STATE_CANCELED"
    );
}

struct DebugPolicy(Arc<dap::Control>);

impl Policy for DebugPolicy {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn debugger(&self) -> Option<&dap::Control> {
        Some(&self.0)
    }
}

struct DapClient(BufReader<DuplexStream>, u64);

impl DapClient {
    async fn message(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut line = String::new();
            self.0.read_line(&mut line).await.unwrap();
            let size = line
                .trim()
                .strip_prefix("Content-Length: ")
                .unwrap()
                .parse()
                .unwrap();
            line.clear();
            self.0.read_line(&mut line).await.unwrap();
            assert_eq!(line, "\r\n");
            let mut bytes = vec![0; size];
            self.0.read_exact(&mut bytes).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        })
        .await
        .unwrap()
    }

    async fn send_request(&mut self, command: &str, arguments: Value) -> u64 {
        self.1 += 1;
        let msg = json!({"seq":self.1,"type":"request","command":command,"arguments":arguments})
            .to_string();
        self.0
            .write_all(format!("Content-Length: {}\r\n\r\n", msg.len()).as_bytes())
            .await
            .unwrap();
        self.0.write_all(msg.as_bytes()).await.unwrap();
        self.1
    }

    async fn request(&mut self, command: &str, arguments: Value) -> Value {
        let seq = self.send_request(command, arguments).await;
        let reply = self.message().await;
        assert_eq!(reply["request_seq"], seq);
        reply
    }
}

async fn step_session(
    stop_timeout: Duration,
) -> (
    DapClient,
    Arc<MemoryStore>,
    RunHandle,
    tokio::task::JoinHandle<std::io::Result<()>>,
    tokio::task::JoinHandle<Result<RunRecord>>,
) {
    let (store, account) = account().await;
    let control = dap::Control::new(stop_timeout);
    let (server, client) = tokio::io::duplex(32_768);
    let (reader, writer) = tokio::io::split(server);
    let spec = RunSpec::new("test", "ignored", account, "private prompt");
    let session = tokio::spawn(dap::serve(
        BufReader::new(reader),
        writer,
        store.clone(),
        control.clone(),
        spec,
    ));
    let mut client = DapClient(BufReader::new(client), 0);
    assert_eq!(
        client
            .request("initialize", json!({"adapterID":"runtrell"}))
            .await["success"],
        true
    );
    let launch = client.send_request("launch", json!({})).await;
    assert_eq!(client.message().await["event"], "initialized");
    assert_eq!(
        client.request("configurationDone", json!({})).await["success"],
        true
    );
    let response = client.message().await;
    assert_eq!(response["request_seq"], launch);
    assert_eq!(response["success"], true);
    let entry = store.dequeue(0).await.unwrap().unwrap();
    let run = RunHandle {
        tenant: entry.tenant,
        id: entry.key.split_once(':').unwrap().1.into(),
    };
    let claim = store.claim(&run, "debug", 0, 10_000).await.unwrap();
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::scripted(vec![
            FakeModel::calls(vec![ToolCall {
                id: "private call".into(),
                name: "private-tool".into(),
                arguments: json!({}),
            }]),
            FakeModel::decision(json!({"decision":"answered"})),
        ]),
        tools: vec![BusinessTool::new("private-tool")],
        policy: DebugPolicy(control),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let worker = tokio::spawn(async move { Box::pin(runtime.drive(&claim)).await });
    assert_eq!(client.message().await["body"]["reason"], "entry");
    (client, store, run, session, worker)
}

#[tokio::test]
async fn dap_framed_step_and_read_only_variables_are_stop_scoped() {
    let (mut client, store, run, session, worker) = step_session(Duration::from_secs(5)).await;
    assert!(store.list_operations(&run).await.unwrap().is_empty());
    let stack = client.request("stackTrace", json!({"threadId":1})).await;
    let id = &stack["body"]["stackFrames"][0]["id"];
    let scopes = client.request("scopes", json!({"frameId":id})).await;
    let reference = &scopes["body"]["scopes"][0]["variablesReference"];
    let vars = client
        .request("variables", json!({"variablesReference":reference}))
        .await;
    assert_eq!(vars["body"]["variables"][0]["value"], "0");
    assert_eq!(
        client
            .request("setVariable", json!({"variablesReference":reference}))
            .await["success"],
        false
    );
    assert_eq!(
        client.request("next", json!({"threadId":1})).await["success"],
        true
    );
    assert_eq!(client.message().await["body"]["reason"], "step");
    assert!(
        store
            .list_operations(&run)
            .await
            .unwrap()
            .iter()
            .all(|op| op.request.kind != OperationKind::Tool)
    );
    assert_eq!(
        client
            .request("variables", json!({"variablesReference":reference}))
            .await["success"],
        false
    );
    assert_eq!(
        client.request("continue", json!({"threadId":1})).await["success"],
        true
    );
    assert_eq!(
        worker.await.unwrap().unwrap().state,
        RunState::Terminal(Terminal::Succeeded)
    );
    assert_eq!(client.message().await["event"], "terminated");
    assert_eq!(
        client.request("disconnect", json!({})).await["success"],
        true
    );
    session.await.unwrap().unwrap();
}

#[tokio::test]
async fn dap_stop_deadline_and_eof_fence_dispatch() {
    for disconnect in [false, true] {
        let (mut client, store, run, session, worker) =
            step_session(Duration::from_millis(500)).await;
        if disconnect {
            drop(client);
        } else {
            assert_eq!(client.message().await["event"], "terminated");
            assert_eq!(
                client.request("continue", json!({"threadId":1})).await["success"],
                false
            );
            drop(client);
        }
        session.await.unwrap().unwrap();
        let _ = worker.await.unwrap();
        assert!(matches!(
            store.get(&run).await.unwrap().state,
            RunState::Terminal(Terminal::Cancelled(_))
        ));
        assert!(store.list_operations(&run).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn dap_tool_stop_cancellation_leaves_no_tool_intent() {
    for disconnect in [false, true] {
        let (mut client, store, run, session, worker) = step_session(Duration::from_secs(1)).await;
        assert_eq!(
            client.request("next", json!({"threadId":1})).await["success"],
            true
        );
        assert_eq!(client.message().await["body"]["reason"], "step");
        assert!(
            store
                .list_operations(&run)
                .await
                .unwrap()
                .iter()
                .all(|op| op.request.kind != OperationKind::Tool)
        );
        if !disconnect {
            assert_eq!(client.message().await["event"], "terminated");
        }
        drop(client);
        session.await.unwrap().unwrap();
        let result = worker.await.unwrap().unwrap();
        assert!(matches!(
            result.state,
            RunState::Terminal(Terminal::Cancelled(_))
        ));
        assert!(
            store
                .list_operations(&run)
                .await
                .unwrap()
                .iter()
                .all(|op| op.request.kind != OperationKind::Tool)
        );
    }
}
