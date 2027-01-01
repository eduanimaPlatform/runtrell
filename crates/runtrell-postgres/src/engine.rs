// SPDX-License-Identifier: Apache-2.0
// State transitions adapted from runtrell 2a MemoryStore; persistence is PostgreSQL.
use crate::persistence::{Mode, ReservationFence, Scope};
use crate::*;
impl PgStore {
    /// Test fixture only: updates evidence revision without changing a completed result.
    pub async fn revise_basis(&self, run: &RunHandle, expected: u64, new: u64) -> Result<()> {
        self.tx(Scope::Run(run, Mode::Bare), |s| {
            let r = get_mut(s, run)?;
            if r.spec.basis_revision != expected {
                return Err(Error::Conflict);
            }
            r.spec.basis_revision = new;
            r.revision += 1;
            Ok(())
        })
        .await
    }
    /// Test inspection of the independently recorded lifetime states.
    pub async fn operations(&self, run: &RunHandle) -> Result<Vec<Operation>> {
        self.read(Scope::Run(run, Mode::Ops), |s| {
            get(s, run)?;
            Ok(s.operations
                .values()
                .filter(|o| o.run == *run)
                .cloned()
                .collect())
        })
        .await
    }
}
pub(crate) fn key(h: &RunHandle) -> String {
    format!("{}:{}", h.tenant, h.id)
}
pub(crate) fn session_key(tenant: &str, id: &str) -> String {
    format!("{}:{tenant}{id}", tenant.len())
}
pub(crate) fn get<'a>(s: &'a Ledger, h: &RunHandle) -> Result<&'a RunRecord> {
    s.runs
        .get(&key(h))
        .filter(|r| r.handle == *h)
        .ok_or(Error::NotFound)
}
pub(crate) fn get_mut<'a>(s: &'a mut Ledger, h: &RunHandle) -> Result<&'a mut RunRecord> {
    s.runs
        .get_mut(&key(h))
        .filter(|r| r.handle == *h)
        .ok_or(Error::NotFound)
}
pub(crate) fn claim_run(
    s: &mut Ledger,
    h: &RunHandle,
    worker: &str,
    now: u64,
    lease: u64,
) -> Result<Claim> {
    settle_run_before_body(s, h, now)?;
    let r = get_mut(s, h)?;
    if lease == 0 {
        return Err(Error::Invalid("zero lease".into()));
    }
    if r.owner.as_ref().is_some_and(|c| now < c.lease_until) {
        return Err(Error::OwnershipLost);
    }
    r.schedule_terminal_settlement_retry(now)?;
    r.generation = r.generation.checked_add(1).ok_or(Error::Conflict)?;
    let c = Claim {
        run: h.clone(),
        worker: worker.into(),
        generation: r.generation,
        lease_until: now.checked_add(lease).ok_or(Error::Conflict)?,
    };
    r.owner = Some(c.clone());
    if r.pending_phase().is_none()
        && !matches!(r.state, RunState::Terminal(_))
        && !matches!(&r.state, RunState::Waiting(w) if w == OPERATOR_ACTION_WAIT)
    {
        r.state = RunState::Running;
    }
    r.revision += 1;
    if let Some(i) = s.queue.iter().position(|e| e.key == key(h)) {
        s.queue.remove(i);
    }
    acquire(
        s,
        SlotRequest {
            key: format!("active:{}:{}", h.tenant, h.id),
            tenant: h.tenant.clone(),
            run: h.id.clone(),
            kind: OperationKind::Run,
            provider_quota_group: None,
        },
    )?;
    Ok(c)
}

fn close_run_reservations(s: &mut Ledger, mut run: RunRecord, now: u64) -> Result<()> {
    let slots = runtrell::budget::close_unresolved_run(
        &mut run,
        &mut s.operations,
        &mut s.accounts,
        |id| s.unreviewed_late_attempts.contains(id),
        |child| s.ready_settlement_children.contains(child),
        now,
    )?;
    if !slots.is_empty() {
        for id in slots {
            s.slots.remove(&id);
        }
        let handle = run.handle.clone();
        *get_mut(s, &handle)? = run;
        refresh_settlement(s, &handle);
        let run_key = key(&handle);
        s.slots.remove(&format!("active:{run_key}"));
        s.queue.retain(|e| e.key != run_key);
    }
    Ok(())
}

fn settlement_owner(s: &Ledger, c: &Claim) -> Result<RunRecord> {
    let run = get(s, &c.run)?;
    if !run
        .owner
        .as_ref()
        .is_some_and(|owner| owner.worker == c.worker && owner.generation == c.generation)
    {
        return Err(Error::OwnershipLost);
    }
    if run.schema != 1 {
        return Err(Error::Unsupported("run schema".into()));
    }
    Ok(run.clone())
}

