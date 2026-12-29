// SPDX-License-Identifier: Apache-2.0
//! Shared-instance atomic reference adapter. No disk persistence or process durability.
use crate::execution::{ExecutionLedger, ExecutionRecord, ExecutionRecords, ExecutionStore};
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
    budget_clock: Arc<dyn Fn() -> Result<u64> + Send + Sync>,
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
    late_results: BTreeMap<String, Vec<RetainedLateResult>>,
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
    #[serde(skip)]
    executions: ExecutionRecords,
}
#[derive(Clone, Serialize, Deserialize)]
struct AllowancePeriod {
    limit: u64,
    consumed: u64,
    receipts: BTreeMap<String, (u64, u64)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RetainedLateResult {
    observation: LateResult,
    rejected: bool,
}

impl RetainedLateResult {
    fn matches(&self, other: &LateResult) -> bool {
        self.observation.generation == other.generation
            && self.observation.worker == other.worker
            && self.observation.digest == other.digest
    }
}

impl AllowanceLedger for MemoryStore {
    async fn consume_allowance(&self, debit: &AllowanceDebit) -> Result<u64> {
        self.tx(|state| state.consume_allowance(debit, false))
    }
}

struct StoreExecutionLedger<'a>(&'a MemoryStore);

impl ExecutionStore for MemoryStore {
    fn execution_ledger(&self) -> impl ExecutionLedger + '_ {
        StoreExecutionLedger(self)
    }
}

impl ExecutionLedger for StoreExecutionLedger<'_> {
    async fn insert(&self, record: ExecutionRecord) -> Result<ExecutionRecord> {
        self.0.tx(|state| {
            guard_execution_write(state, &record.owner)?;
            state.executions.insert(record)
        })
    }

    async fn get(&self, owner: &RunHandle, id: &str) -> Result<ExecutionRecord> {
        self.0.read(|state| state.executions.get(owner, id))
    }

    async fn cas(&self, expected: u64, record: ExecutionRecord) -> Result<ExecutionRecord> {
        self.0.tx(|state| {
            guard_execution_write(state, &record.owner)?;
            state.executions.cas(expected, record)
        })
    }

    async fn pending(&self) -> Result<Vec<ExecutionRecord>> {
        self.0.read(|state| Ok(state.executions.pending()))
    }
}

fn guard_execution_write(state: &Ledger, owner: &RunHandle) -> Result<()> {
    if get(state, owner)?.transcript_purged() {
        return Err(Error::Closed);
    }
    Ok(())
}

impl Ledger {
    fn require_reclaimed_executions(&self, run: &RunHandle) -> Result<()> {
        if self.executions.has_unreclaimed(run) {
            return Err(Error::Pending("execution not reclaimed".into()));
        }
        Ok(())
    }

