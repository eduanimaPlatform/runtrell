// SPDX-License-Identifier: Apache-2.0
use crate::EventKind;
use serde_json::{Value, json};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_excludes_payloads_and_identifiers() {
        let event = crate::Event {
            run: crate::RunHandle {
                tenant: "secret tenant".into(),
                id: "secret run".into(),
            },
            operation: Some("secret operation".into()),
            item: Some(crate::observation::ItemDescriptor {
                kind: crate::OperationKind::Tool,
                target: "secret target".into(),
            }),
            sequence: 1,
            kind: EventKind::Delta("secret delta".into()),
        };
        let mut started = event.clone();
        started.kind = EventKind::ItemStarted;
        let value = projection(&[started, event]);
        assert_eq!(
            value,
            json!([{"name":"Operations observed","value":"1","variablesReference":0}])
        );
        assert!(!value.to_string().contains("secret"));
    }
}

use crate::{Error, RunHandle, RunSpec, RunState, RunStore};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{oneshot, watch},
    time::Instant,
};

fn projection(events: &[crate::Event]) -> Value {
    let count = events
        .iter()
        .filter(|event| event.kind == EventKind::ItemStarted)
        .count();
    json!([{"name":"Operations observed","value":count.to_string(),"variablesReference":0}])
}

/// Session-local controller. Install this same instance in the development
/// worker's Policy and pass it to the adapter. Create one per launch.
pub struct Control {
    key: String,
    timeout: Duration,
    state: Mutex<State>,
    changes: watch::Sender<i32>,
}

#[derive(Default)]
struct State {
    phase: Option<usize>,
    generation: i32,
    stop: Option<Stop>,
    break_next: bool,
    closed: bool,
}

struct Stop {
    generation: i32,
    label: &'static str,
    variables: Value,
    deadline: Instant,
    resume: oneshot::Sender<()>,
}

impl Control {
    pub fn new(stop_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            key: format!("dap:{}", uuid::Uuid::new_v4()),
            timeout: stop_timeout.min(Duration::from_secs(300)),
            state: Mutex::new(State {
                break_next: true,
                ..State::default()
            }),
            changes: watch::channel(0).0,
        })
    }

    pub(crate) fn matches(&self, run: &crate::RunRecord) -> bool {
        run.spec.parent.is_none() && run.spec.request_key == self.key
    }

    pub(crate) async fn checkpoint(
        &self,
        phase: Option<usize>,
        events: &[crate::Event],
    ) -> crate::Result<()> {
        let (resume, deadline) = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(Error::Closed);
            }
            if let Some(index) = phase
                && state.phase.replace(index) == Some(index)
            {
                return Ok(());
            }
            if !state.break_next {
                return Ok(());
            }
            if state.stop.is_some() {
                return Err(Error::Conflict);
            }
            let generation = state.generation.checked_add(1).ok_or(Error::Closed)?;
            let label = if phase.is_some() {
                "Before phase execution"
            } else {
                "Before tool dispatch"
            };
            let deadline = Instant::now() + self.timeout;
            let (send, receive) = oneshot::channel();
            state.generation = generation;
            state.stop = Some(Stop {
                generation,
                label,
                variables: projection(events),
                deadline,
                resume: send,
            });
            self.changes.send_replace(generation);
            (receive, deadline)
        };
        if tokio::time::timeout_at(deadline, resume)
            .await
            .is_ok_and(|answer| answer.is_ok())
        {
            return Ok(());
        }
        self.close();
        Err(Error::Closed)
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.stop = None;
        self.changes.send_replace(0);
    }

    fn inspect<T>(&self, f: impl FnOnce(&Stop) -> T) -> Option<T> {
        let state = self.state.lock().unwrap();
        state
            .stop
            .as_ref()
            .filter(|stop| Instant::now() < stop.deadline)
            .map(f)
    }

    fn resume(&self, generation: i32, next: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if state
            .stop
            .as_ref()
            .is_none_or(|stop| stop.generation != generation || Instant::now() >= stop.deadline)
        {
            return false;
        }
        let stop = state.stop.take().unwrap();
        state.break_next = next;
        self.changes.send_replace(0);
        stop.resume.send(()).is_ok()
    }
}

