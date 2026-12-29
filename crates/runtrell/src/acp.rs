// SPDX-License-Identifier: Apache-2.0
//! ACP v1 agent transport for an embedding host.
use crate::{
    ApprovalDecision, ApprovalRequest, ApprovalRoute, CancellationStatus, Claim, Clock,
    ControlStore, DispatchStop, Event, EventKind, Finalizer, ItemUpdate, ModelPort,
    ObservationStream, Operation, OperationKind, Policy, Progress, Result, RunHandle, RunRecord,
    RunState, Runtime, SharedBudgetSelection, Terminal, TerminalStatus, Tool, Validator,
    committed_observations,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
pub use agent_client_protocol::v1::schema;
use agent_client_protocol::{Agent, Client, ConnectTo, Error, Stdio};
use schema::*;
use serde_json::json;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};

/// Route name reserved for the connected ACP reviewer. All other routes run
/// through the host's policy.
pub const CLIENT_REVIEWER: &str = "acp-client";

/// The host selects tenant, principal, workspace, model, limits and isolation.
/// It validates every client-supplied cwd and MCP server before using them.
pub trait SessionHost: Send + Sync + 'static {
    type Session: Send + Sync + 'static;
    type Turn: Turn;

    fn open(
        &self,
        request: NewSessionRequest,
    ) -> impl Future<Output = Result<Self::Session>> + Send;

    /// Admit a fresh Run for the prompt. Execution starts only through
    /// [`Turn::drive`]. Use [`TurnContext::policy`] on that Run's runtime.
    fn prepare(
        &self,
        session: Arc<Self::Session>,
        prompt: String,
        context: TurnContext,
    ) -> impl Future<Output = Result<Self::Turn>> + Send;
}

/// The handle to one admitted Run. A runtime and its claim implement this
/// directly. Hosts may wrap it to manage session context or a worker lease.
pub trait Turn: Send + Sync + 'static {
    fn run(&self) -> &RunHandle;
    fn drive(&self) -> impl Future<Output = Result<RunRecord>> + Send;

    /// Drive the turn with a signal that can interrupt idle waits during shutdown.
    /// A driver that is already executing must still drain its in-flight work.
    fn drive_with_stop(
        &self,
        _stop: &DispatchStop,
    ) -> impl Future<Output = Result<RunRecord>> + Send {
        self.drive()
    }

    fn cancel(&self) -> impl Future<Output = Result<RunRecord>> + Send;
    fn snapshot(&self) -> impl Future<Output = Result<Vec<Event>>> + Send;
}

impl<S, M, T, P, C, V, F> Turn for (Arc<Runtime<S, M, T, P, C, V, F>>, Claim)
where
    S: ControlStore + 'static,
    M: ModelPort + 'static,
    T: Tool + 'static,
    P: Policy + 'static,
    C: Clock + 'static,
    V: Validator + 'static,
    F: Finalizer + 'static,
{
    fn run(&self) -> &RunHandle {
        &self.1.run
    }

    async fn drive(&self) -> Result<RunRecord> {
        self.drive_with_stop(&DispatchStop::default()).await
    }

    async fn drive_with_stop(&self, stop: &DispatchStop) -> Result<RunRecord> {
        loop {
            if stop.is_requested() {
                return self.0.store.get(self.run()).await;
            }
            match Box::pin(self.0.drive_with_retry_schedule(&self.1)).await {
                Ok((record, retry_at)) if matches!(&record.state, RunState::Waiting(reason) if reason == "retry backoff") =>
                {
                    // The pass that records a retryable receipt yields once to
                    // compute its schedule from the committed attempt.
                    if let Some(retry_at) = retry_at {
                        let wake_at = [
                            Some(retry_at),
                            record.spec.deadline,
                            record.owner.as_ref().map(|owner| owner.lease_until),
                        ]
                        .into_iter()
                        .flatten()
                        .min()
                        .unwrap_or(retry_at);
                        tokio::select! {
                            biased;
                            () = stop.requested() => return Ok(record),
                            () = self.0.clock.wait_until(wake_at) => {}
                        }
                    }
                }
                Ok((record, _)) => return Ok(record),
                Err(error) => {
                    // A closed or interrupted drive can still have a committed terminal.
                    let record = self.0.store.get(self.run()).await?;
                    return if matches!(record.state, RunState::Terminal(_)) {
                        Ok(record)
                    } else {
                        Err(error)
                    };
                }
            }
        }
    }

    async fn cancel(&self) -> Result<RunRecord> {
        let result = Box::pin(self.0.cancel(&self.1, "ACP cancellation")).await;
        if result.is_err() {
            let record = self.0.store.get(self.run()).await?;
            if matches!(record.state, RunState::Terminal(_)) {
                return Ok(record);
            }
        }
        result
    }

    async fn snapshot(&self) -> Result<Vec<Event>> {
        committed_observations(&*self.0.store, self.run()).await
    }
}