pub(crate) fn fence(s: &Ledger, c: &Claim, now: u64, new_work: bool) -> Result<RunRecord> {
    let r = get(s, &c.run)?;
    if !r.owner.as_ref().is_some_and(|owner| {
        owner.worker == c.worker && owner.generation == c.generation && now < owner.lease_until
    }) {
        return Err(Error::OwnershipLost);
    }
    if r.schema != 1 {
        return Err(Error::Unsupported("run schema".into()));
    }
    if new_work {
        if r.cancel.is_some() || matches!(r.state, RunState::Terminal(_)) {
            return Err(Error::Closed);
        }
        r.phase_work_allowed()?;
        // Operator hold: settling an operation never resumes execution by itself.
        if matches!(&r.state, RunState::Waiting(w) if w == OPERATOR_ACTION_WAIT) {
            return Err(Error::Closed);
        }
        if r.spec.deadline.is_some_and(|d| now >= d) {
            return Err(Error::Deadline);
        }
        if let Some(session) = &r.spec.session {
            let current = s
                .sessions
                .get(&session_key(&r.spec.tenant, session))
                .ok_or(Error::Conflict)?;
            if current.1 != r.spec.context_revision {
                return Err(Error::Invalid("CONTEXT_STALE".into()));
            }
            if s.runs.values().any(|prior| {
                prior.spec.tenant == r.spec.tenant
                    && prior.spec.session.as_ref() == Some(session)
                    && prior.sequence < r.sequence
                    && !matches!(prior.state, RunState::Terminal(_))
            }) {
                return Err(Error::Pending("session predecessor".into()));
            }
        }
    }
    Ok(r.clone())
}
pub(crate) fn ancestors(s: &Ledger, id: &str) -> Result<Vec<String>> {
    let mut out = vec![];
    let mut at = Some(id.to_owned());
    while let Some(id) = at {
        if out.contains(&id) {
            return Err(Error::Conflict);
        }
        let a = s.accounts.get(&id).ok_or(Error::NotFound)?;
        at = a.parent.clone();
        out.push(id);
    }
    Ok(out)
}
fn budget_open(s: &Ledger, id: &str) -> Result<()> {
    for id in ancestors(s, id)? {
        let a = &s.accounts[&id];
        a.admission(false)?;
    }
    Ok(())
}
fn acquire(s: &mut Ledger, req: SlotRequest) -> Result<()> {
    if let Some(old) = s.slots.get(&req.key) {
        return if old == &req {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    s.slots.insert(req.key.clone(), req);
    Ok(())
}
pub(crate) fn refresh_settlement(s: &mut Ledger, h: &RunHandle) {
    let pending = s.operations.values().any(|o| o.run == *h && !o.settled);
    let unknown = s
        .operations
        .values()
        .any(|o| o.run == *h && o.unknown_usage);
    if let Ok(r) = get_mut(s, h) {
        r.settlement = if unknown {
            Progress::Unknown
        } else if pending {
            Progress::Pending
        } else {
            r.settlement_retry = None;
            Progress::Confirmed
        };
    }
}
fn start(s: &mut Ledger, mut spec: RunSpec, admitted_child: bool) -> Result<RunHandle> {
    if !admitted_child
        && let Some(parent) = &spec.parent
        && get(s, parent)?.phase.is_some()
    {
        return Err(Error::Invalid("phased children require admit_child".into()));
    }
    let request_spec = spec.clone();
    if spec.scheduling.weight == 0
        || matches!(
            spec.budget,
            ReservationPolicy::Wait { until: 0 }
                | ReservationPolicy::Shrink {
                    min_output_budget_tokens: 0
                }
        )
    {
        return Err(Error::Invalid("run policy".into()));
    }
    if spec.tenant.is_empty() || spec.request_key.is_empty() {
        return Err(Error::Invalid("tenant/request key".into()));
    }
    if let Some(old) = s.runs.iter().find_map(|(k, r)| {
        (!s.service_roots.contains(k)
            && r.spec.tenant == spec.tenant
            && r.spec.principal == spec.principal
            && r.spec.request_key == spec.request_key)
            .then_some(r)
    }) {
        return if old.matches_purged_request(&spec)
            || (old.phase.is_none()
                && !old.transcript_purged()
                && s.requests.get(&key(&old.handle)) == Some(&spec))
        {
            Ok(old.handle.clone())
        } else {
            Err(Error::Conflict)
        };
    }
    let phase = spec.initialize_phases()?;
    let a = s.accounts.get(&spec.account).ok_or(Error::NotFound)?;
    if a.tenant != spec.tenant {
        return Err(Error::PermissionDenied);
    }
    if let Some(parent) = &spec.parent {
        let p = get(s, parent)?;
        if p.handle.tenant != spec.tenant
            || p.cancel.is_some()
            || matches!(p.state, RunState::Terminal(_))
        {
            return Err(Error::Closed);
        }
        if spec.account != p.spec.account && !ancestors(s, &spec.account)?.contains(&p.spec.account)
        {
            return Err(Error::PermissionDenied);
        }
        spec.deadline = match (spec.deadline, p.spec.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }
    let sequence = if let Some(id) = &spec.session {
        let session = s.sessions.entry(session_key(&spec.tenant, id)).or_default();
        if session.1 != spec.context_revision {
            return Err(Error::Conflict);
        }
        session.0 += 1;
        session.0
    } else {
        0
    };
    let h = RunHandle {
        tenant: spec.tenant.clone(),
        id: uuid::Uuid::new_v4().to_string(),
    };
    s.queue.push_back(QueueEntry {
        key: key(&h),
        tenant: spec.tenant.clone(),
        scheduling: spec.scheduling,
        deadline: spec.deadline.unwrap_or(u64::MAX),
    });
    s.requests.insert(key(&h), request_spec);
    s.runs.insert(
        key(&h),
        RunRecord {
            handle: h.clone(),
            spec,
            schema: 1,
            revision: 0,
            sequence,
            owner: None,
            generation: 0,
            state: RunState::Queued,
            checkpoint: None,
            transcript_purge: None,
            cancel: None,
            stop: Progress::NotRequired,
            cleanup: Progress::NotRequired,
            settlement: Progress::NotRequired,
            settlement_retry: None,
            delivery: Delivery::None,
            output: None,
            receipt: None,
            completion: None,
            phase,
        },
    );
    Ok(h)
}
pub(crate) fn child_spec(
    run: &RunHandle,
    operation_key: &str,
    spec: &RunSpec,
    parent: &RunSpec,
) -> RunSpec {
    let mut effective = spec.clone();
    effective.parent = Some(run.clone());
    effective.account = parent.account.clone();
    effective.request_key =
        serde_json::json!(["child", run.id, operation_key, spec.request_key]).to_string();
    effective.deadline = match (spec.deadline, parent.deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    effective
}
fn admit_child(
    s: &mut Ledger,
    c: &Claim,
    operation_key: &str,
    spec: RunSpec,
    parent: &RunRecord,
    now: u64,
) -> Result<RunHandle> {
    parent.check_child_phase(now)?;
    if spec.tenant != c.run.tenant {
        return Err(Error::PermissionDenied);
    }
    if operation_key.is_empty() || spec.request_key.is_empty() {
        return Err(Error::Invalid("empty child operation/request key".into()));
    }
    let operation_key = PhaseState::child_operation_key(parent.phase.as_ref(), operation_key);
    let request = DispatchRequest::new(
        &operation_key,
        OperationKind::ChildRun,
        "child",
        Value::String(digest(&serde_json::json!(spec))),
        Amount::default(),
    );
    let id = format!("{}:{}:1", key(&c.run), operation_key);
    if let Some(op) = s.operations.get(&id) {
        if op.retired {
            return Err(Error::Closed);
        }
        if op.request != request {
            return Err(Error::Conflict);
        }
        return op.child_handle();
    }
    fence(s, c, now, true)?;
    if let Some(session) = &spec.session {
        let mut ancestor = Some(parent);
        while let Some(run) = ancestor {
            if run.spec.session.as_ref() == Some(session) {
                return Err(Error::Invalid(
                    "child session belongs to an ancestor".into(),
                ));
            }
            ancestor = run.spec.parent.as_ref().map(|h| get(s, h)).transpose()?;
        }
    }
    let budget_accounts = runtrell::budget::reservation_accounts(&s.accounts, &parent.spec, &[])?;
    for account in &budget_accounts {
        s.accounts[account].admission(false)?;
    }
    for account in &budget_accounts {
        s.accounts[account].can_reserve(&request)?;
    }
    acquire(
        s,
        SlotRequest {
            key: id.clone(),
            tenant: c.run.tenant.clone(),
            run: c.run.id.clone(),
            kind: OperationKind::ChildRun,
            provider_quota_group: None,
        },
    )?;
    let child = start(
        s,
        child_spec(&c.run, &operation_key, &spec, &parent.spec),
        true,
    )?;
    s.operations.insert(
        id.clone(),
        Operation {
            approvals: Vec::new(),
            id,
            run: c.run.clone(),
            retired: false,
            superseded_by_outcome_retry: false,
            releases: 0,
            budget_accounts,
            request,
            state: OperationState::Accepted,
            result_metadata_only: false,
            usage_receipt: None,
            result: Some(ExternalResult::Accepted {
                external_id: child.id.clone(),
            }),
            settled: false,
            unknown_usage: false,
            send_generation: None,
            send_worker: None,
            send_count: 0,
            body_admission: None,
            replay_proof_generation: None,
            created_at: now,
            finished_at: None,
            usage_observations: vec![],
            unsettled_result: None,
            accepted_external_id: None,
            lookup_failure: None,
            recovery: None,
        },
    );
    get_mut(s, &c.run)?.settlement = Progress::Pending;
    Ok(child)
}
impl PgStore {
    async fn cancel_run(
        &self,
        h: &RunHandle,
        reason: &str,
        claim: Option<(&Claim, u64)>,
    ) -> Result<()> {
        self.tx(Scope::Cancel(h), |s| {
            if let Some((claim, now)) = claim {
                fence(s, claim, now, false)?;
            }
            if matches!(get(s, h)?.state, RunState::Terminal(Terminal::Cancelled(_))) {
                return Ok(());
            }
            if matches!(get(s, h)?.state, RunState::Terminal(_)) {
                return Err(Error::Closed);
            }
            let mut pending = vec![h.clone()];
            while let Some(h) = pending.pop() {
                pending.extend(
                    s.runs
                        .values()
                        .filter(|r| r.spec.parent.as_ref() == Some(&h))
                        .map(|r| r.handle.clone()),
                );
                if matches!(get(s, &h)?.state, RunState::Terminal(_)) {
                    continue;
                }
                for op in s.operations.values_mut().filter(|op| op.run == h) {
                    op.cancel_pending_approval();
                }
                let has_ops = s
                    .operations
                    .values()
                    .any(|o| o.run == h && !o.settled && !o.abortable_on_cancel())
                    || s.retained_effects.contains(&h)
                    || matches!(
                        get(s, &h)?.delivery,
                        Delivery::Accepted(_) | Delivery::Unknown
                    );
                let r = get_mut(s, &h)?;
                r.cancel = Some(reason.into());
                r.state = RunState::Terminal(Terminal::Cancelled(reason.into()));
                r.stop = if has_ops {
                    Progress::Pending
                } else {
                    Progress::NotRequired
                };
                r.cleanup = if has_ops {
                    Progress::Pending
                } else {
                    Progress::NotRequired
                };
                r.revision += 1;
                s.queue.retain(|e| e.key != key(&h));
            }
            Ok(())
        })
        .await
    }
}
impl RunStore for PgStore {
    fn supports_phases(&self) -> bool {
        true
    }

    async fn seal_phase(
        &self,
        c: &Claim,
        expected: u64,
        output: Value,
        receipt: ValidationReceipt,
        now: u64,
    ) -> Result<RunRecord> {
        self.tx(Scope::Run(&c.run, Mode::Phase), |s| {
            let mut run = fence(s, c, now, true)?;
            for id in ancestors(s, &run.spec.account)? {
                s.accounts[&id].admission(true)?;
            }
            if s.phase_children_pending {
                return Err(Error::Pending("external reconciliation".into()));
            }
            retire_phase_operations(&mut s.operations, &run)?;
            run.seal_phase(expected, output, receipt, now)?;
            s.slots
                .remove(&format!("active:{}:{}", c.run.tenant, c.run.id));
            let key = key(&c.run);
            s.requests
                .get_mut(&key)
                .ok_or(Error::Conflict)?
                .clear_transcript();
            s.queue.retain(|entry| entry.key != key);
            s.queue.push_back(QueueEntry {
                key: key.clone(),
                tenant: c.run.tenant.clone(),
                scheduling: run.spec.scheduling,
                deadline: u64::MAX,
            });
            s.runs.insert(key, run.clone());
            Ok(run)
        })
        .await
    }

    async fn open_phase(
        &self,
        c: &Claim,
        expected: u64,
        input: PhaseInput,
        now: u64,
    ) -> Result<RunRecord> {
        let run = self
            .tx(Scope::Run(&c.run, Mode::Bare), |s| {
                fence(s, c, now, false)?;
                let run = get_mut(s, &c.run)?;
                run.open_phase(expected, input, now)?;
                Ok(run.clone())
            })
            .await?;
        if run.unsuccessful_purge_candidate() {
            return self.get(&c.run).await;
        }
        Ok(run)
    }

    fn supports_transcript_purge(&self) -> bool {
        true
    }

    async fn renew(&self, c: &Claim, now: u64, lease: u64) -> Result<RenewOutcome> {
        let result = self
            .tx(Scope::Run(&c.run, Mode::Bare), |s| {
                get_mut(s, &c.run)?.renew_claim(c, now, lease)
            })
            .await;
        if result == Err(Error::OwnershipLost) {
            self.settle_expired(&c.run, now).await?;
        }
        result
    }
    async fn find_request(&self, spec: &RunSpec) -> Result<Option<RunHandle>> {
        self.read(Scope::Request(spec), |s| {
            let old = s.runs.values().find(|r| {
                r.spec.tenant == spec.tenant
                    && r.spec.principal == spec.principal
                    && r.spec.request_key == spec.request_key
            });
            match old {
                Some(r)
                    if r.matches_purged_request(spec)
                        || (r.phase.is_none()
                            && !r.transcript_purged()
                            && s.requests.get(&key(&r.handle)) == Some(spec)) =>
                {
                    Ok(Some(r.handle.clone()))
                }
                Some(_) => Err(Error::Conflict),
                None => Ok(None),
            }
        })
        .await
    }
    async fn start(&self, spec: RunSpec) -> Result<RunHandle> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::start", e))?;
        let value = self.start_in(&mut tx, spec).await?;
        self.commit(tx).await?;
        Ok(value)
    }
    async fn admit_child(
        &self,
        c: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> Result<RunHandle> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::admit_child", e))?;
        let child = self
            .admit_child_in(&mut tx, c, operation_key, spec, now)
            .await?;
        self.commit(tx).await?;
        Ok(child)
    }
    async fn get(&self, h: &RunHandle) -> Result<RunRecord> {
        self.read(Scope::Run(h, Mode::Bare), |s| Ok(get(s, h)?.clone()))
            .await
    }
    async fn get_embedded(&self, h: &RunHandle) -> Result<RunRecord> {
        self.read(Scope::Run(h, Mode::Bare), |state| {
            if state.service_roots.contains(&key(h)) {
                return Err(Error::NotFound);
            }
            Ok(get(state, h)?.clone())
        })
        .await
    }
    async fn claim(&self, h: &RunHandle, worker: &str, now: u64, lease: u64) -> Result<Claim> {
        self.settle_expired(h, now).await?;
        self.tx(Scope::Run(h, Mode::Claim), |s| {
            claim_run(s, h, worker, now, lease)
        })
        .await
    }
    async fn check(&self, c: &Claim, now: u64, new: bool) -> Result<RunRecord> {
        let result = self
            .read(Scope::Run(&c.run, Mode::Fence), |s| fence(s, c, now, new))
            .await;
        if matches!(result, Err(Error::OwnershipLost)) {
            self.settle_expired(&c.run, now).await?;
        }
        result
    }
    async fn checkpoint(&self, c: &Claim, expected: u64, cp: Checkpoint, now: u64) -> Result<()> {
        self.tx(Scope::Run(&c.run, Mode::Fence), |s| {
            fence(s, c, now, true)?;
            let r = get_mut(s, &c.run)?;
            if cp.schema != 1 {
                return Err(Error::Unsupported("checkpoint schema".into()));
            }
            if cp.payload.get("transcript_purge").is_some() {
                return Err(Error::Invalid("reserved checkpoint field".into()));
            }
            if r.revision != expected {
                return Err(Error::Conflict);
            }
            r.checkpoint = Some(cp);
            r.revision += 1;
            Ok(())
        })
        .await
    }
    async fn cancel(&self, h: &RunHandle, reason: &str) -> Result<()> {
        self.cancel_run(h, reason, None).await
    }
    async fn cancel_claim(&self, claim: &Claim, reason: &str, now: u64) -> Result<()> {
        self.cancel_run(&claim.run, reason, Some((claim, now)))
            .await
    }
    async fn terminate(&self, c: &Claim, t: Terminal, now: u64) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::terminate", e))?;
        self.terminate_in(&mut tx, c, t, now).await?;
        self.commit(tx).await?;
        Ok(())
    }
    async fn terminate_at_reservation(&self, c: &Claim, now: u64) -> Result<()> {
        self.tx(Scope::Run(&c.run, Mode::SettleClose), |s| {
            let run = settlement_owner(s, c)?;
            if run
                .owner
                .as_ref()
                .is_some_and(|owner| now < owner.lease_until)
            {
                return Err(Error::OwnershipLost);
            }
            close_run_reservations(s, run, now)
        })
        .await
    }
    async fn finalize(&self, c: &Claim, completion: Completion, now: u64) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::finalize", e))?;
        self.finalize_in(&mut tx, c, completion, now).await?;
        self.commit(tx).await?;
        Ok(())
    }
    async fn wait(&self, c: &Claim, reason: &str, now: u64) -> Result<()> {
        self.tx(Scope::Run(&c.run, Mode::Claim), |s| {
            let r = fence(s, c, now, false)?;
            if matches!(r.state, RunState::Terminal(_)) {
                return Err(Error::Closed);
            }
            let r = get_mut(s, &c.run)?;
            if matches!(&r.state, RunState::Waiting(w) if w == OPERATOR_ACTION_WAIT) {
                return Ok(());
            }
            r.state = RunState::Waiting(reason.into());
            r.revision += 1;
            s.slots
                .remove(&format!("active:{}:{}", c.run.tenant, c.run.id));
            Ok(())
        })
        .await
    }
    async fn cleanup(&self, c: &Claim, stop: Progress, cleanup: Progress, now: u64) -> Result<()> {
        self.tx(Scope::Run(&c.run, Mode::Bare), |s| {
            fence(s, c, now, false)?;
            let r = get_mut(s, &c.run)?;
            if r.cancellation_status() != Some(CancellationStatus::StopConfirmed) {
                r.stop = stop;
            }
            r.cleanup = cleanup;
            r.revision += 1;
            Ok(())
        })
        .await
    }
}
impl BudgetAuthority for PgStore {
    async fn exhaust(&self, c: &Claim, now: u64) -> Result<()> {
        self.tx(Scope::Run(&c.run, Mode::Budget), |s| {
            let r = fence(s, c, now, false)?;
            s.accounts
                .get_mut(&r.spec.account)
                .ok_or(Error::NotFound)?
                .exhausted = true;
            Ok(())
        })
        .await
    }
    async fn create_account(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
    ) -> Result<String> {
        self.create_account_with_policy(tenant, limit, parent, AccountPolicy::default())
            .await
    }
    async fn create_account_with_policy(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
        policy: AccountPolicy,
    ) -> Result<String> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::create_account_with_policy", e))?;
        let value = self
            .create_account_with_policy_in(&mut tx, tenant, limit, parent, policy)
            .await?;
        self.commit(tx).await?;
        Ok(value)
    }
    async fn account(&self, id: &str) -> Result<Account> {
        self.read(Scope::Account(Some(id)), |s| {
            s.accounts.get(id).cloned().ok_or(Error::NotFound)
        })
        .await
    }
    async fn finalization_allowed(&self, c: &Claim, now: u64) -> Result<()> {
        self.read(Scope::Run(&c.run, Mode::Budget), |s| {
            let r = fence(s, c, now, true)?;
            for id in ancestors(s, &r.spec.account)? {
                s.accounts[&id].admission(true)?;
            }
            Ok(())
        })
        .await
    }
    async fn remaining(&self, c: &Claim, now: u64) -> Result<Amount> {
        self.read(Scope::Run(&c.run, Mode::Budget), |s| {
            let r = fence(s, c, now, true)?;
            budget_open(s, &r.spec.account)?;
            let mut remaining = Amount::new(u64::MAX, u64::MAX);
            for id in ancestors(s, &r.spec.account)? {
                let a = &s.accounts[&id];
                let left = a.remaining_amount()?;
                remaining.tokens = remaining.tokens.min(left.tokens);
                remaining.micro_usd = remaining.micro_usd.min(left.micro_usd);
            }
            Ok(remaining)
        })
        .await
    }
    async fn warnings(&self, c: &Claim, now: u64) -> Result<Vec<Warning>> {
        self.tx(Scope::Run(&c.run, Mode::Budget), |s| {
            let r = fence(s, c, now, true)?;
            let mut out = vec![];
            for id in ancestors(s, &r.spec.account)? {
                let a = s.accounts.get_mut(&id).unwrap();
                if let Some(warning) = a.warning() { out.push(warning); }
            }
            if !out.is_empty() {
                let run = get_mut(s, &c.run)?;
                let cp = run.checkpoint.get_or_insert(Checkpoint {
                    schema: 1,
                    revision: 0,
                    payload: Value::Null,
                    messages: vec![],
                    cursor: 0,
                });
                for w in &out {
                    cp.messages.push(Message::text(
                        "system",
                        format!(
                            "budget {} tokens {:?} cost {:?} quantities {:?}; used {:?}, limit {:?}",
                            w.account, w.token_percent, w.cost_percent, w.quantity_percent, w.used, w.limit
                        ),
                    ));
                }
                run.revision += 1;
            }
            Ok(out)
        })
        .await
    }
}
impl PgStore {
    async fn mark_send(
        &self,
        c: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        mut admission: BodyAdmission,
    ) -> Result<()> {
        let mut capacity_wait = None;
        let result = self
            .tx(Scope::Send(c, id, approval.is_some(), now), |s| {
                let run = fence(s, c, now, true)?;
                let op = s.operations.get(id).ok_or(Error::NotFound)?;
                let limit = op
                    .preparation_limit(&run)
                    .into_iter()
                    .chain(
                        admission
                            .limit
                            .as_ref()
                            .map(|(at, code)| (*at, code.as_str())),
                    )
                    .min_by_key(|(at, _)| *at);
                op.validate_approval_send(c, approval, now)?;
                if op.run != c.run {
                    return Err(Error::PermissionDenied);
                }
                if approval.is_some() {
                    for account in &op.budget_accounts {
                        s.accounts[account].admission(false)?;
                    }
                }
                if op.retired {
                    return Err(Error::Closed);
                }
                op.request.validate_extension_send(now)?;
                if op.state != OperationState::Intent || op.saved_settlement_result()?.is_some() {
                    return Err(Error::Conflict);
                }
                if op.request.recovery_proof.is_some()
                    && !op.request.recovery_until.is_some_and(|until| now < until)
                {
                    return Err(Error::UsageUnknown);
                }
                if op.send_count > 0 {
                    if op.request.outcome_retry || op.superseded_by_outcome_retry {
                        return Err(Error::UsageUnknown);
                    }
                    if op.replay_proof_generation != Some(c.generation) {
                        return Err(Error::OwnershipLost);
                    }
                    if !op.request.recovery_until.is_some_and(|until| now < until) {
                        return Err(Error::UsageUnknown);
                    }
                }
                if op.request.kind.uses_send_slot() && !s.slots.contains_key(id) {
                    let deadline = runtrell::budget::preparation_deadline(limit, now)?;
                    let slot = SlotRequest {
                        key: id.to_owned(),
                        tenant: c.run.tenant.clone(),
                        run: c.run.id.clone(),
                        kind: op.request.kind,
                        provider_quota_group: op.request.provider_quota_group.clone(),
                    };
                    capacity_wait = Some((slot.clone(), deadline));
                    acquire(s, slot)?;
                }
                let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
                if admission.limit.is_none() {
                    admission.limit = op.body_admission.take().and_then(|old| old.limit);
                }
                op.body_admission = Some(admission);
                op.state = OperationState::Sent;
                op.send_generation = Some(c.generation);
                op.send_worker = Some(c.worker.clone());
                op.send_count = op.send_count.checked_add(1).ok_or(Error::Conflict)?;
                Ok(())
            })
            .await;
        if result == Err(Error::Backpressure)
            && let Some((slot, deadline)) = capacity_wait
        {
            self.remember_capacity_wait(
                c,
                slot.kind,
                slot.provider_quota_group.as_deref(),
                deadline,
                now,
            )
            .await?;
        }
        result
    }
}
fn settle_before_body(
    s: &mut Ledger,
    r: &RunRecord,
    old: &Operation,
    now: u64,
    reason: &CloseReason,
) -> Result<ExternalResult> {
    let op = s.operations.get_mut(&old.id).ok_or(Error::NotFound)?;
    let result = op.settle_before_body(r, &mut s.accounts, now, reason)?;
    s.slots.remove(&old.id);
    refresh_settlement(s, &old.run);
    Ok(result)
}

