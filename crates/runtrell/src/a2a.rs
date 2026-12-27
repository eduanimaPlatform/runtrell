// SPDX-License-Identifier: Apache-2.0
//! A2A 1.0 JSON-RPC and SSE over HTTP for an embedded runtime.
use crate::{
    Error, ObservationStream, RunHandle, RunRecord, RunSpec, RunState, RunStore, Terminal,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{convert::Infallible, future::Future, sync::Arc, time::Duration};
use tokio::sync::broadcast::{Receiver, error::RecvError};

const PREFIX: &str = "a2a:1.0:";

/// Identity established by the host's bearer verifier.
pub struct Identity {
    pub tenant: String,
    pub principal: String,
}

/// Host configuration for the single text skill. The host selects its account,
/// model configuration, policy and a finite Run deadline. Keep the spec stable
/// across retransmission of the same message ID. The host runs its workers
/// against the supplied store.
pub trait Host: Send + Sync + 'static {
    fn authenticate(&self, bearer: &str) -> impl Future<Output = Option<Identity>> + Send;
    fn configure(
        &self,
        identity: &Identity,
        message_id: &str,
        text: &str,
    ) -> crate::Result<RunSpec>;
}

struct Server<S, H> {
    store: Arc<S>,
    host: H,
    observations: Arc<ObservationStream>,
}

/// Mounts the public card and authenticated RPC endpoint. Serve behind HTTPS
/// with the exact externally reachable RPC URL in the card.
pub fn router(
    store: Arc<impl RunStore + 'static>,
    host: impl Host,
    observations: Arc<ObservationStream>,
    public_rpc_url: &str,
) -> Router {
    let card = json!({
        "name": "Runtrell", "description": "Run a text task using the host's configured agent.",
        "version": env!("CARGO_PKG_VERSION"),
        "supportedInterfaces": [{"url": public_rpc_url, "protocolBinding": "JSONRPC", "protocolVersion": "1.0"}],
        "capabilities": {"streaming": true},
        "defaultInputModes": ["text/plain"], "defaultOutputModes": ["text/plain"],
        "securitySchemes": {"bearer":{"httpAuthSecurityScheme":{"scheme":"Bearer"}}},
        "securityRequirements": [{"schemes":{"bearer":{}}}],
        "skills":[{"id":"run-text","name":"Run text task","description":"Submit a text request.","tags":["text"]}]
    });
    Router::new()
        .route(
            "/.well-known/agent-card.json",
            get(move || async move { Json(card) }),
        )
        .route("/a2a", post(rpc))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(Arc::new(Server {
            store,
            host,
            observations,
        }))
}

#[derive(Clone, Copy)]
struct Fault(i32, &'static str);
impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self(-32001, "Task not found"),
            Error::Conflict => Self(-32602, "Conflicting message ID"),
            Error::Invalid(_) | Error::RequestByteLimit => INVALID,
            Error::PermissionDenied => Self(-32004, "Operation denied"),
            _ => Self(-32603, "Internal error"),
        }
    }
}
const INVALID: Fault = Fault(-32602, "Invalid parameters");
const UNSUPPORTED: Fault = Fault(-32004, "Unsupported operation");

fn result(id: &Value, value: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":value})
}
fn fault(id: &Value, Fault(code, message): Fault) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn rpc<S: RunStore + 'static, H: Host>(
    State(server): State<Arc<Server<S, H>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("bearer") && !token.is_empty())
        .map(|(_, token)| token);
    let identity = match bearer {
        Some(token) => server.host.authenticate(token).await,
        None => None,
    };
    let Some(identity) = identity.filter(|i| !i.tenant.is_empty() && !i.principal.is_empty())
    else {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return Json(fault(&Value::Null, Fault(-32700, "Invalid JSON payload"))).into_response();
    };
    let id = &request["id"];
    let Some(method) = request["method"].as_str().filter(|_| {
        request["jsonrpc"] == "2.0"
            && (id.is_string()
                || id.is_i64()
                || id.is_u64()
                || request.get("id") == Some(&Value::Null))
    }) else {
        return Json(fault(&Value::Null, Fault(-32600, "Invalid request"))).into_response();
    };
    if headers
        .get("a2a-version")
        .and_then(|value| value.to_str().ok())
        != Some("1.0")
    {
        return Json(fault(id, Fault(-32009, "Version not supported"))).into_response();
    }
    match server.call(identity, id, method, &request["params"]).await {
        Ok(response) => response,
        Err(error) => Json(fault(id, error)).into_response(),
    }
}

