// SPDX-License-Identifier: Apache-2.0
use crate::*;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore, oneshot, watch},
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
    /// Move the permit into the stage itself if it can outlive the handler.
    pub async fn memory_stage(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.memory_stages
            .clone()
            .acquire_owned()
            .await
            .expect("private semaphore remains open")
    }
}

/// Bounds for a worker sharing a store with other processes.
pub struct WorkerLimits {
    pub runs: NonZeroUsize,
    pub memory_stages: NonZeroUsize,
    pub poll: Duration,
    pub lease_ms: u64,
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
    let resources = WorkerResources {
        memory_stages: Arc::new(Semaphore::new(limits.memory_stages.get())),
    };
    let mut runs = JoinSet::new();
    while !stopped(&stop) {
        if runs.len() < limits.runs.get() {
            match control
                .claim_next_while(worker, clock.now(), limits.lease_ms, || !stopped(&stop))
                .await
            {
                Ok(Some(claim)) => {
                    let (control, clock, handler) =
                        (control.clone(), clock.clone(), handler.clone());
                    let (resources, stop) = (resources.clone(), stop.clone());
                    let lease = limits.lease_ms;
                    runs.spawn(async move {
                        if let Err(error) =
                            advance(control, clock, handler, claim, resources, stop, lease).await
                        {
                            tracing::warn!(%error, "Run advancement ended");
                        }
                    });
                    continue;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "Service claim failed"),
            }
        }
        tokio::select! {
            biased;
            _ = stop.changed() => {},
            joined = runs.join_next(), if !runs.is_empty() => observe_join(joined),
            _ = wake.notified() => {},
            _ = sleep(limits.poll) => {},
        }
    }

    let deadline = Instant::now() + limits.drain;
    while !runs.is_empty() {
        tokio::select! {
            biased;
            joined = runs.join_next() => observe_join(joined),
            _ = sleep_until(deadline) => {
                runs.shutdown().await;
                return Err(Error::Pending("worker drain expired".into()));
            }
        }
    }
    Ok(())
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn observe_join(joined: Option<std::result::Result<(), tokio::task::JoinError>>) {
    if let Some(Err(error)) = joined {
        tracing::warn!(%error, "Run handler task ended");
    }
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
    let execution = handler.advance(claim.clone(), resources, stop);
    tokio::pin!(execution);
    let (stop_renewing, renewal_stop) = oneshot::channel();
    let mut renewal = tokio::spawn(renew_until_released(
        control.clone(),
        claim.clone(),
        clock.clone(),
        lease,
        renewal_stop,
    ));
    tokio::select! {
        biased;
        outcome = &mut execution => {
            let _ = stop_renewing.send(());
            renewal.await.map_err(|_| Error::Storage)??;
            let yielded = outcome?;
            match control.handoff(&claim, &yielded.reason, yielded.ready_at, clock.now()).await {
                Err(Error::OwnershipLost) => Ok(()),
                result => result,
            }
        }
        outcome = &mut renewal => outcome.map_err(|_| Error::Storage)?,
    }
}

async fn renew_until_released(
    control: PgStore,
    claim: Claim,
    clock: Arc<impl Clock>,
    lease: u64,
    mut stop: oneshot::Receiver<()>,
) -> Result<()> {
    let renewal = Duration::from_millis(lease / 3);
    let mut heartbeat = tokio::time::interval_at(Instant::now() + renewal, renewal);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => return Ok(()),
            _ = heartbeat.tick() => {}
        }
        if control.renew(&claim, clock.now(), lease).await? == RenewOutcome::Released {
            return Ok(());
        }
    }
}
