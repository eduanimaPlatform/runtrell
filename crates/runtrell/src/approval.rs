// SPDX-License-Identifier: Apache-2.0
use crate::{Claim, Error, Operation, OperationState, Result, RunHandle, RunRecord, digest};
use serde::{Deserialize, Serialize};

/// A position in the host's reviewer chain. Names identify host-configured routes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRoute {
    pub name: String,
    pub timeout_ms: u64,
    pub escalate_on_timeout: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    AllowOnce,
    Deny,
    Escalate { reason: String },
    Expired,
    Disconnected,
    Cancelled,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub run: RunHandle,
    pub operation: String,
    pub target: String,
    pub input_digest: String,
    pub principal: String,
    pub catalog_revision: String,
    pub generation: u64,
    /// Number of previous sends recorded for the operation.
    pub send_count: u32,
    pub route: ApprovalRoute,
    pub route_index: usize,
    pub has_next: bool,
    pub deadline: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalEntry {
    pub request: ApprovalRequest,
    pub decision: Option<ApprovalDecision>,
    pub invalidated: bool,
}

/// Fenced ledger mutation. The index and request ID prevent duplicate or stale answers.
#[derive(Clone, Debug)]
pub enum ApprovalUpdate {
    Request {
        index: usize,
        request: Box<ApprovalRequest>,
    },
    Resolve {
        id: String,
        decision: ApprovalDecision,
    },
    Invalidate {
        id: String,
    },
}

pub(crate) fn catalog_revision(run: &RunRecord, op: &Operation) -> String {
    op.request
        .scope
        .clone()
        .unwrap_or_else(|| run.spec.config_version.clone())
}

impl Operation {
    #[doc(hidden)]
    pub fn update_approval(
        &mut self,
        run: &RunRecord,
        claim: &Claim,
        update: ApprovalUpdate,
        now: u64,
    ) -> Result<()> {
        if self.run != claim.run
            || self.retired
            || self.settled
            || self.state != OperationState::Intent
        {
            return Err(Error::Conflict);
        }
        match update {
            ApprovalUpdate::Request { index, request } => {
                if index != self.approvals.len()
                    || request.run != claim.run
                    || request.generation != claim.generation
                    || request.send_count != self.send_count
                    || request.operation != self.id
                    || request.target != self.request.target
                    || request.principal != run.spec.principal
                    || request.input_digest != digest(&self.request.input)
                    || request.catalog_revision != catalog_revision(run, self)
                    || now >= request.deadline
                    || run
                        .spec
                        .deadline
                        .is_some_and(|deadline| request.deadline > deadline)
                {
                    return Err(Error::Conflict);
                }
                let mut route_index = 0;
                let rejected = self.approval_rejected();
                if let Some(previous) = self.approvals.last_mut()
                    && previous.request.send_count == self.send_count
                {
                    if previous.request.generation != claim.generation
                        || previous.decision == Some(ApprovalDecision::Superseded)
                    {
                        if rejected {
                            return Err(Error::Conflict);
                        }
                        if previous.decision.is_none() {
                            previous.decision = Some(if now >= previous.request.deadline {
                                ApprovalDecision::Expired
                            } else {
                                ApprovalDecision::Superseded
                            });
                        } else if previous.decision == Some(ApprovalDecision::AllowOnce) {
                            previous.invalidated = true;
                        }
                    } else {
                        let forward =
                            matches!(previous.decision, Some(ApprovalDecision::Escalate { .. }))
                                || previous.decision == Some(ApprovalDecision::Expired)
                                    && previous.request.route.escalate_on_timeout;
                        if forward && previous.request.has_next {
                            route_index = previous
                                .request
                                .route_index
                                .checked_add(1)
                                .ok_or(Error::Conflict)?;
                        } else {
                            return Err(Error::Conflict);
                        }
                    }
                }
                if request.route_index != route_index {
                    return Err(Error::Conflict);
                }
                self.approvals.push(ApprovalEntry {
                    request: *request,
                    decision: None,
                    invalidated: false,
                });
            }
            ApprovalUpdate::Resolve { id, decision } => {
                let entry = self.approvals.last_mut().ok_or(Error::Conflict)?;
                if entry.request.id != id
                    || entry.request.generation != claim.generation
                    || entry.request.send_count != self.send_count
                {
                    return Err(Error::Conflict);
                }
                if entry.decision == Some(ApprovalDecision::Cancelled) && run.cancel.is_some() {
                    return Ok(());
                }
                if entry.decision.is_some() {
                    return Err(Error::Conflict);
                }
                entry.decision = Some(if run.cancel.is_some() {
                    ApprovalDecision::Cancelled
                } else if now >= entry.request.deadline {
                    ApprovalDecision::Expired
                } else {
                    decision
                });
            }
            ApprovalUpdate::Invalidate { id } => {
                let entry = self.approvals.last_mut().ok_or(Error::Conflict)?;
                if entry.request.id != id
                    || entry.request.generation != claim.generation
                    || entry.request.send_count != self.send_count
                    || entry.decision != Some(ApprovalDecision::AllowOnce)
                {
                    return Err(Error::Conflict);
                }
                entry.invalidated = true;
            }
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn validate_approval_send(
        &self,
        claim: &Claim,
        approval: Option<&str>,
        now: u64,
    ) -> Result<()> {
        match (self.approvals.last(), approval) {
            (None, None) => Ok(()),
            (Some(entry), Some(id))
                if entry.request.id == id
                    && entry.request.generation == claim.generation
                    && entry.request.send_count == self.send_count
                    && entry.decision == Some(ApprovalDecision::AllowOnce)
                    && !entry.invalidated
                    && now < entry.request.deadline =>
            {
                Ok(())
            }
            _ => Err(Error::PermissionDenied),
        }
    }

    #[doc(hidden)]
    pub fn approval_rejected(&self) -> bool {
        self.approvals.last().is_some_and(|entry| {
            if entry.request.send_count != self.send_count {
                return false;
            }
            if entry.invalidated {
                return true;
            }
            match entry.decision {
                Some(
                    ApprovalDecision::Deny
                    | ApprovalDecision::Disconnected
                    | ApprovalDecision::Cancelled,
                ) => true,
                Some(ApprovalDecision::Escalate { .. }) => !entry.request.has_next,
                Some(ApprovalDecision::Expired) => {
                    !entry.request.has_next || !entry.request.route.escalate_on_timeout
                }
                _ => false,
            }
        })
    }

    /// Resolve an outstanding approval when its attempt closes before dispatch.
    #[doc(hidden)]
    pub fn close_unsent_approval(&mut self, now: u64) {
        if let Some(entry) = self.approvals.last_mut()
            && entry.request.send_count == self.send_count
            && entry.decision.is_none()
            && now >= entry.request.deadline
        {
            entry.decision = Some(ApprovalDecision::Expired);
        }
        self.cancel_pending_approval();
    }

    #[doc(hidden)]
    pub fn cancel_pending_approval(&mut self) {
        if let Some(entry) = self.approvals.last_mut()
            && entry.request.send_count == self.send_count
        {
            if entry.decision.is_none() {
                entry.decision = Some(ApprovalDecision::Cancelled);
            } else if entry.decision == Some(ApprovalDecision::AllowOnce) {
                entry.invalidated = true;
            }
        }
    }
}