struct Review {
    request: ApprovalRequest,
    reply: oneshot::Sender<Option<ApprovalDecision>>,
}

/// A prompt's observation and permission channels. The policy wrapper keeps
/// ordinary authorization and the configured route chain in force.
pub struct TurnContext {
    observations: Arc<ObservationStream>,
    reviews: mpsc::Sender<Review>,
}

impl TurnContext {
    pub fn policy<P: Policy>(self, policy: P) -> AcpPolicy<P> {
        AcpPolicy {
            inner: policy,
            context: self,
        }
    }
}

pub struct AcpPolicy<P> {
    inner: P,
    context: TurnContext,
}

impl<P: Policy> Policy for AcpPolicy<P> {
    fn authorize(&self, run: &RunRecord, target: &str, permission: &str) -> Result<()> {
        self.inner.authorize(run, target, permission)
    }

    fn dispatch_stop(&self) -> Option<crate::DispatchStop> {
        self.inner.dispatch_stop()
    }

    fn provider_quota_group(
        &self,
        run: &RunRecord,
        request: &crate::DispatchRequest,
    ) -> Result<Option<String>> {
        self.inner.provider_quota_group(run, request)
    }

    async fn shared_budget_accounts(
        &self,
        run: &RunRecord,
        request: &crate::DispatchRequest,
        now: u64,
    ) -> Result<SharedBudgetSelection> {
        self.inner.shared_budget_accounts(run, request, now).await
    }

    fn allow_model_outcome_retry(&self, run: &RunRecord, request: &crate::DispatchRequest) -> bool {
        self.inner.allow_model_outcome_retry(run, request)
    }

    fn observations(&self) -> Option<&ObservationStream> {
        Some(&self.context.observations)
    }

    fn debugger(&self) -> Option<&crate::dap::Control> {
        self.inner.debugger()
    }

    fn approval_routes(
        &self,
        run: &RunRecord,
        op: &Operation,
        permission: &str,
    ) -> Vec<ApprovalRoute> {
        self.inner.approval_routes(run, op, permission)
    }

    async fn review(&self, request: ApprovalRequest) -> Option<ApprovalDecision> {
        if request.route.name != CLIENT_REVIEWER {
            return self.inner.review(request).await;
        }
        let (reply, receive) = oneshot::channel();
        self.context
            .reviews
            .send(Review { request, reply })
            .await
            .ok()?;
        receive.await.ok().flatten()
    }
}

enum ForegroundState<T> {
    Idle,
    Running(SessionId, watch::Sender<bool>),
    StopUnconfirmed(Arc<T>),
}

struct Foreground<T> {
    state: Mutex<ForegroundState<T>>,
    finished: Notify,
}

struct ForegroundTurn<T> {
    active: Arc<Foreground<T>>,
    cancel: watch::Receiver<bool>,
    unconfirmed: Option<Arc<T>>,
}

impl<T> Drop for ForegroundTurn<T> {
    fn drop(&mut self) {
        *self.active.state.lock().unwrap() = self
            .unconfirmed
            .take()
            .map_or(ForegroundState::Idle, ForegroundState::StopUnconfirmed);
        self.active.finished.notify_one();
    }
}

impl<T: Turn> ForegroundTurn<T> {
    fn begin(
        active: Arc<Foreground<T>>,
        session: SessionId,
    ) -> agent_client_protocol::Result<Self> {
        let (cancel, unconfirmed) = {
            let mut active = active.state.lock().unwrap();
            let unconfirmed = match &*active {
                ForegroundState::Idle => None,
                ForegroundState::StopUnconfirmed(turn) => Some(turn.clone()),
                ForegroundState::Running(..) => return Err(agent_busy()),
            };
            let (send, recv) = watch::channel(false);
            *active = ForegroundState::Running(session, send);
            (recv, unconfirmed)
        };
        Ok(Self {
            active,
            cancel,
            unconfirmed,
        })
    }

    async fn confirm_previous_stop(&mut self) -> agent_client_protocol::Result<()> {
        if let Some(turn) = &self.unconfirmed
            && !turn.cancel().await.as_ref().is_ok_and(stop_confirmed)
        {
            return Err(agent_busy());
        }
        self.unconfirmed = None;
        Ok(())
    }
}

