// SPDX-License-Identifier: Apache-2.0
//! Byte-weighted preparation capacity shared by a worker and its tools.
//!
//! Hosts that keep prepared bytes in a cache can register a callback with
//! [`MemoryBudget::register_reclaimer`] to evict entries under memory pressure.
//! Reservations from the host and from Runtrell share the same callbacks and
//! FIFO admission queue.
//!
//! When a holding becomes reclaimable, check [`MemoryBudget::has_waiters`]
//! and release the holding if a reservation is waiting. Check and update the
//! holding under the same lock the registered reclaimer uses to inspect it.
//! This lets either the holder release it for a waiter that already ran the
//! callback, or the callback find it when the reservation starts waiting.
use crate::{Error, Result};
use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

type Reclaimer = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Default)]
struct Reclamation {
    callbacks: Mutex<Vec<Reclaimer>>,
    waiters: AtomicUsize,
}

struct WaitingReservation<'a>(&'a AtomicUsize);

impl<'a> WaitingReservation<'a> {
    fn new(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::Relaxed);
        Self(waiters)
    }
}

impl Drop for WaitingReservation<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Shared admission for byte-weighted inputs and blocking preparation stages.
#[derive(Clone)]
pub struct MemoryBudget {
    memory_stages: Arc<Semaphore>,
    memory_bytes: Arc<Semaphore>,
    memory_budget_bytes: usize,
    reclamation: Arc<Reclamation>,
}

impl std::fmt::Debug for MemoryBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryBudget")
            .field("memory_stages", &self.memory_stages)
            .field("memory_bytes", &self.memory_bytes)
            .field("memory_budget_bytes", &self.memory_budget_bytes)
            .finish_non_exhaustive()
    }
}

/// The requested reservation cannot fit in this worker's configured budget.
#[derive(Debug)]
pub struct MemoryRequestTooLarge {
    pub requested: usize,
    pub budget: usize,
}

impl std::fmt::Display for MemoryRequestTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "memory reservation of {} bytes exceeds worker budget of {} bytes",
            self.requested, self.budget
        )
    }
}

impl std::error::Error for MemoryRequestTooLarge {}

/// A byte reservation held while reading, preparing, and consuming input.
#[derive(Clone)]
pub struct MemoryReservation {
    bytes: Arc<OwnedSemaphorePermit>,
    stages: Arc<Semaphore>,
}

impl std::fmt::Debug for MemoryReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryReservation")
            .field("weight_bytes", &self.weight_bytes())
            .finish_non_exhaustive()
    }
}

/// Prepared bytes paired with the reservation that covers their lifetime.
pub struct PreparedBytes {
    bytes: Vec<u8>,
    reservation: MemoryReservation,
}

impl PreparedBytes {
    pub fn new(bytes: Vec<u8>, reservation: MemoryReservation) -> Self {
        Self { bytes, reservation }
    }

    pub fn reservation(&self) -> &MemoryReservation {
        &self.reservation
    }

    /// Move both the bytes and their reservation to a new owner.
    pub fn into_parts(self) -> (Vec<u8>, MemoryReservation) {
        (self.bytes, self.reservation)
    }
}

impl std::ops::Deref for PreparedBytes {
    type Target = Vec<u8>;

    fn deref(&self) -> &Self::Target {
        &self.bytes
    }
}

impl std::fmt::Debug for PreparedBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedBytes")
            .field("reservation", &self.reservation)
            .finish_non_exhaustive()
    }
}

impl MemoryReservation {
    pub fn weight_bytes(&self) -> usize {
        self.bytes.num_permits()
    }

    /// Transfer part of an exclusively held reservation to another owner
    /// without releasing or reacquiring permits. For example, retain the
    /// original's weight in a cache and release preparation scratch capacity.
    /// Returns None if there are other holders or insufficient permits.
    pub fn split_off(&mut self, weight: NonZeroUsize) -> Option<Self> {
        let bytes = Arc::get_mut(&mut self.bytes)?.split(weight.get())?;
        Some(Self {
            bytes: Arc::new(bytes),
            stages: self.stages.clone(),
        })
    }

