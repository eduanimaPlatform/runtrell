// SPDX-License-Identifier: Apache-2.0
use crate::*;
use sqlx::postgres::PgListener;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until},
};

/// Safe boundary reached by the host after committing any checkpoint and
/// workspace changes and finishing or reconcilably recording external work.
pub struct WorkerYield {
    pub reason: String,
    pub ready_at: u64,
}

/// Resources shared by all handlers in one worker process.
#[derive(Clone)]
pub struct WorkerResources {
    memory_stages: Arc<Semaphore>,
}

impl WorkerResources {
    /// Run one synchronous, memory-intensive stage on the blocking pool.
    ///
    /// Move owned input into the callback. Read external inputs before calling
    /// this method and await provider or owner I/O after it returns. Keep the
    /// callback free of external side effects. Waiting for a permit is
    /// cancellable. Once submitted, the callback owns its permit and may finish
    /// after its awaiting handler is cancelled. The permit is released before
    /// the result can be used, including if the result is a future.
    pub async fn with_memory_stage<T: Send + 'static>(
        &self,
        stage: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let permit = self
            .memory_stages
            .clone()
            .acquire_many_owned(1)
            .await
            .expect("private semaphore remains open");
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            stage()
        })
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
    }
}

/// Host-selected bounds for one worker sharing a store with other processes.
pub struct WorkerLimits {
    /// Maximum concurrently claimed Runs, including those waiting on I/O.
    pub runs: NonZeroUsize,
    /// Maximum simultaneous synchronous memory stages across those Runs.
    /// The maximum accepted value is `tokio::sync::Semaphore::MAX_PERMITS`.
    pub memory_stages: NonZeroUsize,
    /// Interval for rescanning even when there is no wake signal.
    pub poll: Duration,
    /// Generation-checked lease duration in milliseconds (at least three).
    pub lease_ms: u64,
    /// Time allowed for active handlers to reach a safe handoff during shutdown.
    pub drain: Duration,
}

pub trait RunHandler: Send + Sync + 'static {
    /// Reopen durable state and reauthorize before execution. Reconcile ambiguous
    /// operations before any replay. Observe stop and return at a safe boundary.
    fn advance(
        &self,
        claim: Claim,
        resources: WorkerResources,
        stop: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<WorkerYield>> + Send;
}

/// Dispatch registered Runs until the supplied stop signal is set or closed.
/// Use a dedicated, bounded pool for `control` so handler SQL cannot starve
/// lease renewal and handoff. Handlers use their own bounded pool.
/// Each worker also uses one dedicated PostgreSQL connection for notifications.
/// The rescan interval recovers from lost notifications and listener outages.
/// Transient claim errors are retried on the next scan. Permanent storage
/// failures in acquisition or advancement stop the worker and reach the caller.
pub async fn run_worker(
    control: PgStore,
    worker: &str,
    limits: WorkerLimits,
    clock: Arc<impl Clock + 'static>,
    handler: Arc<impl RunHandler>,
    wake: &Notify,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    if worker.is_empty() || limits.poll.is_zero() || limits.lease_ms < 3 {
        return Err(Error::Invalid("worker settings".into()));
    }
    if limits.memory_stages.get() > Semaphore::MAX_PERMITS {
        return Err(Error::Invalid("worker memory stage limit".into()));
    }
    let resources = WorkerResources {
        memory_stages: Arc::new(Semaphore::new(limits.memory_stages.get())),
    };
    let service_ready = Arc::new(Notify::new());
    let mut listener = JoinSet::new();
    listener.spawn(listen_for_service_ready(
        control.clone(),
        service_ready.clone(),
        limits.poll,
    ));
    let mut runs = JoinSet::new();
    while !stopped(&stop) {
        if runs.len() < limits.runs.get() {
            let claim =
                control.claim_next_while(worker, clock.now(), limits.lease_ms, || !stopped(&stop));
            tokio::pin!(claim);
            let outcome = loop {
                tokio::select! {
                    biased;
                    joined = runs.join_next(), if !runs.is_empty() => observe_join(joined)?,
                    outcome = &mut claim => break outcome,
                }
            };
            match outcome {
                Ok(Some(claim)) => {
                    let (control, clock, handler) =
                        (control.clone(), clock.clone(), handler.clone());
                    let (resources, stop) = (resources.clone(), stop.clone());
                    let lease = limits.lease_ms;
                    runs.spawn(advance(
                        control, clock, handler, claim, resources, stop, lease,
                    ));
                    continue;
                }
                Ok(None) => {}
                Err(error @ Error::TransientStorage) => {
                    tracing::warn!(%error, "Service claim failed")
                }
                Err(error) => return Err(error),
            }
        }
        tokio::select! {
            biased;
            _ = stop.changed() => {},
            joined = runs.join_next(), if !runs.is_empty() => observe_join(joined)?,
            _ = wake.notified() => {},
            _ = service_ready.notified() => {},
            _ = sleep(limits.poll) => {},
        }
    }

    let deadline = Instant::now() + limits.drain;
    while !runs.is_empty() {
        tokio::select! {
            biased;
            joined = runs.join_next() => observe_join(joined)?,
            _ = sleep_until(deadline) => {
                runs.shutdown().await;
                return Err(Error::Pending("worker drain expired".into()));
            }
        }
    }
    Ok(())
}

