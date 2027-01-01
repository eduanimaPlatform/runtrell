// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]
//! Internal execution admission. Hosts supply identity and policy for immutable submission bodies.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use futures_core::Stream;
use http::HeaderMap;
use runtrell::{Progress, RunSpec};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use wire::*;

mod retry_duration;
mod store;
mod transport;
pub use store::Store;

pub mod wire {
    pub use crate::retry_duration::RetryDuration;

    tonic::include_proto!("runtrell.execution.v1");
    // pbjson 0.9 borrows the static field list in generated diagnostic formatting.
    #[allow(clippy::useless_borrows_in_formatting)]
    mod protojson {
        use super::*;
        include!(concat!(env!("OUT_DIR"), "/runtrell.execution.v1.serde.rs"));
    }
}

#[derive(Clone)]
pub struct Caller {
    pub tenant: String,
    pub principal: String,
    pub request_source: String,
}

#[derive(Clone, Copy)]
pub enum Action {
    Status,
    Cancel,
    Result,
    Watch,
}

pub struct Resolved {
    /// Immutable input revision derived from the verified specification.
    pub input_revision: String,
    /// Host-selected runtime specification, including its business request key.
    pub spec: RunSpec,
}

/// Identity comes from authenticated transport credentials. Policies must permit
/// access to referenced resources, including credentials, accounts and artifacts.
pub trait Policy: Send + Sync + 'static {
    fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> impl Future<Output = Result<Caller, Failure>> + Send;
    /// Validate the verified immutable specification and authorize its referenced resources.
    /// Accept only supported media types and derive the RunSpec from the fixed body.
    /// The validated wire idempotency key is available for host-side binding checks,
    /// including on replays.
    fn resolve(
        &self,
        caller: &Caller,
        specification: &Specification,
        idempotency_key: &str,
    ) -> impl Future<Output = Result<Resolved, Failure>> + Send;
    fn authorize(
        &self,
        caller: &Caller,
        action: Action,
        run_id: &str,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
    /// Resolve and authorize committed artifact references through the host's
    /// artifact store, using the authenticated caller and public Run status.
    fn artifacts(
        &self,
        caller: &Caller,
        status: &RunStatus,
    ) -> impl Future<Output = Result<Vec<ArtifactRef>, Failure>> + Send;
}

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Invalid,
    Unauthenticated,
    Denied,
    NotFound,
    Conflict,
    Pending,
    Cursor,
    Full,
    Unavailable,
    /// Permanent storage failure. The transport does not attach a retry hint.
    StorageFailure,
    StorageByteLimit,
}

#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: Kind,
}

impl From<Kind> for Failure {
    fn from(kind: Kind) -> Self {
        Self { kind }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        match error
            .as_database_error()
            .and_then(|db| db.code())
            .as_deref()
        {
            Some("22023") => Kind::Invalid.into(),
            Some("23505") => Kind::Conflict.into(),
            Some("42501") => Kind::Denied.into(),
            _ => runtrell_postgres::storage_error("runtrell_service::sqlx", error).into(),
        }
    }
}

impl From<runtrell::Error> for Failure {
    fn from(error: runtrell::Error) -> Self {
        use runtrell::Error;
        match error {
            Error::Invalid(_) | Error::RequestByteLimit => Kind::Invalid,
            Error::PermissionDenied => Kind::Denied,
            Error::NotFound => Kind::NotFound,
            Error::Conflict => Kind::Conflict,
            Error::Backpressure => Kind::Full,
            Error::Closed | Error::Pending(_) | Error::RetryBackoff { .. } => Kind::Pending,
            Error::Storage => Kind::StorageFailure,
            Error::StorageByteLimit => Kind::StorageByteLimit,
            Error::TransientStorage => Kind::Unavailable,
            _ => Kind::Unavailable,
        }
        .into()
    }
}