const MAX_MESSAGE: usize = 128 * 1024;
const MAX_HEADER: usize = 4096;

async fn read_frame(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<Value>> {
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        let bytes = reader.fill_buf().await?;
        if bytes.is_empty() {
            return if header.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let count = bytes
            .iter()
            .take(MAX_HEADER - header.len())
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len().min(MAX_HEADER - header.len()), |index| {
                index + 1
            });
        if count == 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        header.extend_from_slice(&bytes[..count]);
        reader.consume(count);
    }
    let header = std::str::from_utf8(&header).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut length = None;
    for line in header.trim_end_matches("\r\n").split("\r\n") {
        let (name, value) = line.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
        if name.eq_ignore_ascii_case("content-length") {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            if parsed == 0 || parsed > MAX_MESSAGE || length.replace(parsed).is_some() {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
    let mut body = vec![0; length.ok_or(io::ErrorKind::InvalidData)?];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

struct Output<W> {
    writer: W,
    seq: u64,
}

impl<W: AsyncWrite + Unpin> Output<W> {
    async fn send(&mut self, mut message: Value) -> io::Result<()> {
        self.seq += 1;
        message["seq"] = json!(self.seq);
        let data = message.to_string();
        self.writer
            .write_all(format!("Content-Length: {}\r\n\r\n", data.len()).as_bytes())
            .await?;
        self.writer.write_all(data.as_bytes()).await?;
        self.writer.flush().await
    }
    async fn event(&mut self, name: &str, body: Value) -> io::Result<()> {
        self.send(json!({"type":"event","event":name,"body":body}))
            .await
    }
}

struct Session<S: RunStore + 'static> {
    store: Arc<S>,
    control: Arc<Control>,
    run: Option<RunHandle>,
}

impl<S: RunStore + 'static> Session<S> {
    async fn cancel(&mut self) -> io::Result<()> {
        if let Some(run) = &self.run {
            match self.store.cancel(run, "DAP disconnect").await {
                Ok(()) | Err(Error::Closed) => {
                    self.run = None;
                }
                Err(error) => {
                    self.control.close();
                    return Err(io::Error::other(error));
                }
            }
        }
        self.control.close();
        Ok(())
    }
}

impl<S: RunStore + 'static> Drop for Session<S> {
    fn drop(&mut self) {
        self.control.close();
        if let Some(run) = self.run.take() {
            let store = self.store.clone();
            tokio::spawn(async move {
                let _ = store.cancel(&run, "DAP disconnect").await;
            });
        }
    }
}

/// Run one local development adapter over a DAP Content-Length stream.
/// The host supplies the Run configuration before connecting the IDE. The
/// worker must install this session's Control in Policy and service the store.
pub async fn serve<S: RunStore + 'static>(
    reader: impl AsyncBufRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    store: Arc<S>,
    control: Arc<Control>,
    mut spec: RunSpec,
) -> io::Result<()> {
    spec.request_key.clone_from(&control.key);
    spec.parent = None;
    let mut session = Session {
        store,
        control,
        run: None,
    };
    let outcome = session
        .exchange(reader, Output { writer, seq: 0 }, spec)
        .await;
    let cancel = session.cancel().await;
    outcome.and(cancel)
}

