// SPDX-License-Identifier: Apache-2.0
//! Byte-weighted preparation capacity shared by a worker and its tools.
use crate::{Error, Result};
use std::{num::NonZeroUsize, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Shared admission for byte-weighted inputs and blocking preparation stages.
#[derive(Clone)]
pub struct MemoryBudget {
    memory_stages: Arc<Semaphore>,
    memory_bytes: Arc<Semaphore>,
    memory_budget_bytes: usize,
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
    _bytes: Arc<OwnedSemaphorePermit>,
    stages: Arc<Semaphore>,
}

impl MemoryReservation {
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
        })
    }

    pub fn capacity_bytes(&self) -> usize {
        self.memory_budget_bytes
    }

    /// Reserve a positive byte weight before reading the input. Requests
    /// larger than the total budget fail immediately. Other requests wait
    /// in FIFO order and cancellation removes the waiter.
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
        let bytes = self
            .memory_bytes
            .clone()
            .acquire_many_owned(weight.get() as u32)
            .await
            .expect("private semaphore remains open");
        Ok(MemoryReservation {
            _bytes: Arc::new(bytes),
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