pub(crate) fn settle_run_before_body(s: &mut Ledger, run: &RunHandle, now: u64) -> Result<()> {
    let r = get(s, run)?.clone();
    let expired: Vec<_> = s
        .operations
        .values()
        .filter(|op| op.run == *run)
        .filter_map(|op| {
            op.expired_before_body(&r, now)
                .map(|reason| (op.clone(), reason))
        })
        .collect();
    for (op, reason) in expired {
        settle_before_body(s, &r, &op, now, &reason)?;
    }
    Ok(())
}

impl PgStore {
    #[inline(never)]
    fn sweep_before_body<'a>(
        &'a self,
        tenant: &'a str,
        run: Option<&'a RunHandle>,
        now: u64,
    ) -> impl Future<Output = Result<()>> + Send + 'a {
        Box::pin(async move {
            let candidates: Vec<(String, sqlx::types::Json<RunHandle>)> = sqlx::query_as(&format!(
                "SELECT a.id, a.run FROM {0}.attempts a JOIN {0}.runs r
             ON (r.tenant,r.id)=(a.tenant,a.run_id)
             WHERE ($2::text IS NULL OR (a.tenant=$1 AND a.run_id=$2))
             AND NOT a.settled AND NOT a.retired AND a.body_admission IS NOT NULL
             AND (r.owner IS NULL OR r.owner->>'generation' <> a.body_admission->>'generation'
               OR (r.owner->>'lease_until')::numeric <= $3::text::numeric
               OR (r.spec->>'deadline')::numeric <= $3::text::numeric
               OR (a.body_admission->'limit'->>0)::numeric <= $3::text::numeric
               OR a.created_at + (a.request->>'timeout')::numeric <= $3::text::numeric
               OR (a.request->'extension'->>'previous_expiry_ms')::numeric <= $3::text::numeric
               OR (a.request->>'recovery_until')::numeric <= $3::text::numeric
               OR r.cancel IS NOT NULL OR r.state ? 'Terminal')
             ORDER BY a.id",
                self.schema,
            ))
            .bind(tenant)
            .bind(run.map(|run| run.id.as_str()))
            .bind(now.to_string())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| storage("settle expired attempts", e))?;
            // One candidate that cannot be settled does not keep the others reserved.
            let mut first = Ok(());
            for (id, sqlx::types::Json(run)) in candidates {
                let settled = self
                    .tx(Scope::Settle(&run, &id), |s| {
                        let r = get(s, &run)?.clone();
                        let old = s.operations.get(&id).cloned().ok_or(Error::NotFound)?;
                        if let Some(reason) = old.expired_before_body(&r, now) {
                            settle_before_body(s, &r, &old, now, &reason)?;
                        }
                        Ok(())
                    })
                    .await;
                if let Err(error) = &settled {
                    tracing::warn!(%error, attempt = %id, "Expired attempt was not settled");
                }
                first = first.and(settled);
            }
            first
        })
    }
}