impl<S: RunStore + 'static> Session<S> {
    async fn exchange(
        &mut self,
        mut reader: impl AsyncBufRead + Unpin,
        mut output: Output<impl AsyncWrite + Unpin>,
        spec: RunSpec,
    ) -> io::Result<()> {
        let mut spec = Some(spec);
        let mut initialized = false;
        let mut pending_launch = None;
        let mut updates = self.control.changes.subscribe();
        let mut watchdog = tokio::time::interval(Duration::from_millis(250));
        let mut terminated = false;
        let mut announced = 0;
        loop {
            let frame = read_frame(&mut reader);
            tokio::pin!(frame);
            let message = loop {
                tokio::select! {
                    result = &mut frame => break result?,
                    _ = updates.changed() => {
                        if let Some(generation) = self.control.inspect(|stop| stop.generation) {
                            announced = generation;
                            let reason = if generation == 1 { "entry" } else { "step" };
                            output.event("stopped", json!({"reason":reason,"threadId":1,"allThreadsStopped":true})).await?;
                        }
                    }
                    _ = watchdog.tick(), if self.run.is_some() && !terminated => {
                        let record = self.store.get(self.run.as_ref().unwrap()).await.map_err(io::Error::other)?;
                        if matches!(record.state, RunState::Terminal(_)) {
                            terminated = true;
                            self.run = None;
                            self.control.close();
                            output.event("terminated", json!({})).await?;
                        }
                    }
                }
            };
            let Some(message) = message else {
                return Ok(());
            };
            if message["type"] != "request" {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let seq = message["seq"].as_u64().ok_or(io::ErrorKind::InvalidData)?;
            let command = message["command"]
                .as_str()
                .ok_or(io::ErrorKind::InvalidData)?;
            let args = &message["arguments"];
            if command == "launch"
                && initialized
                && pending_launch.is_none()
                && spec.is_some()
                && args["noDebug"] != true
            {
                pending_launch = Some(seq);
                output.event("initialized", json!({})).await?;
                continue;
            }
            let body = match command {
                "initialize" if !initialized => {
                    initialized = true;
                    Some(json!({"supportsConfigurationDoneRequest":true}))
                }
                "configurationDone" if pending_launch.is_some() => {
                    self.run = Some(self.store.start(spec.take().unwrap()).await.map_err(io::Error::other)?);
                    Some(json!({}))
                }
                "setExceptionBreakpoints" if pending_launch.is_some() || spec.is_none() => {
                    Some(json!({"breakpoints":[]}))
                }
                "threads" if self.run.is_some() => Some(json!({"threads":[{"id":1,"name":"Run"}]})),
                "stackTrace" if args["threadId"] == 1 => self.control.inspect(|stop| {
                    json!({"stackFrames":[{"id":stop.generation,"name":stop.label,"line":0,"column":0}],"totalFrames":1})
                }),
                "scopes" => self.control.inspect(|stop| {
                    (args["frameId"] == stop.generation).then(|| json!({"scopes":[{
                        "name":"Observations","variablesReference":stop.generation,"expensive":false
                    }]}))
                }).flatten(),
                "variables" => self.control.inspect(|stop| {
                    (args["variablesReference"] == stop.generation).then(|| json!({"variables":stop.variables}))
                }).flatten(),
                "continue" | "next" if args["threadId"] == 1 && self.control.resume(announced, command == "next") => {
                    announced = 0;
                    Some(json!({"allThreadsContinued":true}))
                }
                "disconnect" => {
                    self.cancel().await?;
                    Some(json!({}))
                }
                _ => None,
            };
            let mut response = json!({"type":"response","request_seq":seq,"command":command,"success":body.is_some()});
            if let Some(body) = body {
                response["body"] = body;
            } else {
                response["message"] = json!("Request unavailable in the current session state");
            }
            let success = response["success"] == true;
            output.send(response).await?;
            match command {
                "configurationDone" if success => {
                    // The launch completes only after the configuration response.
                    output
                        .send(json!({
                            "type": "response",
                            "request_seq": pending_launch.take().unwrap(),
                            "command": "launch",
                            "success": true,
                        }))
                        .await?;
                }
                "disconnect" => return Ok(()),
                _ => {}
            }
        }
    }
}