impl<S: RunStore + 'static, H: Host> Server<S, H> {
    async fn task(&self, identity: &Identity, handle: &RunHandle) -> Result<RunRecord, Fault> {
        let run = match self.store.get_embedded(handle).await {
            Err(Error::Closed) => return Err(Error::NotFound.into()),
            result => result?,
        };
        if run.spec.tenant != identity.tenant
            || run.spec.principal != identity.principal
            || !run.spec.request_key.starts_with(PREFIX)
        {
            return Err(Error::NotFound.into());
        }
        Ok(run)
    }

    async fn submit(&self, identity: &Identity, params: &Value) -> Result<RunHandle, Fault> {
        let message = &params["message"];
        if message["role"] != "ROLE_USER" {
            return Err(INVALID);
        }
        if let Some(task_id) = message.get("taskId") {
            let handle = RunHandle {
                tenant: identity.tenant.clone(),
                id: task_id
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or(INVALID)?
                    .into(),
            };
            self.task(identity, &handle).await?;
            return Err(UNSUPPORTED);
        }
        if message.get("contextId").is_some() {
            return Err(UNSUPPORTED);
        }
        let key = message["messageId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or(INVALID)?;
        let parts = message["parts"]
            .as_array()
            .filter(|p| !p.is_empty())
            .ok_or(INVALID)?;
        let text = parts
            .iter()
            .map(|part| {
                if part.get("data").is_some()
                    || part.get("url").is_some()
                    || part.get("raw").is_some()
                {
                    return Err(Fault(-32005, "Only text parts are supported"));
                }
                if let Some(media_type) = part.get("mediaType")
                    && media_type != "text/plain"
                {
                    return Err(Fault(-32005, "Only text/plain is supported"));
                }
                part["text"]
                    .as_str()
                    .ok_or(Fault(-32005, "Only text parts are supported"))
            })
            .collect::<Result<Vec<_>, _>>()?
            .join("\n");
        let mut spec = self.host.configure(identity, key, &text)?;
        spec.tenant.clone_from(&identity.tenant);
        spec.principal.clone_from(&identity.principal);
        spec.request_key = format!("{PREFIX}{key}");
        spec.input = text;
        spec.parent = None;
        spec.session = None;
        if spec.deadline.is_none() {
            return Err(Fault(-32603, "Host Run deadline is required"));
        }
        if spec.transcript.purges_success() {
            return Err(Fault(-32603, "A2A requires retained successful output"));
        }
        Ok(self.store.start(spec).await?)
    }

    async fn call(
        self: Arc<Self>,
        identity: Identity,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<Response, Fault> {
        if !params.is_object() || params.get("tenant").is_some() {
            return Err(INVALID);
        }
        let mut events = self.observations.subscribe();
        let handle = match method {
            "SendMessage" | "SendStreamingMessage" => {
                if params["configuration"]
                    .get("taskPushNotificationConfig")
                    .is_some()
                {
                    return Err(Fault(-32003, "Push notification is not supported"));
                }
                self.submit(&identity, params).await?
            }
            "GetTask" | "SubscribeToTask" | "CancelTask" => RunHandle {
                tenant: identity.tenant.clone(),
                id: params["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(INVALID)?
                    .to_owned(),
            },
            "ListTasks" => return Err(UNSUPPORTED),
            "GetExtendedAgentCard" => return Err(UNSUPPORTED),
            "CreateTaskPushNotificationConfig"
            | "GetTaskPushNotificationConfig"
            | "ListTaskPushNotificationConfigs"
            | "DeleteTaskPushNotificationConfig" => {
                return Err(Fault(-32003, "Push notification is not supported"));
            }
            _ => return Err(Fault(-32601, "Method not found")),
        };
        let mut run = self.task(&identity, &handle).await?;
        match method {
            "CancelTask" => {
                match self.store.cancel(&handle, "A2A CancelTask").await {
                    Err(Error::Closed) => return Err(Fault(-32002, "Task cannot be canceled")),
                    other => other?,
                }
                run = self.task(&identity, &handle).await?;
            }
            "SubscribeToTask" if terminal(&run) => return Err(UNSUPPORTED),
            "SubscribeToTask" | "SendStreamingMessage" => {
                return Ok(self.stream(identity, id.clone(), run, events));
            }
            "SendMessage" if params["configuration"]["returnImmediately"] != true => {
                while !terminal(&run) {
                    changed(&handle, &mut events).await;
                    run = self.task(&identity, &handle).await?;
                }
            }
            _ => {}
        }
        let task = view(&run);
        Ok(Json(result(
            id,
            if method == "SendMessage" {
                json!({"task":task})
            } else {
                task
            },
        ))
        .into_response())
    }

    fn stream(
        self: Arc<Self>,
        identity: Identity,
        id: Value,
        run: RunRecord,
        events: Receiver<crate::Event>,
    ) -> Response {
        let handle = run.handle.clone();
        let initial = view(&run);
        let pending = std::collections::VecDeque::from([json!({"task":initial})]);
        let state = (
            self,
            identity,
            id,
            handle,
            events,
            pending,
            initial["status"].clone(),
            terminal(&run),
        );
        let messages = futures_util::stream::unfold(
            state,
            |(server, identity, id, handle, mut events, mut pending, mut status, mut done)| async move {
                let message = loop {
                    if let Some(update) = pending.pop_front() {
                        break result(&id, update);
                    }
                    if done {
                        return None;
                    }
                    changed(&handle, &mut events).await;
                    let run = match server.task(&identity, &handle).await {
                        Ok(run) => run,
                        Err(error) => {
                            done = true;
                            break fault(&id, error);
                        }
                    };
                    let task = view(&run);
                    done = terminal(&run);
                    if let Some(artifacts) = task["artifacts"].as_array() {
                        for artifact in artifacts {
                            pending.push_back(json!({"artifactUpdate":{
                                "taskId":handle.id,"contextId":handle.id,"artifact":artifact,"lastChunk":true
                            }}));
                        }
                    }
                    if status != task["status"] {
                        status = task["status"].clone();
                        pending.push_back(json!({"statusUpdate":{
                            "taskId":handle.id,"contextId":handle.id,"status":status
                        }}));
                    }
                };
                Some((
                    Ok::<_, Infallible>(Event::default().data(message.to_string())),
                    (server, identity, id, handle, events, pending, status, done),
                ))
            },
        );
        (
            [(header::CACHE_CONTROL, "no-store")],
            Sse::new(messages).keep_alive(KeepAlive::default()),
        )
            .into_response()
    }
}

async fn changed(handle: &RunHandle, events: &mut Receiver<crate::Event>) {
    // Poll committed state even when another process publishes no local event.
    let _ = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            match events.recv().await {
                Ok(event) if event.run != *handle => continue,
                Ok(_) | Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    })
    .await;
}

fn terminal(run: &RunRecord) -> bool {
    matches!(run.state, RunState::Terminal(_))
}

fn view(run: &RunRecord) -> Value {
    let state = match run.state {
        RunState::Queued => "SUBMITTED",
        RunState::Running | RunState::Waiting(_) | RunState::Finalizing => "WORKING",
        RunState::Terminal(Terminal::Succeeded) => "COMPLETED",
        RunState::Terminal(Terminal::Cancelled(_)) => "CANCELED",
        RunState::Terminal(_) => "FAILED",
    };
    let id = &run.handle.id;
    let mut task = json!({"id":id,"contextId":id,"status":{"state":format!("TASK_STATE_{state}")}});
    if let Some(output) = run.output.as_ref().filter(|_| state == "COMPLETED") {
        let text = output
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| output.to_string());
        task["artifacts"] = json!([{"artifactId":id,"parts":[{"text":text}]}]);
    }
    task
}