impl PgStore {
    async fn record_attempt(
        &self,
        c: &Claim,
        id: &str,
        receipt: Option<ExternalResult>,
        now: u64,
    ) -> Result<()> {
        if let Some(result) = &receipt {
            result.validate_evidence()?;
            result.validate_adapter_claims()?;
        }
        let observation = receipt.clone();
        let status = self
            .tx_record(Scope::Attempt(&c.run, id, true), |s| {
                let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
                if old.run != c.run {
                    return Err(Error::PermissionDenied);
                }
                // A local rejection before body admission can release this
                // generation's send even if its lease has just expired.
                if receipt.as_ref() == Some(&ExternalResult::retryable_not_sent())
                    && old.send_generation == Some(c.generation)
                {
                    settlement_owner(s, c)?;
                } else {
                    fence(s, c, now, false)?;
                }
                if old.retired {
                    return Err(Error::Closed);
                }
                let metadata_only = receipt.is_none();
                let result = match receipt {
                    Some(result) => result,
                    None => match old.storage_limit_result()? {
                        Some(result) => result,
                        None => return Ok((Ok(()), None)),
                    },
                };
                let adopt = metadata_only || old.accepts_result_update(&result)?;
                if old.state != OperationState::Sent && old.result.as_ref() == Some(&result) {
                    return Ok((
                        if old.unknown_usage
                            && matches!(
                                result,
                                ExternalResult::Applied { .. } | ExternalResult::Failed { .. }
                            )
                        {
                            Err(Error::UsageUnknown)
                        } else {
                            Ok(())
                        },
                        None,
                    ));
                }
                if !adopt {
                    let op = s.operations.get_mut(id).unwrap();
                    if let Some(external_id) = op.retain_additional_acceptance(&result)?
                        && !old.superseded_by_outcome_retry
                    {
                        get_mut(s, &c.run)?.delivery = Delivery::Accepted(external_id.to_owned());
                    }
                    return Ok((Ok(()), None));
                }
                old.validate_result_send()?;
                let allowance = old.settlement_allowance(&result, now)?;
                let usage = match &result {
                    ExternalResult::Applied { usage, .. }
                    | ExternalResult::Failed { usage, .. } => Some(usage),
                    _ => None,
                };
                let amount = old.request.settlement_result(&result)?;
                let incomplete = amount.is_none() && usage.is_some();
                let state = match &result {
                    ExternalResult::Applied { .. } => OperationState::Applied,
                    ExternalResult::Accepted { .. } => OperationState::Accepted,
                    ExternalResult::Failed { .. } if metadata_only && amount.is_some() => {
                        OperationState::StorageByteLimit
                    }
                    ExternalResult::Failed { .. } => OperationState::Failed,
                    ExternalResult::Ambiguous(_) => OperationState::Unknown,
                };
                let unknown =
                    amount.is_none() && !matches!(result, ExternalResult::Accepted { .. });
                for id in &old.budget_accounts {
                    let a = s.accounts.get_mut(id).ok_or(Error::NotFound)?;
                    if old.unknown_usage {
                        a.unknown -= 1;
                    }
                    if let Some(actual) = amount {
                        a.reserved = a.reserved.subtract(old.request.reserve);
                        a.used = a.used.checked_add(actual)?;
                        a.settle_quantities(&old.request, usage.unwrap())?;
                        if a.reached() || old.request.managed_overrun(actual) {
                            a.exhausted = true;
                        }
                    } else if unknown {
                        a.unknown += 1;
                    }
                }
                let op = s.operations.get_mut(id).unwrap();
                if amount.is_none() && !metadata_only {
                    op.retain_unsettled_result(result.clone());
                    if let Some(usage) = usage
                        && !op.usage_observations.contains(usage)
                    {
                        op.usage_observations.push(usage.clone());
                    }
                }
                if amount.is_some() {
                    op.unsettled_result = None;
                    op.usage_observations.clear();
                    op.usage_receipt = None;
                }
                op.state = state;
                op.result = Some(result.clone());
                op.result_metadata_only = metadata_only;
                op.settled = amount.is_some();
                op.unknown_usage = unknown;
                op.finished_at = Some(now);
                if amount.is_some() || old.request.kind.uses_send_slot() {
                    s.slots.remove(id);
                }
                if op.state == OperationState::Applied && op.settled && old.request.outcome_retry {
                    runtrell::budget::settle_superseded_model(
                        &mut s.operations,
                        &mut s.accounts,
                        &old,
                    )?;
                }
                if !old.superseded_by_outcome_retry {
                    if let ExternalResult::Accepted { external_id } = result {
                        get_mut(s, &c.run)?.delivery = Delivery::Accepted(external_id);
                    } else if let ExternalResult::Applied {
                        external_id: Some(id),
                        ..
                    } = result
                    {
                        get_mut(s, &c.run)?.delivery = Delivery::Confirmed(id);
                    }
                }
                refresh_settlement(s, &c.run);
                Ok((
                    if incomplete {
                        Err(Error::UsageUnknown)
                    } else {
                        Ok(())
                    },
                    allowance,
                ))
            })
            .await
            .and_then(std::convert::identity);
        if status == Err(Error::OwnershipLost)
            && let Some(observation) = observation
        {
            self.retain_late_result(c, id, &observation, now).await?;
        }
        status
    }
}