fn agent_busy() -> Error {
    Error::invalid_params().data(json!({"reason":"agent_busy"}))
}

pub async fn serve_stdio(host: Arc<impl SessionHost>) -> agent_client_protocol::Result<()> {
    serve(host, Stdio::new()).await
}

/// Serve a single ACP connection on stdio or an SDK transport.
pub async fn serve(
    host: Arc<impl SessionHost>,
    transport: impl ConnectTo<Agent>,
) -> agent_client_protocol::Result<()> {
    let initialized = Arc::new(AtomicBool::new(false));
    let sessions = Arc::new(Mutex::new(HashMap::<SessionId, Arc<_>>::new()));
    let active = Arc::new(Foreground {
        state: Mutex::new(ForegroundState::Idle),
        finished: Notify::new(),
    });
    let open_host = host.clone();
    let open_sessions = sessions.clone();
    let open_initialized = initialized.clone();
    let prompt_active = active.clone();
    let close_active = active.clone();
    let prompt_initialized = initialized.clone();

    Agent
        .v1()
        .on_receive_request(
            async move |_: InitializeRequest, responder, _| {
                initialized.store(true, Ordering::Release);
                responder.respond(InitializeResponse::new(ProtocolVersion::V1))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: NewSessionRequest, responder, connection: ConnectionTo<Client>| {
                if !open_initialized.load(Ordering::Acquire)
                    || !request.cwd.is_absolute()
                    || request
                        .mcp_servers
                        .iter()
                        .any(|server| !matches!(server, McpServer::Stdio(_)))
                {
                    return responder.respond_with_error(Error::invalid_params());
                }
                let host = open_host.clone();
                let sessions = open_sessions.clone();
                connection.spawn(async move {
                    match host.open(request).await {
                        Ok(session) => {
                            let id = SessionId::new(uuid::Uuid::new_v4().to_string());
                            sessions
                                .lock()
                                .unwrap()
                                .insert(id.clone(), Arc::new(session));
                            responder.respond(NewSessionResponse::new(id))
                        }
                        Err(error) => responder.respond_with_error(runtime_error(error)),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: PromptRequest, responder, connection: ConnectionTo<Client>| {
                if !prompt_initialized.load(Ordering::Acquire) {
                    return responder.respond_with_error(Error::invalid_params());
                }
                let session = sessions.lock().unwrap().get(&request.session_id).cloned();
                let Some(session) = session else {
                    return responder.respond_with_error(Error::invalid_params());
                };
                let foreground = match ForegroundTurn::begin(
                    prompt_active.clone(),
                    request.session_id.clone(),
                ) {
                    Ok(foreground) => foreground,
                    Err(error) => return responder.respond_with_error(error),
                };
                let host = host.clone();
                let peer = connection.clone();
                connection.spawn(async move {
                    let mut foreground = foreground;
                    let result = prompt(&*host, session, request, &peer, &mut foreground).await;
                    drop(foreground);
                    if peer.is_incoming_closed() {
                        return Ok(());
                    }
                    match result {
                        Ok(response) => responder.respond(response),
                        Err(error) => responder.respond_with_error(error),
                    }
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |request: CancelNotification, _| {
                if let ForegroundState::Running(session, cancel) = &*active.state.lock().unwrap()
                    && session == &request.session_id
                {
                    cancel.send_replace(true);
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(transport, async move |connection| {
            loop {
                let incoming_closed = connection.is_incoming_closed();
                match *close_active.state.lock().unwrap() {
                    ForegroundState::StopUnconfirmed(_) | ForegroundState::Idle
                        if incoming_closed =>
                    {
                        return Ok(());
                    }
                    _ => {}
                }
                tokio::select! {
                    () = connection.incoming_closed(), if !incoming_closed => {}
                    () = close_active.finished.notified() => {}
                }
            }
        })
        .await
}

async fn prompt<H: SessionHost>(
    host: &H,
    session: Arc<H::Session>,
    request: PromptRequest,
    connection: &ConnectionTo<Client>,
    foreground: &mut ForegroundTurn<H::Turn>,
) -> agent_client_protocol::Result<PromptResponse> {
    let mut text = String::new();
    for block in request.prompt {
        match block {
            ContentBlock::Text(block) => text.push_str(&block.text),
            _ => return Err(Error::invalid_params().data(json!({"reason":"text_prompts_only"}))),
        }
    }
    foreground.confirm_previous_stop().await?;
    let observations = Arc::new(ObservationStream::new(256));
    let mut events = observations.subscribe();
    let (reviews, mut review_requests) = mpsc::channel(1);
    let turn = host
        .prepare(
            session,
            text,
            TurnContext {
                observations,
                reviews,
            },
        )
        .await
        .map_err(runtime_error)?;
    let turn = Arc::new(turn);
    foreground.unconfirmed = Some(turn.clone());
    let mut projection = Projection::new(connection, &request.session_id);

    let stop = DispatchStop::default();
    let drive = turn.drive_with_stop(&stop);
    tokio::pin!(drive);
    let driven = {
        let cancelled = foreground.cancel.wait_for(|cancelled| *cancelled);
        let review = handle_reviews(
            &mut review_requests,
            connection,
            &request.session_id,
            turn.run(),
        );
        let updates = forward(turn.as_ref(), &mut projection, &mut events);
        tokio::pin!(cancelled, review, updates);
        tokio::select! {
            biased;
            _ = &mut cancelled => None,
            _ = connection.incoming_closed() => None,
            result = &mut drive => Some(result),
            _ = &mut updates => None,
            () = &mut review => None,
        }
    };
    drop(review_requests);
    let Some(driven) = driven else {
        // Keep polling the driver so it can release its admission slot and
        // settle any receipt that arrives concurrently with cancellation.
        stop.request();
        let (cancelled, finished) = tokio::join!(biased; turn.cancel(), drive);
        let status = [&cancelled, &finished]
            .iter()
            .filter_map(|result| {
                result
                    .as_ref()
                    .ok()
                    .and_then(RunRecord::cancellation_status)
            })
            .max_by_key(|status| *status == CancellationStatus::StopConfirmed);
        if status == Some(CancellationStatus::StopConfirmed)
            || [cancelled, finished]
                .iter()
                .any(|result| result.as_ref().is_ok_and(stop_confirmed))
        {
            foreground.unconfirmed = None;
        }
        if !connection.is_incoming_closed() {
            projection.flush(turn.as_ref(), &mut events).await?;
        }
        return Ok(cancelled_response(status));
    };
    let record = match driven {
        Ok(record) if matches!(record.state, RunState::Terminal(_)) => record,
        other => {
            if turn.cancel().await.as_ref().is_ok_and(stop_confirmed) {
                foreground.unconfirmed = None;
            }
            projection.flush(turn.as_ref(), &mut events).await?;
            return Err(other
                .err()
                .map_or_else(Error::internal_error, runtime_error));
        }
    };
    if stop_confirmed(&record) {
        foreground.unconfirmed = None;
    }
    projection.flush(turn.as_ref(), &mut events).await?;
    match record.state {
        RunState::Terminal(Terminal::Succeeded) => {
            if let Some(output) = record.output {
                let text = match output {
                    serde_json::Value::String(text) => text,
                    json => json.to_string(),
                };
                projection.send(SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    text.into(),
                )))?;
            }
            Ok(PromptResponse::new(StopReason::EndTurn))
        }
        RunState::Terminal(Terminal::Cancelled(_)) => {
            let status = record.cancellation_status();
            Ok(cancelled_response(status))
        }
        _ => Err(Error::internal_error().data(json!({"reason":"run_did_not_complete"}))),
    }
}

fn stop_confirmed(record: &RunRecord) -> bool {
    matches!(record.state, RunState::Terminal(_))
        && matches!(record.stop, Progress::NotRequired | Progress::Confirmed)
}

fn cancelled_response(status: Option<CancellationStatus>) -> PromptResponse {
    PromptResponse::new(StopReason::Cancelled).meta(Meta::from_iter([
        (
            "runtrell/cancellationAccepted".into(),
            json!(status.is_some()),
        ),
        (
            "runtrell/stopConfirmed".into(),
            json!(status == Some(CancellationStatus::StopConfirmed)),
        ),
    ]))
}

fn runtime_error(error: crate::Error) -> Error {
    match error {
        crate::Error::Invalid(_) | crate::Error::NotFound | crate::Error::Unsupported(_) => {
            Error::invalid_params()
        }
        crate::Error::PermissionDenied => {
            Error::invalid_params().data(json!({"reason":"permission_denied"}))
        }
        _ => Error::internal_error(),
    }
}

async fn handle_reviews(
    reviews: &mut mpsc::Receiver<Review>,
    connection: &ConnectionTo<Client>,
    session: &SessionId,
    run: &RunHandle,
) {
    while let Some(Review { request, mut reply }) = reviews.recv().await {
        if &request.run != run {
            continue;
        }
        let mut options = vec![
            PermissionOption::new("allow-once", "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new("deny", "Deny", PermissionOptionKind::RejectOnce),
        ];
        if request.has_next {
            options.push(PermissionOption::new(
                "escalate",
                "Send to next reviewer",
                PermissionOptionKind::RejectOnce,
            ));
        }
        let tool = ToolCallUpdate::new(
            request.operation,
            ToolCallUpdateFields::new().title(request.target),
        );
        let decision = tokio::select! {
            biased;
            _ = reply.closed() => continue,
            result = connection.send_request(RequestPermissionRequest::new(session.clone(), tool, options)).block_task() => {
                match result.ok().map(|response| response.outcome) {
                    Some(RequestPermissionOutcome::Selected(selection)) => match selection.option_id.0.as_ref() {
                        "allow-once" => Some(ApprovalDecision::AllowOnce),
                        "escalate" if request.has_next => Some(ApprovalDecision::Escalate {
                            reason: "ACP client requested the next reviewer".into(),
                        }),
                        _ => Some(ApprovalDecision::Deny),
                    },
                    _ => None,
                }
            }
        };
        let _ = reply.send(decision);
    }
}

struct Projection<'a> {
    connection: &'a ConnectionTo<Client>,
    session: &'a SessionId,
    tools: HashMap<String, ToolCallStatus>,
}

impl<'a> Projection<'a> {
    fn new(connection: &'a ConnectionTo<Client>, session: &'a SessionId) -> Self {
        Self {
            connection,
            session,
            tools: HashMap::new(),
        }
    }

    fn send(&self, update: SessionUpdate) -> agent_client_protocol::Result<()> {
        self.connection
            .send_notification(SessionNotification::new(self.session.clone(), update))
    }

    fn event(&mut self, run: &RunHandle, event: Event) -> agent_client_protocol::Result<()> {
        if &event.run != run {
            return Ok(());
        }
        let (Some(id), Some(item)) = (event.operation, event.item) else {
            return Ok(());
        };
        if !matches!(item.kind, OperationKind::Tool | OperationKind::Sandbox)
            && !matches!(
                event.kind,
                EventKind::ItemUpdated(ItemUpdate::ApprovalRequested(_))
            )
            && !self.tools.contains_key(&id)
        {
            return Ok(());
        }
        if !self.tools.contains_key(&id) {
            self.send(SessionUpdate::ToolCall(ToolCall::new(
                id.clone(),
                item.target,
            )))?;
            self.tools.insert(id.clone(), ToolCallStatus::Pending);
        }
        let status = match event.kind {
            EventKind::ItemUpdated(ItemUpdate::Dispatched(_)) => ToolCallStatus::InProgress,
            EventKind::ItemCompleted(TerminalStatus::Completed) => ToolCallStatus::Completed,
            EventKind::ItemCompleted(_) => ToolCallStatus::Failed,
            _ => return Ok(()),
        };
        let previous = self.tools.get_mut(&id).unwrap();
        if *previous == status
            || matches!(previous, ToolCallStatus::Completed | ToolCallStatus::Failed)
        {
            return Ok(());
        }
        *previous = status;
        self.send(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            id,
            ToolCallUpdateFields::new().status(status),
        )))
    }

    async fn recover(&mut self, turn: &impl Turn) -> agent_client_protocol::Result<()> {
        for event in turn.snapshot().await.map_err(runtime_error)? {
            self.event(turn.run(), event)?;
        }
        Ok(())
    }

    async fn flush(
        &mut self,
        turn: &impl Turn,
        events: &mut broadcast::Receiver<Event>,
    ) -> agent_client_protocol::Result<()> {
        loop {
            match events.try_recv() {
                Ok(event) => self.event(turn.run(), event)?,
                Err(broadcast::error::TryRecvError::Lagged(_)) => self.recover(turn).await?,
                Err(_) => return Ok(()),
            }
        }
    }
}

async fn forward(
    turn: &impl Turn,
    projection: &mut Projection<'_>,
    events: &mut broadcast::Receiver<Event>,
) {
    loop {
        let sent = match events.recv().await {
            Ok(event) => projection.event(turn.run(), event),
            Err(broadcast::error::RecvError::Lagged(_)) => projection.recover(turn).await,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        };
        if sent.is_err() {
            return;
        }
    }
}