async fn listen_for_service_ready(control: PgStore, ready: Arc<Notify>, retry: Duration) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with((*control.pool.connect_options()).clone());
    loop {
        if let Ok(mut listener) = PgListener::connect_with(&pool).await
            && listener
                .listen(crate::service::SERVICE_READY_CHANNEL)
                .await
                .is_ok()
        {
            // Close the gap before LISTEN (including after reconnection).
            ready.notify_one();
            while let Ok(Some(message)) = listener.try_recv().await {
                if message.payload() == control.schema {
                    ready.notify_one();
                }
            }
        }
        sleep(retry).await;
    }
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn observe_join(
    joined: Option<std::result::Result<Result<()>, tokio::task::JoinError>>,
) -> Result<()> {
    match joined {
        Some(Ok(Err(Error::Storage))) => return Err(Error::Storage),
        Some(Ok(Err(error))) => tracing::warn!(%error, "Run advancement ended"),
        Some(Err(error)) => tracing::warn!(%error, "Run handler task ended"),
        _ => {}
    }
    Ok(())
}

async fn advance(
    control: PgStore,
    clock: Arc<impl Clock + 'static>,
    handler: Arc<impl RunHandler>,
    claim: Claim,
    resources: WorkerResources,
    stop: watch::Receiver<bool>,
    lease: u64,
) -> Result<()> {
    if stopped(&stop) {
        let now = clock.now();
        return control.handoff(&claim, "shutdown", now, now).await;
    }
    let yielded = tokio::select! {
        biased;
        outcome = renew_until_released(&control, claim.clone(), clock.as_ref(), lease) => {
            return outcome;
        }
        outcome = handler.advance(claim.clone(), resources, stop) => outcome?,
    };
    match control
        .handoff(&claim, &yielded.reason, yielded.ready_at, clock.now())
        .await
    {
        Err(Error::OwnershipLost) => Ok(()),
        result => result,
    }
}

async fn renew_until_released(
    control: &PgStore,
    mut claim: Claim,
    clock: &impl Clock,
    lease: u64,
) -> Result<()> {
    let heartbeat = Duration::from_millis(lease / 3);
    let backoff = heartbeat.min(Duration::from_millis(25));
    let mut next = Instant::now() + heartbeat;
    loop {
        let (started, outcome) = tokio::select! {
            biased;
            _ = clock.wait_until(claim.lease_until) => return Err(Error::OwnershipLost),
            result = async {
                sleep_until(next).await;
                let started = Instant::now();
                let now = clock.now();
                let result = if now < claim.lease_until {
                    control.renew(&claim, now, lease).await
                } else {
                    Err(Error::OwnershipLost)
                };
                (started, result)
            } => result,
        };
        match outcome {
            Ok(RenewOutcome::Renewed(renewed)) => {
                claim = renewed;
                next = started + heartbeat;
            }
            Ok(RenewOutcome::Released) => return Ok(()),
            Err(Error::TransientStorage) => next = Instant::now() + backoff,
            Err(error) => return Err(error),
        }
    }
}