    /// Transfer the reservation into a blocking callback. The reservation
    /// comes back with the result so the caller can keep holding it while
    /// consuming the output. Cancellation releases the reservation when
    /// the stage wait or the submitted callback ends.
    pub async fn run_blocking<T: Send + 'static>(
        self,
        stage: impl FnOnce() -> T + Send + 'static,
    ) -> (Self, T) {
        let stages = self.stages.clone();
        run_memory_stage(&stages, move || (self, stage())).await
    }
}

impl MemoryBudget {
    pub fn new(stages: NonZeroUsize, budget: NonZeroUsize) -> Result<Self> {
        if stages.get() > Semaphore::MAX_PERMITS {
            return Err(Error::Invalid("worker memory stage limit".into()));
        }
        if budget.get() > Semaphore::MAX_PERMITS.min(u32::MAX as usize) {
            return Err(Error::Invalid("worker memory byte limit".into()));
        }
        Ok(Self {
            memory_stages: Arc::new(Semaphore::new(stages.get())),
            memory_bytes: Arc::new(Semaphore::new(budget.get())),
            memory_budget_bytes: budget.get(),
            reclamation: Arc::default(),
        })
    }

    pub fn capacity_bytes(&self) -> usize {
        self.memory_budget_bytes
    }

    /// Register a callback shared by this budget and all of its clones.
    ///
    /// When a byte reservation would wait, it tries callbacks in registration
    /// order. A callback should release one holding, such as the oldest
    /// releasable cache entry. Return `true` after returning permits to this
    /// budget, or `false` when no holding can be released. The reservation
    /// checks admission after each call, retries the same callback after
    /// `true`, and moves to the next callback after `false`.
    ///
    /// Callbacks run synchronously, without a budget lock held, and may run
    /// concurrently. Keep them short and release holdings directly. Waiting for
    /// another reservation inside a callback can deadlock. The budget retains
    /// callbacks for its lifetime, so capturing a clone of this budget would
    /// create a reference cycle.
    pub fn register_reclaimer(&self, reclaimer: impl Fn() -> bool + Send + Sync + 'static) {
        self.reclamation
            .callbacks
            .lock()
            .unwrap()
            .push(Arc::new(reclaimer));
    }

    /// Whether any byte reservation is waiting for admission, including while
    /// it tries reclaimers. This is a snapshot shared by all budget clones.
    ///
    /// Reclaimable holders should use the handoff described in the
    /// [module documentation](self).
    pub fn has_waiters(&self) -> bool {
        self.reclamation.waiters.load(Ordering::Relaxed) != 0
    }

    /// Whether the reservation was issued by this budget or one of its clones.
    pub fn owns(&self, reservation: &MemoryReservation) -> bool {
        Arc::ptr_eq(&self.memory_bytes, reservation.bytes.semaphore())
    }

    pub(crate) fn check_reservation(
        &self,
        reservation: &MemoryReservation,
        weight: usize,
    ) -> Result<()> {
        if !self.owns(reservation) {
            return Err(Error::Invalid("PREPARATION_BUDGET_MISMATCH".into()));
        }
        if reservation.weight_bytes() < weight {
            return Err(Error::RequestByteLimit);
        }
        Ok(())
    }

    pub(crate) async fn reserve_bytes(&self, weight: usize) -> Result<MemoryReservation> {
        self.reserve_memory(NonZeroUsize::new(weight).unwrap_or(NonZeroUsize::MIN))
            .await
            .map_err(|_| Error::RequestByteLimit)
    }