impl OperationStore for PgStore {
    async fn budget_selection_time(&self) -> Result<u64> {
        crate::persistence::reservation_clock(&self.pool).await
    }

    async fn late_results(&self, c: &Claim, now: u64) -> Result<Vec<LateResult>> {
        PgStore::late_results(self, c, now).await
    }

    async fn reject_late_result(
        &self,
        c: &Claim,
        observation: &LateResult,
        now: u64,
    ) -> Result<()> {
        let mut tx = self.execution_write().await?;
        let s = Box::pin(self.load(&mut tx, Scope::Run(&c.run, Mode::Bare), true)).await?;
        if fence(&s, c, now, false)?.transcript_purged() {
            return Err(Error::Closed);
        }
        let updated = sqlx::query(&format!(
            "UPDATE {schema}.late_results l SET rejected=true FROM {schema}.attempts a
             WHERE l.operation=a.id AND a.tenant=$1 AND a.run_id=$2 AND NOT a.retired
             AND l.operation=$3 AND l.generation=$4 AND l.worker=$5 AND l.digest=$6",
            schema = self.schema,
        ))
        .bind(&c.run.tenant)
        .bind(&c.run.id)
        .bind(&observation.operation)
        .bind(observation.generation.to_string())
        .bind(&observation.worker)
        .bind(&observation.digest)
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::reject_late_result", e))?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        self.commit(tx).await
    }

    async fn record_lookup_failure(
        &self,
        c: &Claim,
        id: &str,
        failure: LookupFailure,
        now: u64,
    ) -> Result<()> {
        self.tx(Scope::Attempt(&c.run, id, false), |s| {
            fence(s, c, now, false)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired {
                return Err(Error::Closed);
            }
            if !op.settled {
                op.lookup_failure = Some(failure);
            }
            Ok(())
        })
        .await
    }

    async fn observe_usage_receipt(
        &self,
        c: &Claim,
        id: &str,
        usage: Usage,
        now: u64,
    ) -> Result<()> {
        self.tx(Scope::Attempt(&c.run, id, false), |s| {
            let op = s.operations.get(id).ok_or(Error::NotFound)?;
            if get(s, &c.run)?.transcript_purged() {
                return Err(Error::Closed);
            }
            if !op.sent_by(c) {
                fence(s, c, now, false)?;
            }
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            op.observe_usage_receipt(usage)
        })
        .await
    }

