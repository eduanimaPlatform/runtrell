// SPDX-License-Identifier: Apache-2.0
use crate::*;
use sqlx::postgres::PgListener;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until},
};

/// Safe boundary reached by the host after committing any checkpoint and
/// workspace changes and finishing or reconcilably recording external work.
pub struct WorkerYield {
    pub reason: String,
    pub ready_at: u64,
}

pub use runtrell::preparation::{
    MemoryBudget as WorkerResources, MemoryRequestTooLarge, MemoryReservation,
};

/// Host-selected bounds for one worker sharing a store with other processes.
pub struct WorkerLimits {
    /// Maximum concurrently claimed Runs, including those waiting on I/O.
    pub runs: NonZeroUsize,
    /// Maximum simultaneous synchronous memory stages across those Runs.
    /// The maximum accepted value is `tokio::sync::Semaphore::MAX_PERMITS`.
    pub memory_stages: NonZeroUsize,
    /// Total bytes available to explicit memory reservations in this worker.
    /// Limited to the smaller of `u32::MAX` and `Semaphore::MAX_PERMITS`.
    pub memory_budget_bytes: NonZeroUsize,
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
    let resources = WorkerResources::new(limits.memory_stages, limits.memory_budget_bytes)?;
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
            // The store settles expired bodies under the admission fence.
            Err(outcome)
        }
        outcome = handler.advance(claim.clone(), resources, stop) => Ok(outcome),
    };
    let yielded = match yielded {
        Ok(Err(Error::StorageByteLimit)) => {
            let now = clock.now();
            control
                .terminate(&claim, Terminal::StorageByteLimit, now)
                .await?;
            WorkerYield {
                reason: "storage byte limit".into(),
                ready_at: now,
            }
        }
        Ok(outcome) => outcome?,
        Err(outcome) => return outcome,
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
            _ = clock.wait_until(claim.lease_until) => {
                let now = clock.now();
                // The confirmed lease has elapsed. Allow a bounded read for a
                // concurrent renewal, without holding a handler during a storage outage.
                let run = tokio::time::timeout(heartbeat, control.check(&claim, now, false))
                    .await.map_err(|_| Error::OwnershipLost)??;
                claim = run.owner.ok_or(Error::OwnershipLost)?;
                continue;
            },
            result = async {
                sleep_until(next).await;
                let started = Instant::now();
                let now = clock.now();
                let result = control.renew(&claim, now, lease).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn byte_reservations_reject_oversize_and_wait_for_capacity() {
        let resources =
            WorkerResources::new(NonZeroUsize::MIN, NonZeroUsize::new(10).unwrap()).unwrap();
        assert!(matches!(
            resources
                .reserve_memory(NonZeroUsize::new(11).unwrap())
                .await,
            Err(MemoryRequestTooLarge {
                requested: 11,
                budget: 10
            })
        ));
        let reservation = resources
            .reserve_memory(NonZeroUsize::new(6).unwrap())
            .await
            .unwrap();
        let waiting = resources.reserve_memory(NonZeroUsize::new(5).unwrap());
        tokio::pin!(waiting);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                waiting.as_mut().poll(cx).is_pending()
            ))
            .await
        );
        drop(reservation);
        assert!(waiting.await.is_ok());
    }

    #[tokio::test]
    async fn cancelled_waiter_cannot_release_running_stage_bytes() {
        let resources = WorkerResources::new(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap();
        let reservation = resources.reserve_memory(NonZeroUsize::MIN).await.unwrap();
        let (started, start) = tokio::sync::oneshot::channel();
        let (finish, finished) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            reservation
                .run_blocking(move || {
                    started.send(()).unwrap();
                    finished.recv().unwrap();
                })
                .await;
        });
        start.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let waiting = resources.reserve_memory(NonZeroUsize::MIN);
        tokio::pin!(waiting);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                waiting.as_mut().poll(cx).is_pending()
            ))
            .await
        );
        finish.send(()).unwrap();
        assert!(waiting.await.is_ok());
    }
}