    /// Reserve a positive byte weight before reading the input. Requests
    /// larger than the total budget fail immediately. Requests that would
    /// wait first try the registered reclaimers. Admission remains FIFO and
    /// cancellation removes the waiter.
    pub async fn reserve_memory(
        &self,
        weight: NonZeroUsize,
    ) -> std::result::Result<MemoryReservation, MemoryRequestTooLarge> {
        if weight.get() > self.memory_budget_bytes {
            return Err(MemoryRequestTooLarge {
                requested: weight.get(),
                budget: self.memory_budget_bytes,
            });
        }
        let mut acquire = std::pin::pin!(
            self.memory_bytes
                .clone()
                .acquire_many_owned(weight.get() as u32)
        );
        let bytes = 'admit: {
            // Keep the same place in the semaphore queue across callbacks.
            // Poll without the cooperative task limit so a scheduler yield
            // cannot be mistaken for memory pressure.
            if let Poll::Ready(result) =
                futures_util::poll!(tokio::task::unconstrained(acquire.as_mut()))
            {
                break 'admit result;
            }
            // Publish the waiter before callbacks inspect their holdings.
            let _waiting = WaitingReservation::new(&self.reclamation.waiters);
            let reclaimers = self.reclamation.callbacks.lock().unwrap().clone();
            for reclaim in reclaimers {
                loop {
                    let released = reclaim();
                    if let Poll::Ready(result) =
                        futures_util::poll!(tokio::task::unconstrained(acquire.as_mut()))
                    {
                        break 'admit result;
                    }
                    if !released {
                        break;
                    }
                }
            }
            tokio::task::unconstrained(acquire).await
        }
        .expect("private semaphore remains open");
        tokio::task::consume_budget().await;
        Ok(MemoryReservation {
            bytes: Arc::new(bytes),
            stages: self.memory_stages.clone(),
        })
    }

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
        run_memory_stage(&self.memory_stages, stage).await
    }
}

impl Default for MemoryBudget {
    fn default() -> Self {
        default_budget().clone()
    }
}

async fn run_memory_stage<T: Send + 'static>(
    stages: &Arc<Semaphore>,
    stage: impl FnOnce() -> T + Send + 'static,
) -> T {
    let permit = stages
        .clone()
        .acquire_owned()
        .await
        .expect("private semaphore remains open");
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        stage()
    })
    .await
    .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