    async fn observe_result(
        &self,
        c: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> Result<()> {
        result.validate_evidence()?;
        let observation = result.clone();
        let status = self.tx(Scope::Attempt(&c.run, id, false), |s| {
            fence(s, c, now, false)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired {
                return Err(Error::Closed);
            }
            if !op.accepts_result_update(&result)? {
                op.retain_additional_acceptance(&result)?;
                return Ok(());
            }
            op.validate_result_send()?;
            op.settlement_allowance(&result, now)?;
            if let ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } =
                &result
                && !op.usage_observations.contains(usage)
            {
                op.usage_observations.push(usage.clone());
            }
            op.retain_unsettled_result(result);
            if op.request.kind.uses_send_slot() {
                s.slots.remove(id);
            }
            Ok(())
        }).await;
        if status == Err(Error::OwnershipLost) {
            self.retain_late_result(c, id, &observation, now).await?;
        }
        status
    }
    async fn proven_unsent(&self, c: &Claim, id: &str, scope: &str, now: u64) -> Result<()> {
        self.tx(Scope::Attempt(&c.run, id, false), |s| {
            fence(s, c, now, true)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired {
                return Err(Error::Closed);
            }
            if op.superseded_by_outcome_retry
                || op.request.outcome_retry
                || (op.request.kind == OperationKind::Tool && op.accepted_external_id.is_some())
                || op.request.replay_scope() != Some(scope)
                || !op.request.recovery_until.is_some_and(|t| now < t)
            {
                return Err(Error::UsageUnknown);
            }
            if op.settled || op.usage_receipt.is_some() || op.saved_settlement_result()?.is_some() {
                return Err(Error::Conflict);
            }
            op.state = OperationState::Intent;
            op.send_generation = None;
            op.send_worker = None;
            op.replay_proof_generation = Some(c.generation);
            // The claim that holds the proof now holds the unsent attempt.
            let limit = op.body_admission.take().and_then(|old| old.limit);
            op.body_admission = Some(BodyAdmission {
                generation: c.generation,
                limit,
            });
            Ok(())
        })
        .await
    }
    async fn approval(
        &self,
        c: &Claim,
        id: &str,
        update: ApprovalUpdate,
        now: u64,
    ) -> Result<ApprovalEntry> {
        self.tx(Scope::Attempt(&c.run, id, false), |s| {
            let r = fence(s, c, now, matches!(update, ApprovalUpdate::Request { .. }))?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            op.update_approval(&r, c, update, now)?;
            op.approvals.last().cloned().ok_or(Error::Conflict)
        })
        .await
    }

    async fn abort_unsent(&self, c: &Claim, id: &str, now: u64) -> Result<ExternalResult> {
        self.abort_unsent_at_limit(c, id, now, CloseReason::Abandoned)
            .await
    }

    async fn abort_unsent_at_limit(
        &self,
        c: &Claim,
        id: &str,
        now: u64,
        reason: CloseReason,
    ) -> Result<ExternalResult> {
        self.tx(Scope::Settle(&c.run, id), |s| {
            let r = if matches!(
                reason,
                CloseReason::Abandoned | CloseReason::ToolPreparationRejected(_)
            ) {
                fence(s, c, now, false)?
            } else {
                settlement_owner(s, c)?
            };
            let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
            if old.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if old.retired {
                return Err(Error::Closed);
            }
            settle_before_body(s, &r, &old, now, &reason)
        })
        .await
    }
    async fn settle_expired(&self, run: &RunHandle, now: u64) -> Result<()> {
        self.sweep_before_body(&run.tenant, Some(run), now).await
    }

    async fn begin_with(
        &self,
        c: &Claim,
        request: DispatchRequest,
        options: ReservationOptions<'_>,
    ) -> Result<Operation> {
        if request.kind == OperationKind::ChildRun {
            return Err(Error::Invalid(
                "child admission requires admit_child".into(),
            ));
        }

        let request_kind = request.kind;
        let provider_quota_group = request.provider_quota_group.clone();
        let mut reclaimed = false;
        let (result, limit) = loop {
            let mut limit = None;
            let mut request = request.clone();
            let selected_request = request.clone();
            let stage = |s: &mut Ledger| {
                let now = options.now();
                let r = fence(s, c, now, true)?;
                if matches!(request.kind, OperationKind::Tool | OperationKind::Sandbox)
                    && !r.allows_phase_tool(&request.target)
                {
                    return Err(Error::PermissionDenied);
                }
                if s.operations
                    .values()
                    .any(|op| op.run == c.run && op.retired && op.request.key == request.key)
                {
                    return Err(Error::Closed);
                }
                let id = format!("{}:{}:{}", key(&c.run), request.key, request.attempt);
                // An attempt released by its worker was never sent: admit it again
                // in this transaction, under the present claim.
                let released = match s.operations.get(&id) {
                    Some(op) if op.released_by_worker() => {
                        if !op.matches_readmission(&request) {
                            return Err(Error::Conflict);
                        }
                        Some(op.clone())
                    }
                    Some(op) => {
                        return if options.matches_admission(op, request) {
                            Ok((op.clone(), None))
                        } else {
                            Err(Error::Conflict)
                        };
                    }
                    None => None,
                };
                let replaying = released
                    .as_ref()
                    .is_some_and(|op| op.replay_proof_generation.is_some());
                if let Some(proof) = &request.recovery_proof {
                    proof.validate(now)?;
                    if request
                        .recovery_until
                        .is_none_or(|until| until > proof.expires_at)
                    {
                        return Err(Error::Invalid("recovery deadline exceeds proof".into()));
                    }
                }
                let source = request
                    .extension
                    .as_ref()
                    .and_then(|extension| s.operations.get(&extension.source_operation));
                request.validate_extension_source(&c.run, source, now)?;
                limit = options.preparation_limit(&request, replaying);
                runtrell::budget::preparation_deadline(limit, now)?;
                if request.attempt == 0 {
                    return Err(Error::Invalid("attempt starts at one".into()));
                }
                if request.attempt == 1 && request.outcome_retry {
                    return Err(Error::Conflict);
                }
                if request.attempt > 1 && released.is_none() {
                    let previous = s
                        .operations
                        .values()
                        .find(|op| {
                            op.run == c.run
                                && op.request.key == request.key
                                && op.request.attempt == request.attempt - 1
                        })
                        .ok_or(Error::Conflict)?;
                    previous.validate_successor(&request)?;
                    if request.outcome_retry {
                        let id = previous.id.clone();
                        s.operations
                            .get_mut(&id)
                            .unwrap()
                            .superseded_by_outcome_retry = true;
                    }
                }
                let accounts = runtrell::budget::reservation_accounts(
                    &s.accounts,
                    &r.spec,
                    &request.shared_budget_accounts,
                )?;
                for id in &accounts {
                    s.accounts[id].admission(false)?;
                }
                options.quote_model(&s.accounts, &accounts, &r.spec.budget, &mut request)?;
                for id in &accounts {
                    s.accounts[id].can_reserve(&request)?;
                }
                let commit_fence = ReservationFence {
                    lease_until: r.owner.as_ref().ok_or(Error::OwnershipLost)?.lease_until,
                    deadline: r.spec.deadline,
                };
                acquire(
                    s,
                    SlotRequest {
                        key: id.clone(),
                        tenant: c.run.tenant.clone(),
                        run: c.run.id.clone(),
                        kind: request.kind,
                        provider_quota_group: request.provider_quota_group.clone(),
                    },
                )?;
                for id in &accounts {
                    let a = s.accounts.get_mut(id).unwrap();
                    a.reserved = a.reserved.checked_add(request.reserve)?;
                    a.reserve_quantities(&request)?;
                }
                // A release overwrites the zero-usage record of the attempt. One with a
                // proven replay keeps its sends and usage, so it is looked up again.
                let replayed = released
                    .as_ref()
                    .filter(|old| old.replay_proof_generation.is_some());
                let op = Operation {
                    approvals: released
                        .as_ref()
                        .map(Operation::readmitted_approvals)
                        .unwrap_or_default(),
                    id: id.clone(),
                    run: c.run.clone(),
                    retired: false,
                    superseded_by_outcome_retry: false,
                    releases: released
                        .as_ref()
                        .map_or(0, |old| old.releases.saturating_add(1)),
                    budget_accounts: accounts,
                    request,
                    state: OperationState::Intent,
                    result: None,
                    result_metadata_only: false,
                    usage_receipt: None,
                    settled: false,
                    unknown_usage: false,
                    send_generation: None,
                    send_worker: None,
                    send_count: replayed.map_or(0, |old| old.send_count),
                    body_admission: Some(options.body_admission(c)),
                    replay_proof_generation: replayed.and_then(|old| old.replay_proof_generation),
                    created_at: now,
                    finished_at: None,
                    usage_observations: replayed
                        .map(|old| old.usage_observations.clone())
                        .unwrap_or_default(),
                    unsettled_result: None,
                    accepted_external_id: None,
                    lookup_failure: None,
                    recovery: None,
                };
                s.operations.insert(id, op.clone());
                get_mut(s, &c.run)?.settlement = Progress::Pending;
                Ok((op, Some(commit_fence)))
            };
            let result = self
                .reserve_operation(c, &selected_request, &options, stage)
                .await;
            if reclaimed
                || !matches!(
                    result,
                    Err(Error::Backpressure | Error::ReservationDenied | Error::BudgetAtLimit)
                )
            {
                break (result, limit);
            }
            // Admission rolled back. Reclaim expired attempts before making the refusal final.
            // A candidate that cannot be settled leaves the refusal as the answer.
            let _ = self
                .sweep_before_body(&c.run.tenant, None, options.now())
                .await;
            reclaimed = true;
        };
        if result == Err(Error::Backpressure) {
            let now = options.now();
            let deadline = runtrell::budget::preparation_deadline(limit, now)?;
            self.remember_capacity_wait(
                c,
                request_kind,
                provider_quota_group.as_deref(),
                deadline,
                now,
            )
            .await?;
        }
        if result == Err(Error::ReservationDenied) {
            self.tx(Scope::Run(&c.run, Mode::Budget), |s| {
                let r = fence(s, c, options.now(), true)?;
                if r.spec.budget == ReservationPolicy::EndAccount {
                    s.accounts
                        .get_mut(&r.spec.account)
                        .ok_or(Error::NotFound)?
                        .exhausted = true;
                }
                Ok(())
            })
            .await?;
        }
        result
    }
    async fn save_model_recovery_proof(
        &self,
        c: &Claim,
        id: &str,
        proof: RecoveryProof,
        now: u64,
    ) -> Result<Operation> {
        self.tx(Scope::Attempt(&c.run, id, false), |s| {
            fence(s, c, now, true)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            op.set_model_recovery_proof(c, proof, now)?;
            Ok(op.clone())
        })
        .await
    }
    async fn list_operations(&self, h: &RunHandle) -> Result<Vec<Operation>> {
        self.operations(h).await
    }
    async fn operation(&self, h: &RunHandle, k: &str) -> Result<Option<Operation>> {
        self.read(Scope::Logical(h, k), |s| {
            get(s, h)?;
            Ok(s.operations
                .values()
                .filter(|o| o.run == *h && !o.retired && o.request.key == k)
                .max_by_key(|o| o.request.attempt)
                .cloned())
        })
        .await
    }
    async fn mark_pending_send(
        &self,
        c: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        limit: Option<(u64, String)>,
    ) -> Result<()> {
        self.mark_send(
            c,
            id,
            approval,
            now,
            BodyAdmission {
                generation: c.generation,
                limit,
            },
        )
        .await
    }

