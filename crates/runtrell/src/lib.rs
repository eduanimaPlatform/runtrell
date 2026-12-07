// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]
#![allow(async_fn_in_trait)]
//! Host-independent execution contracts. In-memory adapters are not durable storage.
pub mod a2a;
pub mod acp;
mod api;
mod approval;
pub mod dap;
pub mod mcp;
mod observation;
pub use api::*;
pub use approval::*;
pub use observation::*;
mod owner;
pub use owner::*;
mod erasure;
mod phase;
mod transcript;
pub use erasure::RunPayloadStore;
pub use phase::{
    PhaseConfig, PhaseInput, PhaseSeal, PhaseState, check_completion_operations,
    phase_child_admissions_pending, retire_phase_operations,
};
mod driver;
pub mod memory;
pub mod preparation;
pub use driver::Runtime;
pub mod schema;
pub use schema::{schema_diagnostics, validate_schema};
pub mod data;
pub use data::{
    ArtifactRef, ArtifactSpec, ArtifactStore, FileVersion, Namespace, WorkspaceSnapshot,
    WorkspaceStore,
};
pub mod execution;
pub mod file_tools;
pub use execution::{ExecutionBackend, ExecutionLimits, ExecutionRef};

pub mod budget;
pub mod models;
pub use budget::{
    AccountPolicy, OPERATOR_ACTION_WAIT, ReservationPolicy, SchedulingPolicy, SettlementRecord,
    SettlementRecovery,
};

pub mod assembly;

pub mod attachments;
pub mod document_view;
pub mod images;
pub mod standard_tools;
pub use images::PreparedModelRequest;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_outcomes;
