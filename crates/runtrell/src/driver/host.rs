// SPDX-License-Identifier: Apache-2.0
use super::*;

const MISSING_REVIEWER: &str = "runtime:missing-reviewer";

pub(super) enum Review {
    NotRequired,
    Allowed(String),
    Rejected,
}

impl<
    S: ControlStore,
    M: ModelPort,
    T: Tool,
    P: Policy,
    C: Clock,
    V: Validator + 'static,
    F: Finalizer + 'static,
> Runtime<S, M, T, P, C, V, F>
{
    pub(super) async fn debug_checkpoint(
        &self,
        claim: &Claim,
        run: &RunRecord,
        phase: Option<usize>,
    ) -> Result<()> {
        let Some(debugger) = self
            .policy
            .debugger()
            .filter(|debugger| debugger.matches(run))
        else {
            return Ok(());
        };
        let events =
            bx(|| observation::committed_observations(self.store.as_ref(), &run.handle)).await?;
        let (mut result, stop_ended) = tokio::select! {
            biased;
            error = self.review_fence(claim) => (Err(error), false),
            result = debugger.checkpoint(phase, &events) => {
                let stop_ended = result == Err(Error::Closed);
                (result, stop_ended)
            }
        };
        if result.is_ok() {
            result = bx(|| self.store.check(claim, self.clock.now(), true))
                .await
                .map(|_| ());
        }
        if let Err(error) = result {
            debugger.close();
            if stop_ended
                || error == Error::Closed
                    && bx(|| self.store.get(&claim.run)).await?.cancel.is_some()
            {
                // The tool may already have an unsent intent and a reservation.
                // Use the driver's cancellation and reconciliation path.
                bx(|| self.cancel(claim, "DAP stop ended")).await?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn observe_dispatch(&self, op: &Operation) {
        if let Some(observer) = self.policy.observations() {
            observer.observe(&observation::dispatched(op, op.send_count + 1));
        }
    }

    pub(super) fn observe_start(&self, run: &RunHandle) {
        if let Some(observer) = self.policy.observations() {
            for event in observation::started(run) {
                observer.observe(&event);
            }
        }
    }

    pub(super) async fn observe_run(&self, run: &RunRecord) {
        if let Some(observer) = self.policy.observations() {
            self.observe_start(&run.handle);
            if let Ok(operations) = bx(|| self.store.list_operations(&run.handle)).await {
                for event in operations.iter().flat_map(observation::item) {
                    observer.observe(&event);
                }
            }
            for event in observation::finished(run) {
                observer.observe(&event);
            }
        }
    }

    pub(super) async fn observe_operation(&self, op: &Operation) {
        if let Some(observer) = self.policy.observations()
            && let Ok(Some(current)) = bx(|| self.store.operation(&op.run, &op.request.key)).await
            && current.id == op.id
        {
            for event in observation::item(&current) {
                observer.observe(&event);
            }
        }
    }

    /// The fenced ledger admits one reviewer per route for a send.
    pub(super) async fn approve(
        &self,
        claim: &Claim,
        run: &RunRecord,
        op: &Operation,
        permission: &str,
    ) -> Result<Review> {
        let mut routes = self.policy.approval_routes(run, op, permission);
        let missing_reviewer = routes.is_empty()
            && op
                .approvals
                .last()
                .is_none_or(|entry| entry.request.route.name == MISSING_REVIEWER)
            && self.tools.iter().any(|tool| {
                tool.operation_kind() == op.request.kind
                    && tool.descriptor().name == op.request.target
                    && tool.requires_approval()
            });
        if missing_reviewer {
            // Record the fail-closed decision so the normal rejection
            // transaction can settle the unsent intent and release its reserve.
            routes.push(ApprovalRoute {
                name: MISSING_REVIEWER.into(),
                timeout_ms: 30_000,
                escalate_on_timeout: false,
            });
        }
        if routes.is_empty() {
            return Ok(if op.approvals.is_empty() {
                Review::NotRequired
            } else {
                Review::Rejected
            });
        }
        if routes
            .iter()
            .any(|route| route.name.is_empty() || route.timeout_ms == 0)
        {
            return Err(Error::Invalid("approval reviewer route".into()));
        }
        let mut index = op.approvals.len();
        let mut route_index = 0;
        if let Some(previous) = op.approvals.last()
            && previous.request.send_count == op.send_count
        {
            if op.approval_rejected() {
                return Ok(Review::Rejected);
            }
            if previous.request.generation == claim.generation {
                let decision = match previous.decision.clone() {
                    None if self.clock.now() >= previous.request.deadline => {
                        self.resolve_review(
                            claim,
                            op,
                            previous.request.id.clone(),
                            ApprovalDecision::Expired,
                        )
                        .await?
                    }
                    Some(ApprovalDecision::AllowOnce)
                        if self.clock.now() >= previous.request.deadline =>
                    {
                        self.invalidate_review(claim, op, &previous.request.id)
                            .await?;
                        return Ok(Review::Rejected);
                    }
                    Some(decision) => decision,
                    None if previous.request.route.name == MISSING_REVIEWER => {
                        self.resolve_review(
                            claim,
                            op,
                            previous.request.id.clone(),
                            ApprovalDecision::Deny,
                        )
                        .await?
                    }
                    None => return Err(Error::Pending("operation approval".into())),
                };
                match decision {
                    ApprovalDecision::Escalate { .. } if previous.request.has_next => {}
                    ApprovalDecision::Expired
                        if previous.request.has_next
                            && previous.request.route.escalate_on_timeout => {}
                    ApprovalDecision::AllowOnce => {
                        return Err(Error::Pending("operation approval".into()));
                    }
                    _ => return Ok(Review::Rejected),
                }
                route_index = previous
                    .request
                    .route_index
                    .checked_add(1)
                    .ok_or(Error::Conflict)?;
                if routes.get(previous.request.route_index) != Some(&previous.request.route)
                    || route_index >= routes.len()
                {
                    return Err(Error::Conflict);
                }
            }
        }
        let mut routes = routes.into_iter().enumerate().skip(route_index).peekable();
        while let Some((route_index, route)) = routes.next() {
            let now = self.clock.now();
            let deadline = now.saturating_add(route.timeout_ms);
            let deadline = run.spec.deadline.map_or(deadline, |end| end.min(deadline));
            let request = ApprovalRequest {
                id: uuid::Uuid::new_v4().to_string(),
                run: run.handle.clone(),
                operation: op.id.clone(),
                target: op.request.target.clone(),
                principal: run.spec.principal.clone(),
                input_digest: digest(&op.request.input),
                catalog_revision: approval::catalog_revision(run, op),
                generation: claim.generation,
                send_count: op.send_count,
                route_index,
                has_next: routes.peek().is_some(),
                route,
                deadline,
            };
            bx(|| {
                self.store.approval(
                    claim,
                    &op.id,
                    ApprovalUpdate::Request {
                        index,
                        request: Box::new(request.clone()),
                    },
                    now,
                )
            })
            .await?;
            self.observe_operation(op).await;
            let id = request.id.clone();
            let escalate_on_timeout = request.route.escalate_on_timeout;
            let decision = if request.route.name == MISSING_REVIEWER {
                ApprovalDecision::Deny
            } else {
                match self
                    .bounded(
                        async {
                            tokio::select! {
                                biased;
                                error = self.review_fence(claim) => Err(error),
                                answer = self.policy.review(request) => Ok(answer),
                            }
                        },
                        Some(deadline),
                    )
                    .await
                {
                    Some(Ok(Some(
                        decision @ (ApprovalDecision::AllowOnce
                        | ApprovalDecision::Deny
                        | ApprovalDecision::Escalate { .. }),
                    ))) => decision,
                    Some(Ok(_)) => ApprovalDecision::Disconnected,
                    None => ApprovalDecision::Expired,
                    Some(Err(Error::Closed)) => ApprovalDecision::Cancelled,
                    Some(Err(Error::Deadline)) => ApprovalDecision::Expired,
                    Some(Err(error)) => return Err(error),
                }
            };
            let resolved = self.resolve_review(claim, op, id.clone(), decision).await?;
            match resolved {
                ApprovalDecision::AllowOnce => return Ok(Review::Allowed(id)),
                ApprovalDecision::Escalate { .. } => {}
                ApprovalDecision::Expired
                    if escalate_on_timeout
                        && !run.spec.deadline.is_some_and(|end| self.clock.now() >= end) => {}
                ApprovalDecision::Cancelled => return Err(Error::Closed),
                _ => return Ok(Review::Rejected),
            }
            index += 1;
        }
        Ok(Review::Rejected)
    }

    pub(super) async fn invalidate_review(
        &self,
        claim: &Claim,
        op: &Operation,
        id: &str,
    ) -> Result<()> {
        bx(|| {
            self.store.approval(
                claim,
                &op.id,
                ApprovalUpdate::Invalidate { id: id.to_owned() },
                self.clock.now(),
            )
        })
        .await?;
        Ok(())
    }

    /// Drop only work that is still provably unsent. Earlier sends retain their
    /// recovery evidence and accounting.
    pub(super) async fn release_rejected_review(
        &self,
        claim: &Claim,
        op: &Operation,
    ) -> Result<ExternalResult> {
        if !op.is_unsent_intent() {
            return Err(Error::PermissionDenied);
        }
        let result = bx(|| self.store.abort_unsent(claim, &op.id, self.clock.now())).await?;
        self.observe_operation(op).await;
        Ok(result)
    }

    pub(super) async fn release_blocked_send(
        &self,
        claim: &Claim,
        op: &Operation,
        permit: Option<&str>,
    ) -> Result<()> {
        if let Some(id) = permit {
            self.invalidate_review(claim, op, id).await?;
            if op.is_unsent_intent() {
                self.release_rejected_review(claim, op).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn check_reviewed_send(
        &self,
        claim: &Claim,
        op: &Operation,
        permission: &str,
        permit: Option<&str>,
    ) -> Result<RunRecord> {
        let result = bx(|| self.store.check(claim, self.clock.now(), true))
            .await
            .and_then(|run| {
                check_phase_dispatch(&run, &op.request)?;
                self.policy
                    .authorize(&run, &op.request.target, permission)?;
                Ok(run)
            });
        if matches!(result, Err(Error::Deadline | Error::PermissionDenied)) {
            self.release_blocked_send(claim, op, permit).await?;
        }
        result
    }

    pub(super) async fn dispatch_commit(
        &self,
        claim: &Claim,
        op: &Operation,
        permit: Option<&str>,
        now: u64,
    ) -> Result<()> {
        match permit {
            Some(id) => bx(|| self.store.mark_approved_sent(claim, &op.id, id, now)).await,
            None => bx(|| self.store.mark_sent(claim, &op.id, now)).await,
        }
    }

    async fn resolve_review(
        &self,
        claim: &Claim,
        op: &Operation,
        id: String,
        decision: ApprovalDecision,
    ) -> Result<ApprovalDecision> {
        let result = bx(|| {
            self.store.approval(
                claim,
                &op.id,
                ApprovalUpdate::Resolve { id, decision },
                self.clock.now(),
            )
        })
        .await;
        if result == Err(Error::Conflict) {
            // Cancellation can settle an unsent operation while its review
            // future is being dropped.
            bx(|| self.store.check(claim, self.clock.now(), true)).await?;
        }
        self.observe_operation(op).await;
        result?.decision.ok_or(Error::Conflict)
    }

    async fn review_fence(&self, claim: &Claim) -> Error {
        loop {
            let now = self.clock.now();
            if let Err(error) = bx(|| self.store.check(claim, now, true)).await {
                return error;
            }
            self.clock.wait_until(now.saturating_add(100)).await;
        }
    }
}