    async fn begin_body(
        &self,
        c: &Claim,
        id: &str,
        clock: &(dyn Fn() -> Result<u64> + Sync),
    ) -> Result<()> {
        self.tx(Scope::Settle(&c.run, id), |s| {
            let now = clock()?;
            let run = get(s, &c.run)?.clone();
            let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
            if old.run != c.run || old.send_generation != Some(c.generation) {
                return Err(Error::OwnershipLost);
            }
            if old.settled
                || old.retired
                || old.state != OperationState::Sent
                || old.body_admission.is_none()
            {
                return Err(Error::Closed);
            }
            if let Some(reason) = old.body_admission_failure(&run, now) {
                if old.before_body() {
                    settle_before_body(s, &run, &old, now, &reason)?;
                }
                return Ok(Err(reason.gate_error()));
            }
            if let Err(error) = fence(s, c, now, true) {
                if old.before_body() && error != Error::OwnershipLost {
                    settle_before_body(s, &run, &old, now, &CloseReason::Abandoned)?;
                }
                return Ok(Err(error));
            }
            s.operations
                .get_mut(id)
                .ok_or(Error::NotFound)?
                .body_admission = None;
            Ok(Ok(()))
        })
        .await?
    }

    async fn settle_storage_limit(&self, c: &Claim, id: &str, now: u64) -> Result<()> {
        match self.record_attempt(c, id, None, now).await {
            Ok(()) | Err(Error::UsageUnknown) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn record(&self, c: &Claim, id: &str, result: ExternalResult, now: u64) -> Result<()> {
        self.record_attempt(c, id, Some(result), now).await
    }
    async fn owner_receipt(&self, key: &str) -> Result<Option<OwnerReceipt>> {
        let value: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT receipt FROM {}.owner_receipts WHERE key=$1",
            self.schema
        ))
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| storage("PgStore::owner_receipt", e))?;
        value.map(decode).transpose()
    }
    async fn resume_held(
        &self,
        run: &RunHandle,
        expected_revision: u64,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::resume_held", e))?;
        let receipt = self
            .resume_held_in(&mut tx, run, expected_revision, command, now)
            .await?;
        self.commit(tx).await?;
        Ok(receipt)
    }
    async fn settle_recovered(
        &self,
        run: &RunHandle,
        id: &str,
        recovery: SettlementRecovery,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::settle_recovered", e))?;
        let receipt = self
            .settle_recovered_in(&mut tx, run, id, recovery, command, now)
            .await?;
        self.commit(tx).await?;
        Ok(receipt)
    }
}
impl Scheduler for PgStore {
    async fn acquire(&self, r: SlotRequest) -> Result<()> {
        let key = r.key.clone();
        let run = RunHandle {
            tenant: r.tenant.clone(),
            id: r.run.clone(),
        };
        self.tx(Scope::Slot(&key, Some(&run)), |s| acquire(s, r))
            .await
    }
    async fn release_slot(&self, key: &str) -> Result<()> {
        self.tx(Scope::Slot(key, None), |s| {
            if s.operations.get(key).is_some_and(|o| !o.settled) {
                return Err(Error::UsageUnknown);
            }
            s.slots.remove(key);
            Ok(())
        })
        .await
    }
    async fn enqueue(&self, e: QueueEntry) -> Result<()> {
        if e.scheduling.weight == 0 {
            return Err(Error::Invalid("queue weight".into()));
        }
        let guard = e.clone();
        self.tx(Scope::Queue(&guard), |s| {
            s.queue.push_back(e);
            Ok(())
        })
        .await
    }
    async fn dequeue(&self, now: u64) -> Result<Option<QueueEntry>> {
        self.take_queue(now).await
    }
}