impl Failure {
    pub fn detail(&self) -> ErrorDetail {
        let (reason, retry) = match self.kind {
            Kind::Invalid => ("invalid_request", false),
            Kind::Unauthenticated => ("authentication_required", false),
            Kind::Denied => ("access_denied", false),
            Kind::NotFound => ("run_not_found", false),
            Kind::Conflict => ("specification_conflict", false),
            Kind::Pending => ("result_pending", true),
            Kind::Cursor => ("cursor_out_of_range", false),
            Kind::Full => ("queue_full", true),
            Kind::Unavailable => ("store_unavailable", true),
            Kind::StorageFailure => ("storage_failure", false),
            Kind::StorageByteLimit => ("storage_byte_limit", false),
        };
        ErrorDetail {
            reason: reason.into(),
            retry_after: retry.then_some(RetryDuration {
                seconds: 1,
                nanos: 0,
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum StatusState {
    Queued,
    Running,
    Finalizing,
    Waiting,
    Succeeded,
    Canceled,
    ExecutionFailed,
    DeadlineReached,
    BudgetReached,
    StorageByteLimit,
    #[serde(rename = "outcome_unknown")]
    UncertainOutcome,
    Stalled,
}

#[derive(Deserialize)]
struct Snapshot {
    state: StatusState,
    canceled: bool,
    stop: Progress,
    cleanup: Progress,
    settlement: Progress,
}

impl Snapshot {
    fn status(self, id: &str, completion: Option<String>) -> RunStatus {
        let (phase, reason) = match self.state {
            StatusState::Queued => (Phase::Queued, ""),
            StatusState::Running => (Phase::Running, ""),
            StatusState::Finalizing => (Phase::Running, "finalizing"),
            StatusState::Waiting => (Phase::Waiting, "waiting"),
            StatusState::Succeeded => (Phase::Succeeded, ""),
            StatusState::Canceled => (Phase::Canceled, "canceled"),
            StatusState::ExecutionFailed => (Phase::Failed, "execution_failed"),
            StatusState::DeadlineReached => (Phase::Failed, "deadline_reached"),
            StatusState::BudgetReached => (Phase::Failed, "budget_reached"),
            StatusState::StorageByteLimit => (Phase::Failed, "storage_byte_limit"),
            StatusState::UncertainOutcome => (Phase::Failed, "outcome_unknown"),
            StatusState::Stalled => (Phase::Failed, "stalled"),
        };
        let progress = |value| match value {
            Progress::NotRequired => ProcessState::NotRequired,
            Progress::Pending => ProcessState::Pending,
            Progress::Unknown => ProcessState::Unknown,
            Progress::Confirmed => ProcessState::Complete,
        } as i32;
        RunStatus {
            run_id: id.into(),
            phase: phase as i32,
            reason: reason.into(),
            cancellation_requested: self.canceled,
            retry_after: None,
            stop: progress(self.stop),
            cleanup: progress(self.cleanup),
            settlement: progress(self.settlement),
            latest_sequence: 0,
            completion_id: if phase == Phase::Succeeded {
                completion.unwrap_or_default()
            } else {
                String::new()
            },
        }
    }
}

type EventStream = Pin<Box<dyn Stream<Item = Result<RunEvent, Failure>> + Send>>;

pub struct Service<P> {
    store: Store,
    policy: Arc<P>,
}

impl<P> Clone for Service<P> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            policy: self.policy.clone(),
        }
    }
}

impl<P: Policy> Service<P> {
    pub fn new(store: Store, policy: P) -> Self {
        Self {
            store,
            policy: Arc::new(policy),
        }
    }

    async fn caller(&self, headers: &HeaderMap) -> Result<Caller, Failure> {
        let caller = self.policy.authenticate(headers).await?;
        if [&caller.tenant, &caller.principal, &caller.request_source]
            .into_iter()
            .any(|part| !valid(part))
        {
            return Err(Kind::Unauthenticated.into());
        }
        Ok(caller)
    }

    async fn submit(&self, headers: &HeaderMap, request: SubmitRequest) -> Result<RunRef, Failure> {
        let caller = self.caller(headers).await?;
        let specification = request.specification.ok_or(Kind::Invalid)?;
        if !valid(&request.idempotency_key)
            || !valid_media_type(&specification.media_type)
            || specification.body.is_empty()
            || specification.body.len() > MAX_SPECIFICATION_BYTES
            || request.specification_digest.len() != 64
        {
            return Err(Kind::Invalid.into());
        }
        let digest = specification_digest(&specification);
        if digest != request.specification_digest {
            return Err(Kind::Invalid.into());
        }
        let resolved = self
            .policy
            .resolve(&caller, &specification, &request.idempotency_key)
            .await?;
        if !valid(&resolved.input_revision)
            || resolved.spec.request_key.is_empty()
            || resolved.spec.parent.is_some()
            || resolved.spec.tenant != caller.tenant
            || resolved.spec.principal != caller.principal
        {
            return Err(Kind::Invalid.into());
        }
        self.store
            .submit(&caller, &request.idempotency_key, &digest, resolved)
            .await
    }

    async fn owned(
        &self,
        headers: &HeaderMap,
        action: Action,
        id: &str,
    ) -> Result<(Caller, runtrell::RunHandle, store::Admission), Failure> {
        let caller = self.caller(headers).await?;
        if !valid(id) {
            return Err(Kind::Invalid.into());
        }
        self.policy.authorize(&caller, action, id).await?;
        let admission = self.store.owned(&caller, id).await?;
        let handle = runtrell::RunHandle {
            tenant: caller.tenant.clone(),
            id: id.into(),
        };
        Ok((caller, handle, admission))
    }

    async fn status(&self, headers: &HeaderMap, reference: RunRef) -> Result<RunStatus, Failure> {
        let (caller, handle, _) = self
            .owned(headers, Action::Status, &reference.run_id)
            .await?;
        self.store.status(&caller, &handle).await
    }

    async fn cancel(&self, headers: &HeaderMap, reference: RunRef) -> Result<RunStatus, Failure> {
        let (caller, handle, _) = self
            .owned(headers, Action::Cancel, &reference.run_id)
            .await?;
        self.store.cancel(&caller, &handle).await?;
        self.store.status(&caller, &handle).await
    }

    async fn result(&self, headers: &HeaderMap, reference: RunRef) -> Result<RunResult, Failure> {
        let (caller, handle, admission) = self
            .owned(headers, Action::Result, &reference.run_id)
            .await?;
        let (status, completion, configuration_revision) =
            self.store.result_run(&caller, &handle).await?;
        if completion.is_none() && status.phase == Phase::Succeeded as i32 {
            return Err(Kind::StorageFailure.into());
        }
        let artifacts = self.policy.artifacts(&caller, &status).await;
        // The Run may have been erased or deleted while the host resolved artifacts.
        let (current, current_completion, current_configuration_revision) =
            self.store.result_run(&caller, &handle).await?;
        if current_completion != completion
            || current_configuration_revision != configuration_revision
            || current.phase != status.phase
        {
            return Err(Kind::StorageFailure.into());
        }
        Ok(RunResult {
            completion_id: completion.unwrap_or(handle.id),
            specification_digest: admission.specification_digest,
            input_revision: admission.input_revision,
            configuration_revision,
            artifacts: artifacts?,
            terminal_status: Some(current),
        })
    }

    async fn watch(
        &self,
        headers: HeaderMap,
        request: WatchRequest,
    ) -> Result<EventStream, Failure> {
        let (caller, handle, _) = self.owned(&headers, Action::Watch, &request.run_id).await?;
        let mut after = request.after_sequence;
        let mut batch = self.store.events(&caller, &handle, after).await?;
        let service = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            loop {
                let empty = batch.is_empty();
                for event in batch {
                    after = event.sequence;
                    yield event;
                }
                if empty {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                let (caller, handle, _) = service.owned(&headers, Action::Watch, &request.run_id).await?;
                batch = service.store.events(&caller, &handle, after).await?;
            }
        }))
    }
}

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

/// Maximum size of an immutable specification body, in bytes.
pub const MAX_SPECIFICATION_BYTES: usize = 1024 * 1024;

const MAX_SUBMIT_ENVELOPE_BYTES: usize = 2 * 1024 * 1024;

/// Lowercase hexadecimal SHA-256 of the media type, one zero byte, and the exact body.
pub fn specification_digest(specification: &Specification) -> String {
    let mut hash = Sha256::new();
    hash.update(specification.media_type.as_bytes());
    hash.update([0]);
    hash.update(&specification.body);
    format!("{:x}", hash.finalize())
}

fn valid_media_type(media_type: &str) -> bool {
    fn valid_name(name: &str) -> bool {
        name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit())
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"!#$&^_.+-".contains(&byte)
            })
    }

    media_type.len() <= 127
        && media_type
            .split_once('/')
            .is_some_and(|(kind, subtype)| valid_name(kind) && valid_name(subtype))
}