pub(crate) fn default_budget() -> &'static MemoryBudget {
    static DEFAULT: std::sync::OnceLock<MemoryBudget> = std::sync::OnceLock::new();
    DEFAULT.get_or_init(|| {
        MemoryBudget::new(
            NonZeroUsize::MIN,
            NonZeroUsize::new(256 * 1024 * 1024).unwrap(),
        )
        .expect("valid default preparation budget")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[tokio::test]
    async fn a_waiter_is_admitted_when_a_holding_becomes_reclaimable() {
        let one = NonZeroUsize::MIN;
        let budget = MemoryBudget::new(one, one).unwrap();
        let mut in_use = budget.reserve_memory(one).await.unwrap();
        let cached = Arc::new(Mutex::new(None));
        budget.register_reclaimer({
            let cached = cached.clone();
            move || cached.lock().unwrap().take().is_some()
        });

        let mut waiter = std::pin::pin!(budget.reserve_memory(one));
        assert!(futures_util::poll!(&mut waiter).is_pending());

        let holder_budget = budget.clone();
        tokio::spawn(async move {
            let mut cached = cached.lock().unwrap();
            let reclaimable = in_use.split_off(one).unwrap();
            if !holder_budget.has_waiters() {
                *cached = Some(reclaimable);
            }
        })
        .await
        .unwrap();

        assert!(matches!(
            futures_util::poll!(&mut waiter),
            Poll::Ready(Ok(_))
        ));
        assert!(!budget.has_waiters());
    }

    #[tokio::test]
    async fn cancelling_waiters_updates_the_shared_count() {
        let one = NonZeroUsize::MIN;
        let budget = MemoryBudget::new(one, one).unwrap();
        let held = budget.reserve_memory(one).await.unwrap();
        let clone = budget.clone();
        assert!(!clone.has_waiters());

        let mut first = Box::pin(budget.reserve_memory(one));
        let mut second = Box::pin(budget.reserve_memory(one));
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(futures_util::poll!(&mut second).is_pending());
        assert!(clone.has_waiters());
        drop(first);
        assert!(clone.has_waiters());
        drop(second);
        assert!(!clone.has_waiters());
        drop(held);
    }

    #[tokio::test]
    async fn reclamation_preserves_fifo_for_different_weights() {
        let one = NonZeroUsize::MIN;
        let two = NonZeroUsize::new(2).unwrap();
        let budget = MemoryBudget::new(one, NonZeroUsize::new(3).unwrap()).unwrap();
        let in_use = budget.reserve_memory(one).await.unwrap();
        let cached = Mutex::new(Some(budget.reserve_memory(two).await.unwrap()));
        let cache_releasable = Arc::new(AtomicBool::new(false));
        budget.register_reclaimer({
            let cache_releasable = cache_releasable.clone();
            move || {
                cache_releasable.load(Ordering::Relaxed) && cached.lock().unwrap().take().is_some()
            }
        });

        let mut first = std::pin::pin!(budget.reserve_memory(two));
        assert!(futures_util::poll!(&mut first).is_pending());
        cache_releasable.store(true, Ordering::Relaxed);
        let mut second = std::pin::pin!(budget.reserve_memory(one));
        assert!(futures_util::poll!(&mut second).is_pending());
        let std::task::Poll::Ready(Ok(first)) = futures_util::poll!(&mut first) else {
            panic!("the earlier request should receive the reclaimed capacity");
        };
        drop(first);
        assert!(matches!(
            futures_util::poll!(&mut second),
            Poll::Ready(Ok(_))
        ));
        drop(in_use);
    }

    #[tokio::test]
    async fn unsuccessful_reclamation_falls_back_to_waiting() {
        let one = NonZeroUsize::MIN;
        let budget = MemoryBudget::new(one, one).unwrap();
        let held = budget.reserve_memory(one).await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        budget.register_reclaimer({
            let calls = calls.clone();
            move || {
                calls.fetch_add(1, Ordering::Relaxed);
                false
            }
        });

        let mut waiter = std::pin::pin!(budget.reserve_memory(one));
        assert!(futures_util::poll!(&mut waiter).is_pending());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(futures_util::poll!(&mut waiter).is_pending());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(held);
        assert!(matches!(
            futures_util::poll!(&mut waiter),
            Poll::Ready(Ok(_))
        ));
    }

    #[tokio::test]
    async fn scheduler_yield_does_not_trigger_reclamation() {
        tokio::spawn(async {
            let one = NonZeroUsize::MIN;
            let budget = MemoryBudget::new(one, one).unwrap();
            budget.register_reclaimer(|| panic!("the byte budget is available"));

            while tokio::task::coop::has_budget_remaining() {
                tokio::task::consume_budget().await;
            }
            let mut reservation = std::pin::pin!(budget.reserve_memory(one));
            assert!(futures_util::poll!(&mut reservation).is_pending());
            assert!(!budget.has_waiters());
            assert_eq!(reservation.await.unwrap().weight_bytes(), 1);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reclaims_one_holding_at_a_time_and_stops_when_the_request_fits() {
        let one = NonZeroUsize::MIN;
        let budget = MemoryBudget::new(one, NonZeroUsize::new(3).unwrap()).unwrap();
        let mut reservations = std::collections::VecDeque::new();
        for _ in 0..3 {
            reservations.push_back(budget.reserve_memory(one).await.unwrap());
        }
        let reservations = Arc::new(Mutex::new(reservations));
        budget.register_reclaimer(|| false);
        budget.register_reclaimer({
            let reservations = reservations.clone();
            move || reservations.lock().unwrap().pop_front().is_some()
        });
        budget.register_reclaimer(|| panic!("later callback should not be needed"));

        let two = NonZeroUsize::new(2).unwrap();
        let mut waiter = std::pin::pin!(budget.reserve_memory(two));
        let Poll::Ready(Ok(reclaimed)) = futures_util::poll!(&mut waiter) else {
            panic!("dropping same-budget reservations should admit the request immediately");
        };
        assert_eq!(reclaimed.weight_bytes(), 2);
        assert_eq!(reservations.lock().unwrap().len(), 1);
    }
}