impl PgStore {
    /// Stages idempotent admission, including queue permits and parent constraints.
    /// The host owns the outer commit; an error rolls this call back to its savepoint.
    pub async fn start_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        spec: RunSpec,
    ) -> Result<RunHandle> {
        self.tx_in(tx, Scope::Start(&spec.clone()), |s| start(s, spec, false))
            .await
    }
    /// Stages atomic child admission in the host transaction. Commit belongs to the host.
    pub async fn admit_child_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        c: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> Result<RunHandle> {
        let mut tx = sqlx::Acquire::begin(&mut *tx)
            .await
            .map_err(|e| storage("child admission", e))?;
        let child = self
            .tx_in(
                &mut tx,
                Scope::Child(&c.run, operation_key, &spec.clone()),
                |s| {
                    let parent = fence(s, c, now, false)?;
                    admit_child(s, c, operation_key, spec, &parent, now)
                },
            )
            .await?;
        self.register_service_child(&mut tx, &c.run, &child, now)
            .await?;
        tx.commit()
            .await
            .map_err(|e| storage("child admission", e))?;
        Ok(child)
    }
    /// Stages a fenced non-success terminal transition, preserving unsettled work.
    /// The host owns the outer commit; an error rolls this call back to its savepoint.
    pub async fn terminate_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        c: &Claim,
        t: Terminal,
        now: u64,
    ) -> Result<()> {
        let mode = if matches!(t, Terminal::DeadlineReached | Terminal::BudgetReached(_)) {
            Mode::Tree
        } else {
            Mode::Close
        };
        self.tx_in(tx, Scope::Run(&c.run, mode), |s| {
            let run = fence(s, c, now, false)?;
            if t == Terminal::Succeeded {
                return Err(Error::Invalid("requires finalizer".into()));
            }
            let cascade = run.phase.is_some()
                || matches!(t, Terminal::DeadlineReached | Terminal::BudgetReached(_));
            let mut pending = vec![c.run.clone()];
            while let Some(h) = pending.pop() {
                if cascade {
                    pending.extend(
                        s.runs
                            .values()
                            .filter(|r| r.spec.parent.as_ref() == Some(&h))
                            .map(|r| r.handle.clone()),
                    );
                }
                if h != c.run && matches!(get(s, &h)?.state, RunState::Terminal(_)) {
                    continue;
                }
                let r = get_mut(s, &h)?;
                if !matches!(r.state, RunState::Terminal(_)) {
                    r.state = RunState::Terminal(t.clone());
                    r.revision += 1;
                }
                settle_run_before_body(s, &h, now)?;
                let outstanding = s
                    .operations
                    .values()
                    .any(|op| op.run == h && !op.settled && !op.before_body())
                    || s.retained_effects.contains(&h);
                let r = get_mut(s, &h)?;
                if outstanding {
                    r.stop = Progress::Pending;
                    r.cleanup = Progress::Pending;
                }
                s.queue.retain(|e| e.key != key(&h));
            }
            Ok(())
        })
        .await
    }
    /// Stages successful completion after the normal fencing and receipt checks.
    /// The host owns the outer commit; an error rolls this call back to its savepoint.
    pub async fn finalize_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        c: &Claim,
        completion: Completion,
        now: u64,
    ) -> Result<()> {
        self.tx_in(tx, Scope::Run(&c.run, Mode::Finalize), |s| {
            let r = fence(s, c, now, false)?;
            if r.matches_completion(&completion) {
                return Ok(());
            }
            let r = fence(s, c, now, true)?;
            if r.next_phase().is_some() {
                return Err(Error::Conflict);
            }
            if s.phase_children_pending {
                return Err(Error::Pending("external reconciliation".into()));
            }
            if phase_child_admissions_pending(&r, s.operations.values()) {
                return Err(Error::Pending("external reconciliation".into()));
            }
            for id in ancestors(s, &r.spec.account)? {
                s.accounts[&id].admission(true)?;
            }
            check_completion_operations(&s.operations, &r)?;
            let v = &completion.receipt;
            if !v.passed
                || v.hash != digest(&completion.output)
                || v.basis_revision != r.spec.basis_revision
                || v.config_version != r.spec.config_version
                || v.validator != r.spec.validator
                || v.validator_version != r.spec.validator_version
            {
                return Err(Error::Conflict);
            }
            if let Some(id) = &r.spec.session {
                let session = s
                    .sessions
                    .get_mut(&session_key(&r.spec.tenant, id))
                    .ok_or(Error::Conflict)?;
                if session.1 != r.spec.context_revision {
                    return Err(Error::Conflict);
                }
                session.1 += 1;
            }
            let request_digest = if r.spec.transcript.purges_success() {
                for op in s.operations.values_mut().filter(|o| o.run == c.run) {
                    op.clear_transcript();
                }
                Some({
                    let spec = s.requests.get_mut(&key(&c.run)).ok_or(Error::Conflict)?;
                    let hash = r
                        .phase_request_digest()
                        .map_or_else(|| digest(&json!(spec)), str::to_owned);
                    spec.clear_transcript();
                    hash
                })
            } else {
                None
            };
            get_mut(s, &c.run)?.confirm_completion(completion, request_digest, now);
            Ok(())
        })
        .await
    }
    /// Settle a terminal Run whose remaining sends are stateless models.
    ///
    /// The worker uses the database clock and checks the persisted lease,
    /// operation kinds and accepted external IDs in the settlement transaction.
    /// Physical cleanup and uncertain external work still require evidence.
    pub async fn settle_terminal_stateless_models(&self, handle: &RunHandle) -> Result<()> {
        let mut tx = self.execution_write().await?;
        let now = crate::persistence::reservation_clock(&mut *tx).await?;
        self.write_scoped(&mut tx, Scope::Run(handle, Mode::SettleClose), |s| {
            let mut run = get(s, handle)?.clone();
            if !matches!(run.state, RunState::Terminal(_))
                || matches!(run.settlement, Progress::Confirmed | Progress::NotRequired)
            {
                return Ok(());
            }
            if run
                .owner
                .as_ref()
                .is_some_and(|owner| now < owner.lease_until)
            {
                return Err(Error::Pending("terminal model lease".into()));
            }
            let mut pending = s
                .operations
                .values()
                .filter(|op| op.run == *handle && !op.settled)
                .peekable();
            let cleaned = run.stop == Progress::Confirmed && run.cleanup == Progress::Confirmed;
            if pending.peek().is_none()
                || pending.any(|op| {
                    !matches!(
                        op.request.kind,
                        OperationKind::Model | OperationKind::Compaction
                    )
                })
                || (!cleaned
                    && (s.retained_effects.contains(handle)
                        || run.pending_phase().is_some()
                        || matches!(run.delivery, Delivery::Accepted(_) | Delivery::Unknown)))
            {
                return Err(Error::Pending("terminal model cleanup".into()));
            }
            run.stop = Progress::Confirmed;
            run.cleanup = Progress::Confirmed;
            close_run_reservations(s, run, now)
        })
        .await?;
        self.commit(tx).await
    }

    /// Stages a new account with an immutable policy and optional parent.
    /// The host owns the outer commit; an error rolls this call back to its savepoint.
    pub async fn create_account_with_policy_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
        policy: AccountPolicy,
    ) -> Result<String> {
        policy.validate()?;
        let id = uuid::Uuid::new_v4().to_string();
        use sqlx::Acquire as _;
        let mut stage = tx
            .begin()
            .await
            .map_err(|error| storage("PgStore::create_budget_account", error))?;
        sqlx::Executor::execute(&mut *stage, crate::execution::WRITE_SETTINGS)
            .await
            .map_err(|error| storage("PgStore::create_budget_account", error))?;
        let inserted: bool = sqlx::query_scalar(&format!(
            "SELECT {}.create_budget_account($1,$2,$3,$4,$5)",
            self.schema
        ))
        .bind(&id)
        .bind(tenant)
        .bind(parent.as_deref())
        .bind(json!(limit))
        .bind(json!(policy))
        .fetch_one(&mut *stage)
        .await
        .map_err(|error| storage("PgStore::create_budget_account", error))?;
        if !inserted {
            return Err(Error::PermissionDenied);
        }
        stage
            .commit()
            .await
            .map_err(|error| storage("PgStore::create_budget_account", error))?;
        Ok(id)
    }
    /// Stages an account using the default policy; the host commits the transaction.
    pub async fn create_account_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
    ) -> Result<String> {
        self.create_account_with_policy_in(tx, tenant, limit, parent, AccountPolicy::default())
            .await
    }
    /// Locks an account and its ancestors in ID order in the host transaction.
    /// Returns the stored policy, limit and balances without changing them.
    /// The lock lasts until the outer commit/rollback. Acquire existing session/Run
    /// locks first; only independent admission may follow an account-first lock.
    /// See `docs/design/postgres.md` for the transaction-wide lock order.
    pub async fn lock_account_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: &str,
        id: &str,
    ) -> Result<Account> {
        use sqlx::Acquire as _;
        let mut stage = tx
            .begin()
            .await
            .map_err(|error| storage("PgStore::lock_budget_account", error))?;
        sqlx::Executor::execute(&mut *stage, crate::execution::WRITE_SETTINGS)
            .await
            .map_err(|error| storage("PgStore::lock_budget_account", error))?;
        let value: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT {}.lock_budget_account($1,$2)",
            self.schema
        ))
        .bind(id)
        .bind(tenant)
        .fetch_one(&mut *stage)
        .await
        .map_err(|error| storage("PgStore::lock_budget_account", error))?;
        if let Some(value) = value {
            let account = decode(value)?;
            stage
                .commit()
                .await
                .map_err(|error| storage("PgStore::lock_budget_account", error))?;
            return Ok(account);
        }
        let exists: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT FROM {}.budget_accounts WHERE id=$1)",
            self.schema
        ))
        .bind(id)
        .fetch_one(&mut *stage)
        .await
        .map_err(|error| storage("PgStore::lock_budget_account", error))?;
        Err(if exists {
            Error::PermissionDenied
        } else {
            Error::NotFound
        })
    }
}