    fn purge_unsuccessful_transcripts(&mut self, before: &Self) -> Result<()> {
        for (run_key, run) in &mut self.runs {
            if !run.unsuccessful_purge_candidate()
                || before
                    .runs
                    .get(run_key)
                    .is_some_and(|old| matches!(old.state, RunState::Terminal(_)))
                || descendants_pending(before, &run.handle)
                || self.executions.has_unreclaimed(&run.handle)
                || self
                    .operations
                    .values()
                    .any(|op| op.run == run.handle && !op.transcript_purge_ready())
            {
                continue;
            }
            for op in self
                .operations
                .values_mut()
                .filter(|op| op.run == run.handle)
            {
                op.clear_transcript();
                self.late_results.remove(&op.id);
            }
            self.executions.purge(&run.handle);
            let fingerprint = self
                .transcript_requests
                .remove(run_key)
                .ok_or(Error::Conflict)?;
            run.purge_transcript(fingerprint, None);
        }
        Ok(())
    }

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
        Self::with_budget_clock(capacity, || {
            let elapsed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| Error::Storage)?;
            u64::try_from(elapsed.as_millis()).map_err(|_| Error::Storage)
        })
    }

    /// Supplies the clock for shared budget selection and validation.
    /// The callback returns Unix milliseconds and must be nonblocking.
    pub fn with_budget_clock(
        capacity: Capacity,
        budget_clock: impl Fn() -> Result<u64> + Send + Sync + 'static,
    ) -> Self {
        let store = Self {
            inner: Arc::new(Mutex::new(Ledger::default())),
            capacity,
            budget_clock: Arc::new(budget_clock),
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
        staged.purge_unsuccessful_transcripts(&state)?;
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
            op.replay_proof_generation = Some(claim.generation);
            // The claim that holds the proof now holds the unsent attempt.
            let limit = op.body_admission.take().and_then(|old| old.limit);
            op.body_admission = Some(BodyAdmission {
                generation: claim.generation,
                limit,
            });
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
    let original_digest =
        (spec.transcript != TranscriptPolicy::Retain).then(|| digest(&serde_json::json!(spec)));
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
fn descendants_pending(s: &Ledger, run: &RunHandle) -> bool {
    let mut parents = vec![run];
    while let Some(parent) = parents.pop() {
        for child in s
            .runs
            .values()
            .filter(|r| r.spec.parent.as_ref() == Some(parent))
        {
            if !child.child_ready() {
                return true;
            }
            parents.push(&child.handle);
        }
    }
    false
}

fn check_phase_children(s: &Ledger, run: &RunRecord) -> Result<()> {
    if run.phase.is_some() && descendants_pending(s, &run.handle) {
        return Err(Error::Pending("external reconciliation".into()));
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
    let budget_accounts = crate::budget::reservation_accounts(&s.accounts, &parent.spec, &[])?;
    for account in &budget_accounts {
        s.accounts[account].admission(false)?;
    }
    for account in &budget_accounts {
        s.accounts[account].can_reserve(&request)?;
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
            releases: 0,
            request,
            budget_accounts,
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
            s.late_results.retain(|id, _| !s.operations[id].retired);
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
        let run = self.tx(|s| {
            fence(s, c, now, false)?;
            let run = get_mut(s, &c.run)?;
            run.open_phase(expected, input, now)?;
            Ok(run.clone())
        })?;
        if run.unsuccessful_purge_candidate() {
            return self.get(&c.run).await;
        }
        Ok(run)
    }

    fn supports_transcript_purge(&self) -> bool {
        true
    }

    async fn renew(&self, c: &Claim, now: u64, lease: u64) -> Result<RenewOutcome> {
        let result = self.tx(|s| get_mut(s, &c.run)?.renew_claim(c, now, lease));
        if result == Err(Error::OwnershipLost) {
            self.settle_expired(&c.run, now).await?;
        }
        result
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
        self.settle_expired(h, now).await?;
        self.tx(|s| {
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
        let result = self.read(|s| fence(s, c, now, new));
        if matches!(result, Err(Error::OwnershipLost)) {
            self.settle_expired(&c.run, now).await?;
        }
        result
    }
    async fn checkpoint(&self, c: &Claim, expected: u64, cp: Checkpoint, now: u64) -> Result<()> {
        self.tx(|s| {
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
                let r = get_mut(s, &h)?;
                if !matches!(r.state, RunState::Terminal(_)) {
                    r.state = RunState::Terminal(t.clone());
                    r.revision += 1;
                }
                settle_run_before_body(s, &h, now)?;
                let outstanding = s
                    .operations
                    .values()
                    .any(|op| op.run == h && !op.settled && !op.before_body());
                let r = get_mut(s, &h)?;
                if outstanding {
                    r.stop = Progress::Pending;
                    r.cleanup = Progress::Pending;
                }
                s.queue.retain(|e| e.key != key(&h));
            }
            Ok(())
        })
    }
    async fn terminate_at_reservation(&self, c: &Claim, now: u64) -> Result<()> {
        self.tx(|s| {
            let mut run = settlement_owner(s, c)?;
            if run
                .owner
                .as_ref()
                .is_some_and(|owner| now < owner.lease_until)
            {
                return Err(Error::OwnershipLost);
            }
            let slots = crate::budget::close_unresolved_run(
                &mut run,
                &mut s.operations,
                &mut s.accounts,
                |id| {
                    s.late_results
                        .get(id)
                        .is_some_and(|results| results.iter().any(|r| !r.rejected))
                },
                |child| {
                    s.runs
                        .get(&key(child))
                        .is_some_and(|r| r.spec.parent.as_ref() == Some(&c.run) && r.child_ready())
                },
                now,
            )?;
            for id in &slots {
                let op = &s.operations[id];
                if op.request.kind == OperationKind::Sandbox && op.state == OperationState::Unknown
                {
                    s.executions.settle_cost_at_reservation(&c.run, id)?;
                }
            }
            s.require_reclaimed_executions(&c.run)?;
            if descendants_pending(s, &c.run) {
                return Err(Error::Pending("child Run cleanup".into()));
            }
            if !slots.is_empty() {
                for id in slots {
                    s.slots.remove(&id);
                }
                *get_mut(s, &c.run)? = run;
                refresh_settlement(s, &c.run);
                s.slots
                    .remove(&format!("active:{}:{}", c.run.tenant, c.run.id));
                s.queue.retain(|e| e.key != key(&c.run));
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
            let request_digest = if r.spec.transcript.purges_success() {
                s.require_reclaimed_executions(&c.run)?;
                s.executions.purge(&c.run);
                for op in s.operations.values_mut().filter(|o| o.run == c.run) {
                    op.clear_transcript();
                    s.late_results.remove(&op.id);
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
    async fn mark_send(
        &self,
        c: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        mut admission: BodyAdmission,
    ) -> Result<()> {
        self.tx(|s| {
            fence(s, c, now, true)?;
            let op = s.operations.get(id).ok_or(Error::NotFound)?;
            op.validate_approval_send(c, approval, now)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if approval.is_some() {
                for account in &op.budget_accounts {
                    s.accounts[account].admission(false)?;
                }
            }
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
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
            if admission.limit.is_none() {
                admission.limit = op.body_admission.take().and_then(|old| old.limit);
            }
            op.body_admission = Some(admission);
            op.state = OperationState::Sent;
            op.send_generation = Some(c.generation);
            op.send_worker = Some(c.worker.clone());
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

fn settle_run_before_body(s: &mut Ledger, run: &RunHandle, now: u64) -> Result<()> {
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

impl MemoryStore {
    /// Settles each expired candidate on its own, so that one that cannot be
    /// settled does not keep the others reserved. Returns the first failure.
    fn sweep_before_body(&self, tenant: &str, run: Option<&RunHandle>, now: u64) -> Result<()> {
        let candidates: Vec<_> = self.read(|s| {
            Ok(s.operations
                .values()
                .filter(|op| run.is_none_or(|run| run.tenant == tenant && *run == op.run))
                .filter(|op| {
                    get(s, &op.run).is_ok_and(|r| op.expired_before_body(r, now).is_some())
                })
                .map(|op| op.id.clone())
                .collect())
        })?;
        let mut first = Ok(());
        for id in candidates {
            let settled = self.tx(|s| {
                let old = s.operations.get(&id).cloned().ok_or(Error::NotFound)?;
                let r = get(s, &old.run)?.clone();
                if let Some(reason) = old.expired_before_body(&r, now) {
                    settle_before_body(s, &r, &old, now, &reason)?;
                }
                Ok(())
            });
            first = first.and(settled);
        }
        first
    }
}

impl MemoryStore {
    fn retain_late_result(
        &self,
        c: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
            let run = get(s, &c.run)?;
            if run.transcript_purged() {
                return Err(Error::Closed);
            }
            let op = s.operations.get(id).ok_or(Error::NotFound)?;
            if op.run != c.run {
                return Err(Error::PermissionDenied);
            }
            if op.retired
                || run
                    .phase
                    .as_ref()
                    .and_then(|phase| phase.seals.last())
                    .is_some_and(|seal| seal.generation >= c.generation)
            {
                return Ok(());
            }
            op.validate_late_result_binding(&result, c.generation)?;
            let value = serde_json::to_value(&result).map_err(|_| Error::Storage)?;
            let observation = LateResult {
                operation: id.into(),
                generation: c.generation,
                worker: c.worker.clone(),
                observed_at: now,
                digest: digest(&value),
                result,
            };
            let rows = s.late_results.entry(id.into()).or_default();
            if !rows.iter().any(|row| row.matches(&observation)) {
                rows.push(RetainedLateResult {
                    observation,
                    rejected: false,
                });
            }
            Ok(())
        })
    }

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
        self.tx(|s| {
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
                    None => return Ok(Ok(())),
                },
            };
            let adopt = metadata_only || old.accepts_result_update(&result)?;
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
            if !adopt {
                let op = s.operations.get_mut(id).unwrap();
                if let Some(external_id) = op.retain_additional_acceptance(&result)?
                    && !old.superseded_by_outcome_retry
                {
                    get_mut(s, &c.run)?.delivery = Delivery::Accepted(external_id.to_owned());
                }
                return Ok(Ok(()));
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
                ExternalResult::Failed { .. } if metadata_only && amount.is_some() => {
                    OperationState::StorageByteLimit
                }
                ExternalResult::Failed { .. } => OperationState::Failed,
                ExternalResult::Ambiguous(_) => OperationState::Unknown,
            };
            let unknown = amount.is_none() && !matches!(result, ExternalResult::Accepted { .. });
            for id in &old.budget_accounts {
                let a = s.accounts.get_mut(id).unwrap();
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
                crate::budget::settle_superseded_model(&mut s.operations, &mut s.accounts, &old)?;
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
}

impl OperationStore for MemoryStore {
    async fn budget_selection_time(&self) -> Result<u64> {
        (self.budget_clock)()
    }

    async fn late_results(&self, c: &Claim, now: u64) -> Result<Vec<LateResult>> {
        self.read(|s| {
            fence(s, c, now, false)?;
            let mut results: Vec<_> = s
                .operations
                .values()
                .filter(|op| op.run == c.run && !op.retired)
                .filter_map(|op| s.late_results.get(&op.id))
                .flatten()
                .filter(|row| !row.rejected)
                .map(|row| row.observation.clone())
                .collect();
            results.sort_by(|a, b| (a.observed_at, &a.digest).cmp(&(b.observed_at, &b.digest)));
            Ok(results)
        })
    }

    async fn reject_late_result(
        &self,
        c: &Claim,
        observation: &LateResult,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
            let run = fence(s, c, now, false)?;
            if run.transcript_purged() {
                return Err(Error::Closed);
            }
            let op = s
                .operations
                .get(&observation.operation)
                .ok_or(Error::NotFound)?;
            if op.run != c.run || op.retired {
                return Err(Error::NotFound);
            }
            let row = s
                .late_results
                .get_mut(&op.id)
                .and_then(|rows| rows.iter_mut().find(|row| row.matches(observation)))
                .ok_or(Error::NotFound)?;
            row.rejected = true;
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

    async fn observe_usage_receipt(
        &self,
        c: &Claim,
        id: &str,
        usage: Usage,
        now: u64,
    ) -> Result<()> {
        self.tx(|s| {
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
        let status = self.tx(|s| {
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
        });
        if status == Err(Error::OwnershipLost) {
            self.retain_late_result(c, id, observation, now)?;
        }
        status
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
        self.tx(|s| {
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
    }
    async fn settle_expired(&self, run: &RunHandle, now: u64) -> Result<()> {
        self.sweep_before_body(&run.tenant, Some(run), now)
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

        let reserve = |mut request: DispatchRequest| {
            self.tx(|s| {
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
                            Ok(op.clone())
                        } else {
                            Err(Error::Conflict)
                        };
                    }
                    None => None,
                };
                if options.selection_window().is_some() {
                    options.validate_time((self.budget_clock)()?)?;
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
                let source = request
                    .extension
                    .as_ref()
                    .and_then(|extension| s.operations.get(&extension.source_operation));
                request.validate_extension_source(&c.run, source, now)?;
                let replaying = released
                    .as_ref()
                    .is_some_and(|op| op.replay_proof_generation.is_some());
                let limit = options.preparation_limit(&request, replaying);
                crate::budget::preparation_deadline(limit, now)?;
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
                let budget_accounts = crate::budget::reservation_accounts(
                    &s.accounts,
                    &r.spec,
                    &request.shared_budget_accounts,
                )?;
                for id in &budget_accounts {
                    s.accounts[id].admission(false)?;
                }
                options.quote_model(&s.accounts, &budget_accounts, &r.spec.budget, &mut request)?;
                for id in &budget_accounts {
                    s.accounts[id].can_reserve(&request)?;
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
                for id in &budget_accounts {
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
                    request,
                    budget_accounts,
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
                Ok(op)
            })
        };
        let mut result = reserve(request.clone());
        if matches!(
            result,
            Err(Error::Backpressure | Error::ReservationDenied | Error::BudgetAtLimit)
        ) {
            // Admission rolled back. Reclaim expired attempts before making the refusal final.
            // A candidate that cannot be settled leaves the refusal as the answer.
            let _ = self.sweep_before_body(&c.run.tenant, None, options.now());
            result = reserve(request);
        }
        if result == Err(Error::ReservationDenied) {
            self.tx(|s| {
                let r = fence(s, c, options.now(), true)?;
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
    async fn save_model_recovery_proof(
        &self,
        c: &Claim,
        id: &str,
        proof: RecoveryProof,
        now: u64,
    ) -> Result<Operation> {
        self.tx(|s| {
            fence(s, c, now, true)?;
            let op = s.operations.get_mut(id).ok_or(Error::NotFound)?;
            op.set_model_recovery_proof(c, proof, now)?;
            Ok(op.clone())
        })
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
        self.tx(|s| {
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
        })?
    }

    async fn settle_storage_limit(&self, c: &Claim, id: &str, now: u64) -> Result<()> {
        match self.record_attempt(c, id, None, now).await {
            Ok(()) | Err(Error::UsageUnknown) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn record(&self, c: &Claim, id: &str, result: ExternalResult, now: u64) -> Result<()> {
        let status = self.record_attempt(c, id, Some(result.clone()), now).await;
        if status == Err(Error::OwnershipLost) {
            self.retain_late_result(c, id, result, now)?;
        }
        status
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
            settle_run_before_body(s, run, now)?;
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
            let Some((result, record)) = old.plan_recovery(&recovery, now)? else {
                // A different command must not claim another command's historical effect.
                return Err(Error::Conflict);
            };
            for id in &old.budget_accounts {
                let a = s.accounts.get_mut(id).unwrap();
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
            op.usage_receipt = None;
            op.settled = true;
            op.unknown_usage = false;
            op.unsettled_result = None;
            op.usage_observations.clear();
            op.recovery = Some(Box::new(record.clone()));
            if op.state == OperationState::Applied && old.request.outcome_retry {
                crate::budget::settle_superseded_model(&mut s.operations, &mut s.accounts, &old)?;
            }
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
            settle_run_before_body(s, run, now)?;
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

#[cfg(test)]
mod reservation_time_tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering},
        mpsc,
    };

    #[tokio::test]
    async fn host_deadline_refuses_new_reservation() {
        let store = MemoryStore::default();
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new("t", "host-deadline", account.clone(), "judge"))
            .await
            .unwrap();
        let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
        let request = DispatchRequest::new(
            "job",
            OperationKind::Tool,
            "job",
            Value::Null,
            Amount::new(1, 1),
        );
        for code in ["RETRY_EXHAUSTED: total elapsed", "VALIDATION_REPAIR_LIMIT"] {
            let mut options = ReservationOptions::new(&|| 10, None);
            options.preparation_limit = Some((10, code));
            assert_eq!(
                store.begin_with(&claim, request.clone(), options).await,
                Err(Error::Invalid(code.into()))
            );
        }
        let mut recovery = request;
        recovery.recovery_until = Some(10);
        recovery.recovery_proof = Some(RecoveryProof {
            bytes: vec![1],
            generation: "test-proof".into(),
            expires_at: 20,
        });
        assert_eq!(
            store.begin(&claim, recovery, 10).await,
            Err(Error::Invalid("RECOVERY_PROOF_EXPIRED".into()))
        );
        assert!(store.list_operations(&run).await.unwrap().is_empty());
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::default()
        );
    }

    #[tokio::test]
    async fn account_lock_wait_invalidates_selection() {
        let clock = Arc::new(AtomicU64::new(9));
        let now = clock.clone();
        let (sampled, sample) = mpsc::channel();
        let store = MemoryStore::with_budget_clock(Capacity::default(), move || {
            let time = now.load(Ordering::SeqCst);
            let _ = sampled.send(time);
            Ok(time)
        });
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let h = store
            .start(RunSpec::new("t", "account-lock", account.clone(), "judge"))
            .await
            .unwrap();
        let claim = store.claim(&h, "worker", 0, 100).await.unwrap();
        let worker = store.clone();
        let ready = Arc::new(Barrier::new(2));
        let started = ready.clone();
        let lock = store.inner.lock().unwrap();
        let reservation = std::thread::spawn(move || {
            let mut request = DispatchRequest::new(
                "job",
                OperationKind::Tool,
                "job",
                Value::Null,
                Amount::new(1, 1),
            );
            request.shared_budget_accounts = vec![account];
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            started.wait();
            runtime.block_on(worker.begin_with(
                &claim,
                request,
                ReservationOptions {
                    now: &|| 9,
                    window: Some(0..10),
                    model_quote: None,
                    preparation_limit: None,
                },
            ))
        });
        ready.wait();
        // An early clock read can complete while the ledger is locked.
        let early = sample.recv_timeout(std::time::Duration::from_millis(100));
        clock.store(10, Ordering::SeqCst);
        drop(lock);
        assert!(early.is_err());
        assert_eq!(reservation.join().unwrap(), Err(Error::SelectBudgetAgain));
        assert!(store.list_operations(&h).await.unwrap().is_empty());
    }
}
