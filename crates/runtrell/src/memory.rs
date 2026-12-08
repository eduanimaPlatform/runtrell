// SPDX-License-Identifier: Apache-2.0
//! Shared-instance atomic reference adapter. No disk persistence or process durability.
use crate::models::{AllowanceDebit, AllowanceLedger};
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
#[derive(Clone)]
pub struct MemoryStore {
    inner: Arc<Mutex<Ledger>>,
    capacity: Capacity,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct Ledger {
    runs: BTreeMap<String, RunRecord>,
    accounts: BTreeMap<String, Account>,
    #[serde(default)]
    transcript_requests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    allowances: BTreeMap<String, AllowancePeriod>,
    operations: BTreeMap<String, Operation>,
    owner_receipts: BTreeMap<String, OwnerReceipt>,
    sessions: BTreeMap<String, (u64, u64)>,
    #[serde(skip)]
    slots: BTreeMap<String, SlotRequest>,
    #[serde(skip)]
    queue: VecDeque<QueueEntry>,
    last_tenant: Option<String>,
    priority_streak: usize,
    #[serde(skip)]
    fail_next: bool,
}
#[derive(Clone, Serialize, Deserialize)]
struct AllowancePeriod {
    limit: u64,
    consumed: u64,
    receipts: BTreeMap<String, (u64, u64)>,
}

impl AllowanceLedger for MemoryStore {
    async fn consume_allowance(&self, debit: &AllowanceDebit) -> Result<u64> {
        self.tx(|state| state.consume_allowance(debit, false))
    }
}

impl Ledger {
    fn consume_allowance(&mut self, debit: &AllowanceDebit, require_new: bool) -> Result<u64> {
        debit.validate()?;
        let key = serde_json::to_string(&(&debit.allowance, &debit.scope, &debit.period))
            .map_err(|_| Error::Storage)?;
        let period = self
            .allowances
            .entry(key)
            .or_insert_with(|| AllowancePeriod {
                limit: debit.limit,
                consumed: 0,
                receipts: BTreeMap::new(),
            });
        if period.limit != debit.limit {
            return Err(Error::Conflict);
        }
        if let Some(&(quantity, included)) = period.receipts.get(&debit.receipt) {
            return if !require_new && quantity == debit.quantity {
                Ok(included)
            } else {
                Err(Error::Conflict)
            };
        }
        let included = debit.quantity.min(period.limit - period.consumed);
        period.consumed += included;
        period
            .receipts
            .insert(debit.receipt.clone(), (debit.quantity, included));
        Ok(included)
    }
}
impl Default for MemoryStore {
    fn default() -> Self {
        Self::new(Capacity::default())
    }
}
impl MemoryStore {
    pub fn new(capacity: Capacity) -> Self {
        let store = Self {
            inner: Arc::new(Mutex::new(Ledger::default())),
            capacity,
        };
        #[cfg(any(test, feature = "test-support"))]
        {
            let observer = store.clone();
            crate::test_outcomes::track_store(None, || async move {
                observer
                    .read(|ledger| {
                        Ok(ledger
                            .runs
                            .values()
                            .map(|run| {
                                let operations = ledger
                                    .operations
                                    .values()
                                    .filter(|op| op.run == run.handle)
                                    .cloned();
                                crate::test_outcomes::observe(
                                    run.handle.clone(),
                                    run.spec.request_key.clone(),
                                    &run.state,
                                    operations,
                                )
                            })
                            .collect())
                    })
                    .expect("read test outcome ledger")
            });
        }
        store
    }
    /// Fail the next mutation before its commit. Reads do not consume the fault.
    pub fn fail_next_write(&self) {
        self.inner.lock().unwrap().fail_next = true;
    }
    fn read<R>(&self, f: impl FnOnce(&Ledger) -> Result<R>) -> Result<R> {
        {
            let state = self.inner.lock().map_err(|_| Error::Storage)?;
            f(&state)
        }
    }
    fn tx<R>(&self, f: impl FnOnce(&mut Ledger) -> Result<R>) -> Result<R> {
        let mut state = self.inner.lock().map_err(|_| Error::Storage)?;
        if state.fail_next {
            state.fail_next = false;
            return Err(Error::Storage);
        }
        let mut staged = state.clone();
        let result = f(&mut staged)?;
        *state = staged;
        Ok(result)
    }
    /// Test fixture only: updates evidence revision without changing a completed result.
    pub async fn revise_basis(&self, run: &RunHandle, expected: u64, new: u64) -> Result<()> {
        self.tx(|s| {
            let r = get_mut(s, run)?;
            if r.spec.basis_revision != expected {
                return Err(Error::Conflict);
            }
            r.spec.basis_revision = new;
            r.revision += 1;
            Ok(())
        })
    }
    /// Test inspection of the independently recorded lifetime states.
    pub async fn operations(&self, run: &RunHandle) -> Result<Vec<Operation>> {
        self.read(|s| {
            get(s, run)?;
            Ok(s.operations
                .values()
                .filter(|o| o.run == *run)
                .cloned()
                .collect())
        })
    }
    pub async fn slot_count(&self, kind: OperationKind) -> usize {
        self.inner
            .lock()
            .unwrap()
            .slots
            .values()
            .filter(|s| s.kind == kind)
            .count()
    }
    pub async fn queue_len(&self) -> usize {
        self.inner.lock().unwrap().queue.len()
    }
    /// Fenced proof-based replay. The original attempt and reservation remain unchanged.
    pub async fn proven_unsent(
        &self,
        claim: &Claim,
        id: &str,
        scope: &str,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
            fence(s, claim, now, true)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != claim.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired {
                return Err(Error::Closed);
            }
            if op.superseded_by_outcome_retry
                || op.request.outcome_retry
                || op.request.replay_scope() != Some(scope)
                || !op.request.recovery_until.is_some_and(|t| now < t)
            {
                return Err(Error::UsageUnknown);
            }
            if op.settled || op.saved_settlement_result()?.is_some() {
                return Err(Error::Conflict);
            }
            op.state = OperationState::Intent;
            op.send_generation = None;
            op.replay_proof_generation = Some(claim.generation);
            Ok(())
        })
    }
}
fn key(h: &RunHandle) -> String {
    format!("{}:{}", h.tenant, h.id)
}
fn session_key(tenant: &str, id: &str) -> String {
    format!("{}:{tenant}{id}", tenant.len())
}
fn get<'a>(s: &'a Ledger, h: &RunHandle) -> Result<&'a RunRecord> {
    s.runs
        .get(&key(h))
        .filter(|r| r.handle == *h)
        .ok_or(Error::NotFound)
}
fn get_mut<'a>(s: &'a mut Ledger, h: &RunHandle) -> Result<&'a mut RunRecord> {
    s.runs
        .get_mut(&key(h))
        .filter(|r| r.handle == *h)
        .ok_or(Error::NotFound)
}
fn fence(s: &Ledger, c: &Claim, now: u64, new_work: bool) -> Result<RunRecord> {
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
fn ancestors(s: &Ledger, id: &str) -> Result<Vec<String>> {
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
fn acquire(s: &mut Ledger, cap: &Capacity, req: SlotRequest) -> Result<()> {
    if let Some(old) = s.slots.get(&req.key) {
        return if old == &req {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    let global = s.slots.values().filter(|r| r.kind == req.kind).count();
    let tenant = s
        .slots
        .values()
        .filter(|r| r.kind == req.kind && r.tenant == req.tenant)
        .count();
    let run = s
        .slots
        .values()
        .filter(|r| r.kind == req.kind && r.tenant == req.tenant && r.run == req.run)
        .count();
    let quota_full = req.provider_quota_group.as_ref().is_some_and(|group| {
        let limit = cap.provider_quota.get(group).copied().unwrap_or(0);
        s.slots
            .values()
            .filter(|slot| slot.provider_quota_group.as_ref() == Some(group))
            .count()
            >= limit
    });
    if quota_full
        || global >= *cap.global.get(&req.kind).unwrap_or(&0)
        || tenant >= *cap.tenant.get(&req.kind).unwrap_or(&0)
        || run >= *cap.run.get(&req.kind).unwrap_or(&0)
    {
        return Err(Error::Backpressure);
    }
    s.slots.insert(req.key.clone(), req);
    Ok(())
}
fn refresh_settlement(s: &mut Ledger, h: &RunHandle) {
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
fn start(
    s: &mut Ledger,
    capacity: &Capacity,
    mut spec: RunSpec,
    admitted_child: bool,
) -> Result<RunHandle> {
    if !admitted_child
        && let Some(parent) = &spec.parent
        && get(s, parent)?.phase.is_some()
    {
        return Err(Error::Invalid("phased children require admit_child".into()));
    }
    let original_digest = (spec.transcript == TranscriptPolicy::PurgeOnSuccess)
        .then(|| digest(&serde_json::json!(spec)));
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
    if let Some(old) = s.runs.values().find(|r| {
        r.spec.tenant == spec.tenant
            && r.spec.principal == spec.principal
            && r.spec.request_key == spec.request_key
    }) {
        return if old.matches_purged_request(&spec)
            || (old.phase.is_none() && !old.transcript_purged() && old.spec == spec)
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
    if s.queue.len() >= capacity.queue
        || s.queue.iter().filter(|q| q.tenant == spec.tenant).count() >= capacity.tenant_queue
    {
        return Err(Error::Backpressure);
    }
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
    if let Some(hash) = original_digest {
        s.transcript_requests.insert(key(&h), hash);
    }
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
fn check_phase_children(s: &Ledger, run: &RunRecord) -> Result<()> {
    if run.phase.is_some() {
        let mut parents = vec![&run.handle];
        while let Some(parent) = parents.pop() {
            for child in s
                .runs
                .values()
                .filter(|r| r.spec.parent.as_ref() == Some(parent))
            {
                if !child.child_ready() {
                    return Err(Error::Pending("external reconciliation".into()));
                }
                parents.push(&child.handle);
            }
        }
    }
    Ok(())
}

fn child_spec(run: &RunHandle, operation_key: &str, spec: &RunSpec, parent: &RunSpec) -> RunSpec {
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
    capacity: &Capacity,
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
    budget_open(s, &parent.spec.account)?;
    for account in ancestors(s, &parent.spec.account)? {
        s.accounts[&account].can_reserve(&request)?;
    }
    acquire(
        s,
        capacity,
        SlotRequest {
            provider_quota_group: None,
            key: id.clone(),
            tenant: c.run.tenant.clone(),
            run: c.run.id.clone(),
            kind: OperationKind::ChildRun,
        },
    )?;
    let child = start(
        s,
        capacity,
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
            request,
            state: OperationState::Accepted,
            result: Some(ExternalResult::Accepted {
                external_id: child.id.clone(),
            }),
            settled: false,
            unknown_usage: false,
            send_generation: None,
            send_count: 0,
            replay_proof_generation: None,
            created_at: now,
            finished_at: None,
            usage_observations: vec![],
            unsettled_result: None,
            lookup_failure: None,
            recovery: None,
        },
    );
    get_mut(s, &c.run)?.settlement = Progress::Pending;
    Ok(child)
}
impl MemoryStore {
    async fn cancel_run(
        &self,
        h: &RunHandle,
        reason: &str,
        claim: Option<(&Claim, u64)>,
    ) -> Result<()> {
        self.tx(|s| {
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
                    .any(|o| o.run == h && !o.settled && !o.abortable_on_cancel());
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
    }
}
impl RunStore for MemoryStore {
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
        self.tx(|s| {
            let mut run = fence(s, c, now, true)?;
            for id in ancestors(s, &run.spec.account)? {
                s.accounts[&id].admission(true)?;
            }
            check_phase_children(s, &run)?;
            retire_phase_operations(&mut s.operations, &run)?;
            run.seal_phase(expected, output, receipt, now)?;
            for receipt in s
                .owner_receipts
                .values_mut()
                .filter(|receipt| receipt.run == c.run)
            {
                receipt.clear_transcript();
            }
            s.slots
                .remove(&format!("active:{}:{}", c.run.tenant, c.run.id));
            let key = key(&c.run);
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
    }

    async fn open_phase(
        &self,
        c: &Claim,
        expected: u64,
        input: PhaseInput,
        now: u64,
    ) -> Result<RunRecord> {
        self.tx(|s| {
            fence(s, c, now, false)?;
            let run = get_mut(s, &c.run)?;
            run.open_phase(expected, input, now)?;
            Ok(run.clone())
        })
    }

    fn supports_transcript_purge(&self) -> bool {
        true
    }

    async fn renew(&self, c: &Claim, now: u64, lease: u64) -> Result<RenewOutcome> {
        self.tx(|s| get_mut(s, &c.run)?.renew_claim(c, now, lease))
    }
    async fn find_request(&self, spec: &RunSpec) -> Result<Option<RunHandle>> {
        self.read(|s| {
            let old = s.runs.values().find(|r| {
                r.spec.tenant == spec.tenant
                    && r.spec.principal == spec.principal
                    && r.spec.request_key == spec.request_key
            });
            match old {
                Some(r)
                    if r.matches_purged_request(spec)
                        || (r.phase.is_none() && !r.transcript_purged() && r.spec == *spec) =>
                {
                    Ok(Some(r.handle.clone()))
                }
                Some(_) => Err(Error::Conflict),
                None => Ok(None),
            }
        })
    }
    async fn start(&self, spec: RunSpec) -> Result<RunHandle> {
        self.tx(|s| start(s, &self.capacity, spec, false))
    }
    async fn admit_child(
        &self,
        c: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> Result<RunHandle> {
        self.tx(|s| {
            let parent = fence(s, c, now, false)?;
            admit_child(s, &self.capacity, c, operation_key, spec, &parent, now)
        })
    }
    async fn get(&self, h: &RunHandle) -> Result<RunRecord> {
        self.read(|s| Ok(get(s, h)?.clone()))
    }
    async fn claim(&self, h: &RunHandle, worker: &str, now: u64, lease: u64) -> Result<Claim> {
        self.tx(|s| {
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
                &self.capacity,
                SlotRequest {
                    provider_quota_group: None,
                    key: format!("active:{}:{}", h.tenant, h.id),
                    tenant: h.tenant.clone(),
                    run: h.id.clone(),
                    kind: OperationKind::Run,
                },
            )?;
            Ok(c)
        })
    }
    async fn check(&self, c: &Claim, now: u64, new: bool) -> Result<RunRecord> {
        self.read(|s| fence(s, c, now, new))
    }
    async fn checkpoint(&self, c: &Claim, expected: u64, cp: Checkpoint, now: u64) -> Result<()> {
        self.tx(|s| {
            fence(s, c, now, true)?;
            let r = get_mut(s, &c.run)?;
            if cp.schema != 1 {
                return Err(Error::Unsupported("checkpoint schema".into()));
            }
            if r.revision != expected {
                return Err(Error::Conflict);
            }
            r.checkpoint = Some(cp);
            r.revision += 1;
            Ok(())
        })
    }
    async fn cancel(&self, h: &RunHandle, reason: &str) -> Result<()> {
        self.cancel_run(h, reason, None).await
    }
    async fn cancel_claim(&self, claim: &Claim, reason: &str, now: u64) -> Result<()> {
        self.cancel_run(&claim.run, reason, Some((claim, now)))
            .await
    }
    async fn terminate(&self, c: &Claim, t: Terminal, now: u64) -> Result<()> {
        self.tx(|s| {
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
                let outstanding = s.operations.values().any(|op| op.run == h && !op.settled);
                let r = get_mut(s, &h)?;
                if !matches!(r.state, RunState::Terminal(_)) {
                    r.state = RunState::Terminal(t.clone());
                    r.revision += 1;
                }
                if outstanding {
                    r.stop = Progress::Pending;
                    r.cleanup = Progress::Pending;
                }
                s.queue.retain(|e| e.key != key(&h));
            }
            Ok(())
        })
    }
    async fn finalize(&self, c: &Claim, completion: Completion, now: u64) -> Result<()> {
        self.tx(|s| {
            let r = fence(s, c, now, false)?;
            if r.matches_completion(&completion) {
                return Ok(());
            }
            let r = fence(s, c, now, true)?;
            if r.next_phase().is_some() {
                return Err(Error::Conflict);
            }
            check_phase_children(s, &r)?;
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
            let request_digest = if r.spec.transcript == TranscriptPolicy::PurgeOnSuccess {
                for op in s.operations.values_mut().filter(|o| o.run == c.run) {
                    op.clear_transcript();
                }
                Some(
                    s.transcript_requests
                        .remove(&key(&c.run))
                        .ok_or(Error::Conflict)?,
                )
            } else {
                None
            };
            get_mut(s, &c.run)?.confirm_completion(completion, request_digest, now);
            Ok(())
        })
    }
    async fn wait(&self, c: &Claim, reason: &str, now: u64) -> Result<()> {
        self.tx(|s| {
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
    }
    async fn cleanup(&self, c: &Claim, stop: Progress, cleanup: Progress, now: u64) -> Result<()> {
        self.tx(|s| {
            fence(s, c, now, false)?;
            let r = get_mut(s, &c.run)?;
            if r.cancellation_status() != Some(CancellationStatus::StopConfirmed) {
                r.stop = stop;
            }
            r.cleanup = cleanup;
            r.revision += 1;
            Ok(())
        })
    }
}
impl BudgetAuthority for MemoryStore {
    async fn exhaust(&self, c: &Claim, now: u64) -> Result<()> {
        self.tx(|s| {
            let r = fence(s, c, now, false)?;
            s.accounts
                .get_mut(&r.spec.account)
                .ok_or(Error::NotFound)?
                .exhausted = true;
            Ok(())
        })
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
        self.tx(|s| {
            policy.validate()?;
            if let Some(id) = &parent {
                let a = s.accounts.get(id).ok_or(Error::NotFound)?;
                if a.tenant != tenant && a.tenant != "*" {
                    return Err(Error::PermissionDenied);
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            s.accounts.insert(
                id.clone(),
                Account {
                    id: id.clone(),
                    tenant: tenant.into(),
                    parent,
                    limit,
                    reserved: Amount::default(),
                    used: Amount::default(),
                    unknown: 0,
                    exhausted: false,
                    warnings: [0, 0],
                    policy,
                    quantity_reserved: BTreeMap::new(),
                    quantity_used: BTreeMap::new(),
                    quantity_warnings: BTreeMap::new(),
                },
            );
            Ok(id)
        })
    }
    async fn account(&self, id: &str) -> Result<Account> {
        self.read(|s| s.accounts.get(id).cloned().ok_or(Error::NotFound))
    }
    async fn finalization_allowed(&self, c: &Claim, now: u64) -> Result<()> {
        self.read(|s| {
            let r = fence(s, c, now, true)?;
            for id in ancestors(s, &r.spec.account)? {
                s.accounts[&id].admission(true)?;
            }
            Ok(())
        })
    }
    async fn remaining(&self, c: &Claim, now: u64) -> Result<Amount> {
        self.read(|s| {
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
    }
    async fn warnings(&self, c: &Claim, now: u64) -> Result<Vec<Warning>> {
        self.tx(|s| {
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
    }
}
impl MemoryStore {
    async fn mark_send(&self, c: &Claim, id: &str, approval: Option<&str>, now: u64) -> Result<()> {
        self.tx(|s| {
            let r = fence(s, c, now, true)?;
            let op = s.operations.get(id).ok_or(Error::NotFound)?;
            op.validate_approval_send(c, approval, now)?;
            if approval.is_some() {
                budget_open(s, &r.spec.account)?;
            }
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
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
            op.state = OperationState::Sent;
            op.send_generation = Some(c.generation);
            op.send_count = op.send_count.checked_add(1).ok_or(Error::Conflict)?;
            if op.request.kind.uses_send_slot() && !s.slots.contains_key(id) {
                let slot = SlotRequest {
                    key: id.to_owned(),
                    tenant: c.run.tenant.clone(),
                    run: c.run.id.clone(),
                    kind: op.request.kind,
                    provider_quota_group: op.request.provider_quota_group.clone(),
                };
                acquire(s, &self.capacity, slot)?;
            }
            Ok(())
        })
    }
}
impl OperationStore for MemoryStore {
    async fn defer_unsent(
        &self,
        c: &Claim,
        id: &str,
        prior_send_count: u32,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
            fence(s, c, now, false)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            op.defer_unsent(c, prior_send_count)?;
            s.slots.remove(id);
            Ok(())
        })
    }

    async fn record_lookup_failure(
        &self,
        c: &Claim,
        id: &str,
        failure: LookupFailure,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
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
    }

    async fn observe_result(
        &self,
        c: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> Result<()> {
        result.validate_evidence()?;
        self.tx(|s| {
            fence(s, c, now, false)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired {
                return Err(Error::Closed);
            }
            if !op.settled {
                op.validate_result_send()?;
                op.settlement_allowance(&result, now)?;
            }
            if op.settled {
                return if op.result.as_ref() == Some(&result) {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                };
            }
            if let Some(saved) = op.saved_settlement_result()?
                && saved != &result
            {
                return Err(Error::Conflict);
            }
            if let ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } =
                &result
                && !op.usage_observations.contains(usage)
            {
                op.usage_observations.push(usage.clone());
            }
            if matches!(
                result,
                ExternalResult::Applied { .. } | ExternalResult::Failed { .. }
            ) || op.unsettled_result.is_none()
            {
                op.unsettled_result = Some(result);
            }
            if op.request.kind.uses_send_slot() {
                s.slots.remove(id);
            }
            Ok(())
        })
    }
    async fn proven_unsent(&self, c: &Claim, id: &str, scope: &str, now: u64) -> Result<()> {
        MemoryStore::proven_unsent(self, c, id, scope, now).await
    }
    async fn approval(
        &self,
        c: &Claim,
        id: &str,
        update: ApprovalUpdate,
        now: u64,
    ) -> Result<ApprovalEntry> {
        self.tx(|s| {
            let r = fence(s, c, now, matches!(update, ApprovalUpdate::Request { .. }))?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            op.update_approval(&r, c, update, now)?;
            op.approvals.last().cloned().ok_or(Error::Conflict)
        })
    }

    async fn abort_unsent(&self, c: &Claim, id: &str, now: u64) -> Result<ExternalResult> {
        self.tx(|s| {
            let r = fence(s, c, now, false)?;
            let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
            if old.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if old.retired {
                return Err(Error::Closed);
            }
            let expired_extension = old.request.extension_expired(now);
            let retry = old.request.attempt > 1
                && matches!(
                    old.request.kind,
                    OperationKind::Model | OperationKind::Compaction
                );
            let cancelled_before_send = r.cancel.is_some() && old.abortable_on_cancel();
            let approval_rejected = old.approval_rejected()
                || !old.approvals.is_empty() && r.spec.deadline.is_some_and(|end| now >= end);
            if !(cancelled_before_send || expired_extension || retry || approval_rejected)
                || !old.is_unsent_intent()
            {
                return Err(Error::Conflict);
            }
            let mut usage = Usage::measured(0, 0, 0);
            usage.model = old
                .request
                .price
                .as_ref()
                .map_or_else(String::new, |p| p.model.clone());
            usage.cached = Some(0);
            usage.reasoning = Some(0);
            usage.image_input = Some(0);
            usage.image_output = Some(0);
            usage.cached_image_input = Some(0);
            usage.quantities = old
                .request
                .quantities
                .keys()
                .map(|k| (k.clone(), 0))
                .collect();
            let result = ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: if cancelled_before_send {
                    "CANCELLED_BEFORE_SEND"
                } else if approval_rejected {
                    "PERMISSION_DENIED"
                } else if expired_extension {
                    "RESOURCE_LEASE_EXPIRED"
                } else {
                    "RETRY_EXHAUSTED: total elapsed"
                }
                .into(),
                usage,
                retry_after: None,
                provider_diagnostic: None,
            };
            for account in ancestors(s, &r.spec.account)? {
                let a = s.accounts.get_mut(&account).unwrap();
                a.reserved = a.reserved.subtract(old.request.reserve);
                for (key, count) in &old.request.quantities {
                    let reserved = a.quantity_reserved.get_mut(key).ok_or(Error::Conflict)?;
                    *reserved = reserved.checked_sub(*count).ok_or(Error::Conflict)?;
                }
            }
            let op = s.operations.get_mut(id).unwrap();
            op.state = OperationState::Failed;
            op.result = Some(result.clone());
            op.settled = true;
            op.finished_at = Some(now);
            s.slots.remove(id);
            refresh_settlement(s, &c.run);
            Ok(result)
        })
    }
    async fn begin(&self, c: &Claim, request: DispatchRequest, now: u64) -> Result<Operation> {
        if request.kind == OperationKind::ChildRun {
            return Err(Error::Invalid(
                "child admission requires admit_child".into(),
            ));
        }
        if let Some(proof) = &request.recovery_proof {
            proof.validate(now)?;
            if request
                .recovery_until
                .is_none_or(|until| until > proof.expires_at)
            {
                return Err(Error::Invalid("recovery deadline exceeds proof".into()));
            }
        }

        // Reservation denial exhausts the request account; atomic intent itself rolls back.
        let result = self.tx(|s| {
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
            if let Some(op) = s.operations.get(&id) {
                return if op.request == request {
                    Ok(op.clone())
                } else {
                    Err(Error::Conflict)
                };
            }
            let source = request
                .extension
                .as_ref()
                .and_then(|extension| s.operations.get(&extension.source_operation));
            request.validate_extension_source(&c.run, source, now)?;
            if request.attempt == 0 {
                return Err(Error::Invalid("attempt starts at one".into()));
            }
            if request.attempt == 1 && request.outcome_retry {
                return Err(Error::Conflict);
            }
            if request.attempt > 1 {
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
            budget_open(s, &r.spec.account)?;
            let accounts = ancestors(s, &r.spec.account)?;
            for id in &accounts {
                let a = &s.accounts[id];
                a.can_reserve(&request)?;
            }
            acquire(
                s,
                &self.capacity,
                SlotRequest {
                    provider_quota_group: request.provider_quota_group.clone(),
                    key: id.clone(),
                    tenant: c.run.tenant.clone(),
                    run: c.run.id.clone(),
                    kind: request.kind,
                },
            )?;
            for id in accounts {
                let a = s.accounts.get_mut(&id).unwrap();
                a.reserved = a.reserved.checked_add(request.reserve)?;
                a.reserve_quantities(&request)?;
            }
            let op = Operation {
                approvals: Vec::new(),
                id: id.clone(),
                run: c.run.clone(),
                retired: false,
                superseded_by_outcome_retry: false,
                request,
                state: OperationState::Intent,
                result: None,
                settled: false,
                unknown_usage: false,
                send_generation: None,
                send_count: 0,
                replay_proof_generation: None,
                created_at: now,
                finished_at: None,
                usage_observations: vec![],
                unsettled_result: None,
                lookup_failure: None,
                recovery: None,
            };
            s.operations.insert(id, op.clone());
            get_mut(s, &c.run)?.settlement = Progress::Pending;
            Ok(op)
        });
        if result == Err(Error::ReservationDenied) {
            self.tx(|s| {
                let r = fence(s, c, now, true)?;
                if r.spec.budget == ReservationPolicy::EndAccount {
                    s.accounts
                        .get_mut(&r.spec.account)
                        .ok_or(Error::NotFound)?
                        .exhausted = true;
                }
                Ok(())
            })?;
        }
        result
    }
    async fn list_operations(&self, h: &RunHandle) -> Result<Vec<Operation>> {
        self.operations(h).await
    }
    async fn operation(&self, h: &RunHandle, k: &str) -> Result<Option<Operation>> {
        self.read(|s| {
            get(s, h)?;
            Ok(s.operations
                .values()
                .filter(|o| o.run == *h && !o.retired && o.request.key == k)
                .max_by_key(|o| o.request.attempt)
                .cloned())
        })
    }
    async fn mark_sent(&self, c: &Claim, id: &str, now: u64) -> Result<()> {
        self.mark_send(c, id, None, now).await
    }
    async fn mark_approved_sent(
        &self,
        c: &Claim,
        id: &str,
        approval: &str,
        now: u64,
    ) -> Result<()> {
        self.mark_send(c, id, Some(approval), now).await
    }
    async fn record(&self, c: &Claim, id: &str, result: ExternalResult, now: u64) -> Result<()> {
        result.validate_evidence()?;
        self.tx(|s| {
            let r = fence(s, c, now, false)?;
            let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
            if old.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if old.retired {
                return Err(Error::Closed);
            }
            if let Some(saved) = old.saved_settlement_result()?
                && saved != &result
            {
                return Err(Error::Conflict);
            }
            if old.state != OperationState::Sent && old.result.as_ref() == Some(&result) {
                return Ok(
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
                );
            }
            if old.settled {
                return Err(Error::Conflict);
            }
            old.validate_result_send()?;
            let allowance = old.settlement_allowance(&result, now)?;
            let usage = match &result {
                ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } => {
                    Some(usage)
                }
                _ => None,
            };
            let amount = old.request.settlement_result(&result)?;
            if let Some(charge) = allowance {
                let included = s.consume_allowance(&charge.debit, true)?;
                charge.check_included(included)?;
            }
            let incomplete = amount.is_none() && usage.is_some();
            let state = match &result {
                ExternalResult::Applied { .. } => OperationState::Applied,
                ExternalResult::Accepted { .. } => OperationState::Accepted,
                ExternalResult::Failed { .. } => OperationState::Failed,
                ExternalResult::Ambiguous(_) => OperationState::Unknown,
            };
            let unknown = amount.is_none() && !matches!(result, ExternalResult::Accepted { .. });
            for id in ancestors(s, &r.spec.account)? {
                let a = s.accounts.get_mut(&id).unwrap();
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
            if amount.is_none() {
                if usage.is_some() || op.unsettled_result.is_none() {
                    op.unsettled_result = Some(result.clone());
                }
                if let Some(usage) = usage
                    && !op.usage_observations.contains(usage)
                {
                    op.usage_observations.push(usage.clone());
                }
            }
            if amount.is_some() {
                op.unsettled_result = None;
                op.usage_observations.clear();
            }
            op.state = state;
            op.result = Some(result.clone());
            op.settled = amount.is_some();
            op.unknown_usage = unknown;
            op.finished_at = Some(now);
            if amount.is_some() || old.request.kind.uses_send_slot() {
                s.slots.remove(id);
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
            Ok(if incomplete {
                Err(Error::UsageUnknown)
            } else {
                Ok(())
            })
        })?
    }
    async fn owner_receipt(&self, key: &str) -> Result<Option<OwnerReceipt>> {
        self.read(|s| Ok(s.owner_receipts.get(key).cloned()))
    }
    async fn resume_held(
        &self,
        run: &RunHandle,
        expected_revision: u64,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        command.validate()?;
        self.tx(|s| {
            let request = OwnerRequest::Resume { expected_revision };
            if let Some(receipt) = s.owner_receipts.get(&command.key) {
                receipt.check_request(&command, run, &request)?;
                return Ok(receipt.clone());
            }
            get(s, run)?.check_resume_held(expected_revision, now)?;
            if s.operations
                .values()
                .any(|o| o.run == *run && o.awaits_operator())
            {
                return Err(Error::Conflict);
            }
            for id in ancestors(s, &get(s, run)?.spec.account)? {
                s.accounts[&id].resume_admission()?;
            }
            let r = get_mut(s, run)?;
            r.state = RunState::Queued;
            r.owner = None;
            r.revision = r.revision.checked_add(1).ok_or(Error::Conflict)?;
            let receipt = OwnerReceipt {
                command,
                run: run.clone(),
                request,
                result: OwnerResult::Resumed {
                    revision: r.revision,
                },
                at: now,
            };
            s.owner_receipts
                .insert(receipt.command.key.clone(), receipt.clone());
            Ok(receipt)
        })
    }
    async fn settle_recovered(
        &self,
        run: &RunHandle,
        id: &str,
        recovery: SettlementRecovery,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        command.validate()?;
        self.tx(|s| {
            let request = OwnerRequest::Settle {
                operation: id.into(),
                recovery: Box::new(recovery.clone()),
            };
            if let Some(receipt) = s.owner_receipts.get(&command.key) {
                receipt.check_request(&command, run, &request)?;
                return Ok(receipt.clone());
            }
            let old = s.operations.get(id).cloned().ok_or(Error::NotFound)?;
            if old.run != *run {
                return Err(Error::NotFound);
            }
            let account = get(s, run)?.spec.account.clone();
            let Some((result, record)) = old.plan_recovery(&recovery, now)? else {
                // A different command must not claim another command's historical effect.
                return Err(Error::Conflict);
            };
            for id in ancestors(s, &account)? {
                let a = s.accounts.get_mut(&id).unwrap();
                a.unknown = a.unknown.checked_sub(1).ok_or(Error::Conflict)?;
                a.reserved = a.reserved.subtract(old.request.reserve);
                a.used = a.used.checked_add(record.amount)?;
                a.settle_quantities(&old.request, &record.settled)?;
                if a.reached() || old.request.managed_overrun(record.amount) {
                    a.exhausted = true;
                }
            }
            let op = s.operations.get_mut(id).unwrap();
            op.result = Some(result);
            op.settled = true;
            op.unknown_usage = false;
            op.unsettled_result = None;
            op.usage_observations.clear();
            op.recovery = Some(Box::new(record.clone()));
            s.slots.remove(id);
            // Settling is accounting only. Park the Run under the operator hold and drop the
            // owner so an old worker's next fence fails; resuming is a separate owner action.
            let run_record = get_mut(s, run)?;
            if !matches!(run_record.state, RunState::Terminal(_)) {
                run_record.state = RunState::Waiting(OPERATOR_ACTION_WAIT.into());
                run_record.owner = None;
                run_record.revision += 1;
                s.slots.remove(&format!("active:{}:{}", run.tenant, run.id));
            }
            refresh_settlement(s, run);
            let receipt = OwnerReceipt {
                command,
                run: run.clone(),
                request,
                result: OwnerResult::Settled(Box::new(record)),
                at: now,
            };
            s.owner_receipts
                .insert(receipt.command.key.clone(), receipt.clone());
            Ok(receipt)
        })
    }
}
impl Scheduler for MemoryStore {
    async fn acquire(&self, r: SlotRequest) -> Result<()> {
        self.tx(|s| acquire(s, &self.capacity, r))
    }
    async fn release_slot(&self, key: &str) -> Result<()> {
        self.tx(|s| {
            if s.operations.get(key).is_some_and(|o| !o.settled) {
                return Err(Error::UsageUnknown);
            }
            s.slots.remove(key);
            Ok(())
        })
    }
    async fn enqueue(&self, e: QueueEntry) -> Result<()> {
        if e.scheduling.weight == 0 {
            return Err(Error::Invalid("queue weight".into()));
        }
        self.tx(|s| {
            if let Some(old) = s.queue.iter().find(|o| o.key == e.key) {
                return if old.tenant == e.tenant
                    && old.deadline == e.deadline
                    && old.scheduling == e.scheduling
                {
                    Ok(())
                } else {
                    Err(Error::Conflict)
                };
            }
            if s.queue.len() >= self.capacity.queue
                || s.queue.iter().filter(|q| q.tenant == e.tenant).count()
                    >= self.capacity.tenant_queue
            {
                return Err(Error::Backpressure);
            }
            s.queue.push_back(e);
            Ok(())
        })
    }
    async fn dequeue(&self, now: u64) -> Result<Option<QueueEntry>> {
        self.tx(|s| {
            if let Some(i) = s.queue.iter().position(|e| now >= e.deadline) {
                s.queue.remove(i);
                return Ok(Err(Error::QueueTimeout));
            }
            let Some(first) = s.queue.front() else {
                return Ok(Ok(None));
            };
            let tenant = if let Some(last) = &s.last_tenant {
                s.queue
                    .iter()
                    .map(|e| &e.tenant)
                    .filter(|t| *t > last)
                    .min()
                    .or_else(|| s.queue.iter().map(|e| &e.tenant).min())
                    .unwrap()
                    .clone()
            } else {
                first.tenant.clone()
            };
            let indices: Vec<usize> = s
                .queue
                .iter()
                .enumerate()
                .filter(|(_, e)| e.tenant == tenant)
                .map(|(i, _)| i)
                .collect();
            let entries: Vec<QueueEntry> = indices.iter().map(|i| s.queue[*i].clone()).collect();
            let selected = crate::budget::queue_index(&entries, s.priority_streak).unwrap();
            let high = entries.iter().map(|e| e.scheduling.priority).max().unwrap();
            let e = s.queue.remove(indices[selected]).unwrap();
            s.priority_streak = if e.scheduling.priority == high {
                s.priority_streak
                    .saturating_add(1)
                    .min(usize::from(u16::MAX))
            } else {
                0
            };
            s.last_tenant = Some(tenant);
            Ok(Ok(Some(e)))
        })?
    }
}
