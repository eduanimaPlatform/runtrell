// SPDX-License-Identifier: Apache-2.0
use crate::{ControlStore, Operation, Result, RunHandle, RunRecord, RunState, Terminal};
use std::{collections::BTreeSet, sync::Mutex};
use tokio::sync::broadcast;

pub trait Observer: Send + Sync {
    fn observe(&self, event: &Event);
}

/// A live notification. The sequence is local to the publishing stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub run: RunHandle,
    /// The host turn is identified by the Run ID within its tenant.
    pub operation: Option<String>,
    /// Stable, payload-free identity for a persisted operation.
    pub item: Option<ItemDescriptor>,
    pub sequence: u64,
    pub kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemDescriptor {
    pub kind: crate::OperationKind,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    RunStarted,
    TurnStarted,
    ItemStarted,
    ItemUpdated(ItemUpdate),
    ItemCompleted(TerminalStatus),
    TurnFinished(TerminalStatus),
    RunFinished(TerminalStatus),
    StopConfirmed,
    /// Optional display data supplied by the host.
    Delta(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemUpdate {
    ApprovalRequested(usize),
    ApprovalResolved(usize),
    Dispatched(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TerminalStatus {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

type EventKey = (RunHandle, Option<String>, EventKind);

/// Bounded live fan-out. On lag, reconnect by reading committed observations.
pub struct ObservationStream {
    sender: broadcast::Sender<Event>,
    seen: Mutex<(u64, BTreeSet<EventKey>)>,
}
impl ObservationStream {
    pub fn new(capacity: usize) -> Self {
        Self {
            sender: broadcast::channel(capacity).0,
            seen: Mutex::default(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.sender.subscribe()
    }

    /// Publish transient display data for an active observed item.
    pub fn delta(&self, run: &RunHandle, operation: &str, text: String) {
        self.observe(&event(run, Some(operation), EventKind::Delta(text)));
    }
}
impl Observer for ObservationStream {
    fn observe(&self, event: &Event) {
        let mut seen = self.seen.lock().unwrap();
        let key = (
            event.run.clone(),
            event.operation.clone(),
            event.kind.clone(),
        );
        if matches!(event.kind, EventKind::Delta(_)) {
            let (run, operation, _) = key;
            if !seen
                .1
                .contains(&(run.clone(), operation.clone(), EventKind::ItemStarted))
                || [
                    TerminalStatus::Completed,
                    TerminalStatus::Failed,
                    TerminalStatus::Cancelled,
                    TerminalStatus::Interrupted,
                ]
                .into_iter()
                .any(|status| {
                    seen.1.contains(&(
                        run.clone(),
                        operation.clone(),
                        EventKind::ItemCompleted(status),
                    )) || seen
                        .1
                        .contains(&(run.clone(), None, EventKind::RunFinished(status)))
                })
            {
                return;
            }
        } else if !seen.1.insert(key) {
            return;
        }
        seen.0 += 1;
        let mut event = event.clone();
        event.sequence = seen.0;
        let _ = self.sender.send(event);
    }
}

fn event(run: &RunHandle, operation: Option<&str>, kind: EventKind) -> Event {
    Event {
        run: run.clone(),
        operation: operation.map(str::to_owned),
        item: None,
        sequence: 0,
        kind,
    }
}

pub(crate) fn started(run: &RunHandle) -> [Event; 2] {
    [
        event(run, None, EventKind::RunStarted),
        event(run, None, EventKind::TurnStarted),
    ]
}

fn operation_event(op: &Operation, kind: EventKind) -> Event {
    let mut event = event(&op.run, Some(&op.id), kind);
    event.item = Some(ItemDescriptor {
        kind: op.request.kind,
        target: op.request.target.clone(),
    });
    event
}

pub(crate) fn dispatched(op: &Operation, send_count: u32) -> Event {
    operation_event(
        op,
        EventKind::ItemUpdated(ItemUpdate::Dispatched(send_count)),
    )
}

pub(crate) fn item(op: &Operation) -> Vec<Event> {
    let item_event = |kind| operation_event(op, kind);
    let mut events = vec![item_event(EventKind::ItemStarted)];
    let mut approvals = op.approvals.iter().enumerate().peekable();
    for sent in 0..=op.send_count {
        while approvals
            .peek()
            .is_some_and(|(_, entry)| entry.request.send_count == sent)
        {
            let (index, entry) = approvals.next().unwrap();
            events.push(item_event(EventKind::ItemUpdated(
                ItemUpdate::ApprovalRequested(index),
            )));
            if entry.decision.is_some() {
                events.push(item_event(EventKind::ItemUpdated(
                    ItemUpdate::ApprovalResolved(index),
                )));
            }
        }
        if sent < op.send_count {
            events.push(dispatched(op, sent + 1));
        }
    }
    if op.settled {
        let status = match op.state {
            crate::OperationState::Applied | crate::OperationState::Accepted => {
                TerminalStatus::Completed
            }
            _ if op.approvals.last().is_some_and(|entry| {
                entry.decision == Some(crate::ApprovalDecision::Cancelled)
            }) =>
            {
                TerminalStatus::Cancelled
            }
            _ => TerminalStatus::Failed,
        };
        events.push(item_event(EventKind::ItemCompleted(status)));
    }
    events
}

pub(crate) fn finished(run: &RunRecord) -> Vec<Event> {
    let RunState::Terminal(terminal) = &run.state else {
        return Vec::new();
    };
    let status = match terminal {
        Terminal::Succeeded => TerminalStatus::Completed,
        Terminal::Cancelled(_) => TerminalStatus::Cancelled,
        Terminal::DeadlineReached | Terminal::OutcomeUnknown(_) => TerminalStatus::Interrupted,
        _ => TerminalStatus::Failed,
    };
    let mut events = vec![
        event(&run.handle, None, EventKind::TurnFinished(status)),
        event(&run.handle, None, EventKind::RunFinished(status)),
    ];
    if run.cancellation_status() == Some(crate::CancellationStatus::StopConfirmed) {
        events.push(event(&run.handle, None, EventKind::StopConfirmed));
    }
    events
}

/// Reconstruct a committed view for an authorized host. Its deterministic order
/// groups each operation's lifecycle. Sequence numbers belong to this snapshot.
pub async fn committed_observations(
    store: &impl ControlStore,
    run: &RunHandle,
) -> Result<Vec<Event>> {
    let record = store.get(run).await?;
    let mut operations = store.list_operations(run).await?;
    operations.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
    let mut events = Vec::new();
    if record.generation > 0
        || !operations.is_empty()
        || matches!(record.state, RunState::Terminal(_))
    {
        events.extend(started(run));
    }
    events.extend(operations.iter().flat_map(item));
    events.extend(finished(&record));
    for (index, event) in events.iter_mut().enumerate() {
        event.sequence = index as u64 + 1;
    }
    Ok(events)
}
