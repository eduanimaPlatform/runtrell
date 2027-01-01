// SPDX-License-Identifier: Apache-2.0
//! Scoped relational persistence for the synchronous contract transitions.
use crate::*;
use engine::{key, session_key};
use execution::WRITE_SETTINGS;

pub(crate) const SETTLEMENT_DUE: &str =
    "COALESCE((r.settlement_retry->>'next_at')::numeric <= $1::text::numeric, true)";

const ATTEMPT_COLUMNS: &str = "id,run,request,state,result,control_result,usage_receipt,settled,unknown_usage,send_generation,send_worker,send_count,replay_proof_generation,created_at,finished_at,usage_observations,unsettled_result,lookup_failure,recovery,retired,approvals,superseded_by_outcome_retry,body_admission,releases,accepted_external_id";
fn child_pending(schema: &str) -> String {
    format!(
        "COALESCE(r.erasure='pending',false) OR NOT (r.state ? 'Terminal')
         OR r.stop NOT IN ('\"NotRequired\"','\"Confirmed\"')
         OR r.cleanup NOT IN ('\"NotRequired\"','\"Confirmed\"')
         OR r.settlement NOT IN ('\"NotRequired\"','\"Confirmed\"')
         OR r.delivery = '\"Unknown\"' OR r.delivery ? 'Accepted'
         OR EXISTS (SELECT FROM {schema}.executions e
                    WHERE (e.tenant, e.run_id) = (r.tenant, r.id) AND NOT e.reclaimed)
         OR EXISTS (SELECT FROM {schema}.attempts a
                    WHERE (a.tenant, a.run_id) = (r.tenant, r.id) AND NOT a.settled)
         OR ((r.stop <> '\"Confirmed\"' OR r.cleanup <> '\"Confirmed\"')
             AND {schema}.run_has_retained_effects(r.tenant, r.id))"
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Bare,
    Fence,
    Budget,
    Work,
    Finalize,
    Phase,
    Ops,
    Claim,
    Tree,
    Close,
    SettleClose,
}
#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    Run(&'a RunHandle, Mode),
    Cancel(&'a RunHandle),
    Start(&'a RunSpec),
    Child(&'a RunHandle, &'a str, &'a RunSpec),
    Request(&'a RunSpec),
    Account(Option<&'a str>),
    Slot(&'a str, Option<&'a RunHandle>),
    Queue(&'a QueueEntry),
    Attempt(&'a RunHandle, &'a str, bool),
    Send(&'a Claim, &'a str, bool, u64),
    Settle(&'a RunHandle, &'a str),
    Begin(&'a RunHandle, &'a DispatchRequest),
    Logical(&'a RunHandle, &'a str),
    Owner(&'a RunHandle, &'a str),
}
#[derive(Clone, Copy)]
enum Selection<'a> {
    All,
    Exact(&'a str),
    Outstanding(&'a str),
    Logical(&'a str),
    Extension(&'a str, &'a str),
}

pub(crate) struct ReservationFence {
    pub lease_until: u64,
    pub deadline: Option<u64>,
}

pub(crate) async fn reservation_clock<'e>(executor: impl sqlx::PgExecutor<'e>) -> Result<u64> {
    let millis: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint")
            .fetch_one(executor)
            .await
            .map_err(|error| storage("PgStore::reservation clock", error))?;
    u64::try_from(millis).map_err(|_| Error::Storage)
}

impl PgStore {
    pub(crate) async fn read<R>(
        &self,
        scope: Scope<'_>,
        f: impl FnOnce(&Ledger) -> Result<R>,
    ) -> Result<R> {
        let mut tx = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|e| storage("PgStore::read", e))?;
        let state = self.load(&mut tx, scope, false).await?;
        let value = f(&state)?;
        tx.commit().await.map_err(|e| storage("PgStore::read", e))?;
        Ok(value)
    }
    pub(crate) async fn tx<R>(
        &self,
        scope: Scope<'_>,
        f: impl FnOnce(&mut Ledger) -> Result<R>,
    ) -> Result<R> {
        // Boxed so that every store future stays small in its callers' frames.
        Box::pin(self.tx_record(scope, |state| f(state).map(|value| (value, None)))).await
    }
    #[inline(never)]
    pub(crate) fn reserve_operation<'a>(
        &'a self,
        claim: &'a Claim,
        request: &'a DispatchRequest,
        options: &'a ReservationOptions<'a>,
        stage: impl FnOnce(&mut Ledger) -> Result<(Operation, Option<ReservationFence>)> + Send + 'a,
    ) -> impl Future<Output = Result<Operation>> + Send + 'a {
        Box::pin(async move {
            let mut tx = self.execution_write().await?;
            let result = async {
                let staged = self
                    .write_reservation(&mut tx, Scope::Begin(&claim.run, request), stage)
                    .await;
                // Save acquires the slot permits before an intent can commit.
                // A budget or capacity refusal can also reflect a stale selection.
                if options.selection_window().is_some()
                    && matches!(
                        &staged,
                        Ok((_, Some(_)))
                            | Err(Error::BudgetAtLimit
                                | Error::ReservationDenied
                                | Error::UsageUnknown
                                | Error::Backpressure)
                    )
                {
                    options.validate_time(reservation_clock(&mut *tx).await?)?;
                }
                let (mut op, bounds) = staged?;
                let now = options.now();
                if let Some(fence) = bounds {
                    if now >= fence.lease_until {
                        return Err(Error::OwnershipLost);
                    }
                    if fence.deadline.is_some_and(|at| now >= at) {
                        return Err(Error::Deadline);
                    }
                    if now != op.created_at {
                        self.update_attempt(
                            &mut tx,
                            ["created_at"],
                            json!({
                                "id": op.id, "created_at": now,
                            }),
                        )
                        .await?;
                        op.created_at = now;
                    }
                }
                self.set_capacity_wait(&mut tx, claim, now, None, None)
                    .await?;
                Ok(op)
            }
            .await;
            match result {
                Ok(op) => {
                    self.commit(tx).await?;
                    Ok(op)
                }
                Err(error) => {
                    tx.rollback()
                        .await
                        .map_err(|e| storage("PgStore::reserve_operation", e))?;
                    Err(error)
                }
            }
        })
    }

    // Construct the large debug-build future outside the caller's poll frame.
    #[inline(never)]
    fn write_reservation<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        scope: Scope<'a>,
        stage: impl FnOnce(&mut Ledger) -> Result<(Operation, Option<ReservationFence>)> + 'a,
    ) -> impl Future<Output = Result<(Operation, Option<ReservationFence>)>> + 'a {
        Box::pin(self.write_scoped_with_allowance(conn, scope, |state| {
            stage(state).map(|value| (value, None))
        }))
    }

    pub(crate) async fn tx_record<R>(
        &self,
        scope: Scope<'_>,
        f: impl FnOnce(&mut Ledger) -> Result<(R, Option<models::AllowanceCharge>)>,
    ) -> Result<R> {
        let mut tx = self.execution_write().await?;
        match self.write_scoped_with_allowance(&mut tx, scope, f).await {
            Ok(result) => {
                self.commit(tx).await?;
                Ok(result)
            }
            Err(error) => {
                // A failed write can hold queue row locks. Finish releasing them
                // before returning to callers that immediately poll with SKIP LOCKED.
                tx.rollback()
                    .await
                    .map_err(|e| storage("PgStore::tx_record", e))?;
                Err(error)
            }
        }
    }

    pub(crate) async fn tx_in<R>(
        &self,
        outer: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        scope: Scope<'_>,
        f: impl FnOnce(&mut Ledger) -> Result<R>,
    ) -> Result<R> {
        // A failed call must not leave partial permits or writes in a host transaction.
        let mut tx = sqlx::Acquire::begin(&mut *outer)
            .await
            .map_err(|e| storage("PgStore::tx_in", e))?;
        let result = async {
            sqlx::Executor::execute(&mut *tx, WRITE_SETTINGS)
                .await
                .map_err(|e| storage("PgStore::tx_in", e))?;
            self.write_scoped(&mut tx, scope, f).await
        }
        .await;
        match result {
            Ok(value) => {
                // RELEASE SAVEPOINT only; the caller owns the outer COMMIT.
                tx.commit()
                    .await
                    .map_err(|e| storage("PgStore::tx_in", e))?;
                Ok(value)
            }
            Err(error) => {
                tx.rollback()
                    .await
                    .map_err(|e| storage("PgStore::tx_in", e))?;
                Err(error)
            }
        }
    }
    /// Apply one scoped transition in a configured transaction whose caller
    /// rolls back the transaction or its candidate savepoint on error.
    pub(crate) async fn write_scoped<R>(
        &self,
        conn: &mut PgConnection,
        scope: Scope<'_>,
        f: impl FnOnce(&mut Ledger) -> Result<R>,
    ) -> Result<R> {
        self.write_scoped_with_allowance(conn, scope, |state| f(state).map(|value| (value, None)))
            .await
    }

    async fn write_scoped_with_allowance<R>(
        &self,
        conn: &mut PgConnection,
        scope: Scope<'_>,
        f: impl FnOnce(&mut Ledger) -> Result<(R, Option<models::AllowanceCharge>)>,
    ) -> Result<R> {
        let mut state = Box::pin(self.load(conn, scope, true)).await?;
        let mut before = state.clone();
        let (value, allowance) = f(&mut state)?;
        if let Scope::Run(run, Mode::SettleClose) = scope {
            for op in state.operations.values().filter(|op| {
                op.request.kind == OperationKind::Sandbox
                    && op.state == OperationState::Unknown
                    && op.settled
                    && !before.operations[&op.id].settled
            }) {
                Box::pin(self.settle_execution_cost_at_reservation(conn, run, &op.id)).await?;
            }
            if self.has_unreclaimed_executions(conn, run).await? {
                return Err(Error::Pending("execution not reclaimed".into()));
            }
            if state.phase_children_pending {
                return Err(Error::Pending("child Run cleanup".into()));
            }
        }
        if let Some(charge) = allowance {
            let included = self.consume_allowance_in(conn, &charge.debit, true).await?;
            charge.check_included(included)?;
        }
        Box::pin(self.prepare_unsuccessful_purge(conn, &mut before, &mut state)).await?;
        Box::pin(self.save(conn, &before, &state)).await?;
        if let Scope::Send(claim, id, _, now) = scope
            && !before.slots.contains_key(id)
            && state.slots.contains_key(id)
        {
            // Send acquisition transferred its retry credit to the new permit.
            self.set_capacity_wait(conn, claim, now, None, None).await?;
        }
        if self.fail_next.swap(false, Ordering::SeqCst) {
            sqlx::query("SELECT 1/0")
                .execute(conn)
                .await
                .map_err(|e| storage("PgStore::tx_in", e))?;
        }
        Ok(value)
    }

    pub(crate) async fn commit(&self, mut tx: sqlx::Transaction<'_, sqlx::Postgres>) -> Result<()> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            let fault = sqlx::query("SELECT 1/0").execute(&mut *tx).await;
            tx.rollback()
                .await
                .map_err(|e| storage("PgStore::commit", e))?;
            fault.map_err(|e| storage("PgStore::commit", e))?;
            return Err(Error::Storage);
        }
        tx.commit().await.map_err(|e| storage("PgStore::commit", e))
    }
    async fn rows(
        &self,
        conn: &mut PgConnection,
        table: &str,
        filter: &str,
        args: &[&str],
        lock: bool,
    ) -> Result<Vec<Value>> {
        let projection = match table {
            "attempts" => self.attempt_projection("t"),
            // Decode each specification as its own document so the row
            // wrapper does not consume a level of the JSON depth limit.
            "runs" => "to_jsonb(t) - ARRAY['spec','request_spec'], t.spec, t.request_spec".into(),
            _ => "to_jsonb(t)".into(),
        };
        let sql = format!(
            "SELECT {projection} FROM {}.{table} t WHERE {filter}{}",
            self.schema,
            if lock { " FOR UPDATE" } else { "" }
        );
        let mut q = sqlx::query(&sql);
        for arg in args {
            q = q.bind(*arg);
        }
        q.try_map(|row: sqlx::postgres::PgRow| {
            let mut value: Value = row.try_get(0)?;
            if table == "runs" {
                value["spec"] = row.try_get::<Value, _>(1)?;
                value["request_spec"] = row.try_get::<Value, _>(2)?;
            }
            Ok(value)
        })
        .fetch_all(conn)
        .await
        .map_err(|e| storage("PgStore::rows", e))
    }
    pub(crate) fn attempt_projection(&self, alias: &str) -> String {
        // Shadowed bodies are only needed by SQL when comparing stored values.
        let control = format!("{alias}.control_result <> 'null'::jsonb");
        // A reservation closure retains the evidence even with a control result.
        let hide_evidence =
            format!(r#"{control} AND {alias}.settled AND {alias}.state <> '"Unknown"'::jsonb"#);
        let fields = ATTEMPT_COLUMNS
            .split(',')
            .map(|column| {
                let value = match column {
                    "result" => format!("CASE WHEN {control} THEN NULL ELSE {alias}.{column} END"),
                    "unsettled_result" => {
                        format!("CASE WHEN {hide_evidence} THEN NULL ELSE {alias}.{column} END")
                    }
                    "usage_observations" => format!(
                        "CASE WHEN {hide_evidence} THEN '[]'::jsonb ELSE {alias}.{column} END"
                    ),
                    _ => format!("{alias}.{column}"),
                };
                format!("'{column}', {value}")
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "jsonb_build_object({fields}, 'budget_accounts',
                ARRAY(SELECT p.account_id FROM {}.attempt_accounts p
                      WHERE p.attempt_id={alias}.id ORDER BY p.account_id COLLATE \"C\"))",
            self.schema,
        )
    }
    async fn session(
        &self,
        conn: &mut PgConnection,
        s: &mut Ledger,
        tenant: &str,
        id: Option<&str>,
        write: bool,
    ) -> Result<()> {
        if let Some(id) = id {
            let k = session_key(tenant, id);
            if write {
                sqlx::query(&format!(
                    "INSERT INTO {}.sessions(key) VALUES($1) ON CONFLICT DO NOTHING",
                    self.schema
                ))
                .bind(&k)
                .execute(&mut *conn)
                .await
                .map_err(|e| storage("PgStore::session", e))?;
            }
            for v in self.rows(conn, "sessions", "key=$1", &[&k], write).await? {
                s.sessions.insert(
                    k.clone(),
                    (
                        decode(v["sequence"].clone())?,
                        decode(v["context_revision"].clone())?,
                    ),
                );
            }
        }
        Ok(())
    }
    async fn accounts(
        &self,
        conn: &mut PgConnection,
        s: &mut Ledger,
        roots: &[&str],
        stored_ids: &[&str],
        write: bool,
    ) -> Result<()> {
        // Topology is immutable. Discover IDs first, then lock *all* accounts in ID order.
        let sql = format!(
            "WITH RECURSIVE chain AS (
                SELECT id,parent FROM {schema}.budget_accounts WHERE id=ANY($1)
                UNION SELECT a.id,a.parent FROM {schema}.budget_accounts a JOIN chain c ON a.id=c.parent
            )
            SELECT to_jsonb(a) FROM {schema}.budget_accounts a
            WHERE a.id IN (SELECT id FROM chain) OR a.id=ANY($2)
            ORDER BY a.id{}",
            if write { " FOR UPDATE OF a" } else { "" },
            schema = self.schema,
        );
        for v in sqlx::query_scalar::<_, Value>(&sql)
            .bind(roots)
            .bind(stored_ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::accounts", e))?
        {
            let a: Account = decode(v)?;
            s.accounts.insert(a.id.clone(), a);
        }
        Ok(())
    }
    async fn phase_children_pending(&self, conn: &mut PgConnection, h: &RunHandle) -> Result<bool> {
        sqlx::query_scalar(&format!(
            "WITH RECURSIVE descendants AS (
                SELECT tenant,id,state,stop,cleanup,settlement,erasure,delivery
                FROM {schema}.runs WHERE parent_tenant=$1 AND parent_id=$2
                UNION ALL
                SELECT r.tenant,r.id,r.state,r.stop,r.cleanup,r.settlement,r.erasure,r.delivery
                FROM {schema}.runs r JOIN descendants d
                    ON r.parent_tenant=d.tenant AND r.parent_id=d.id
            )
            SELECT EXISTS (SELECT FROM descendants r WHERE {pending})",
            pending = child_pending(&self.schema),
            schema = self.schema,
        ))
        .bind(&h.tenant)
        .bind(&h.id)
        .fetch_one(conn)
        .await
        .map_err(|e| storage("PgStore::phase_children_pending", e))
    }

    async fn load_settlement_children(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
        state: &mut Ledger,
    ) -> Result<()> {
        // Lock parent before children, and the whole tree before budget accounts.
        // Child admission takes the parent lock; cleanup and settlement take the
        // child's lock before they can change readiness or touch the accounts.
        let query = format!(
            "SELECT handle, {pending} FROM {schema}.runs r
             WHERE parent_tenant=$1 AND parent_id=$2 ORDER BY tenant,id FOR UPDATE",
            pending = child_pending(&self.schema),
            schema = self.schema,
        );
        let mut parents = VecDeque::from([run.clone()]);
        while let Some(parent) = parents.pop_front() {
            let children: Vec<(Value, bool)> = sqlx::query_as(&query)
                .bind(&parent.tenant)
                .bind(&parent.id)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| storage("PgStore::load_settlement_children", e))?;
            for (handle, pending) in children {
                let child: RunHandle = decode(handle)?;
                state.phase_children_pending |= pending;
                if parent == *run && !pending {
                    state.ready_settlement_children.insert(child.clone());
                }
                parents.push_back(child);
            }
        }
        Ok(())
    }

    async fn load_child(
        &self,
        conn: &mut PgConnection,
        h: &RunHandle,
        operation_key: &str,
        spec: &RunSpec,
        write: bool,
    ) -> Result<Ledger> {
        // Lock identity, both sessions in stable order, parent, accounts, then permits.
        // Reusing scoped loaders below only reacquires locks already held by this tx.
        let (parent, phase, erasure): (Value, Option<Value>, Option<String>) =
            sqlx::query_as(&format!(
                "SELECT spec,phase,erasure FROM {}.runs WHERE tenant=$1 AND id=$2",
                self.schema
            ))
            .bind(&h.tenant)
            .bind(&h.id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::load_child", e))?
            .ok_or(Error::NotFound)?;
        if erasure.is_some() {
            return Err(Error::Closed);
        }
        let parent: RunSpec = decode(parent)?;
        let phase: Option<PhaseState> = decode(phase.unwrap_or(Value::Null))?;
        let stored_key = PhaseState::child_operation_key(phase.as_ref(), operation_key);
        let effective = engine::child_spec(h, &stored_key, spec, &parent);
        let spec = &effective;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!(
                "{}:request:{}",
                self.schema,
                json!([spec.tenant, spec.principal, spec.request_key])
            ))
            .execute(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::load_child", e))?;
        let sessions: std::collections::BTreeSet<_> =
            [parent.session.as_deref(), spec.session.as_deref()]
                .into_iter()
                .flatten()
                .collect();
        let mut locked_sessions = Ledger::default();
        for id in sessions {
            self.session(conn, &mut locked_sessions, &h.tenant, Some(id), write)
                .await?;
        }
        let request = DispatchRequest::new(
            &stored_key,
            OperationKind::ChildRun,
            "child",
            Value::Null,
            Amount::default(),
        );
        let mut parent_state = Box::pin(self.load(conn, Scope::Begin(h, &request), write)).await?;
        let locked = parent_state.runs.get(&key(h)).ok_or(Error::NotFound)?;
        if PhaseState::child_operation_key(locked.phase.as_ref(), operation_key) != stored_key {
            return Err(Error::OwnershipLost);
        }
        // Session/parent membership is immutable. Read the lineage to reject
        // session predecessor cycles without locking ancestors in reverse order.
        let mut ancestor = parent.parent.clone();
        while let Some(h) = ancestor {
            let values = self
                .rows(
                    conn,
                    "runs",
                    "tenant=$1 AND id=$2",
                    &[&h.tenant, &h.id],
                    false,
                )
                .await?;
            let value = values.into_iter().next().ok_or(Error::NotFound)?;
            let run = load_run(&mut parent_state, value)?;
            ancestor = run.spec.parent.clone();
            parent_state.runs.insert(key(&h), run);
        }
        let child_state = Box::pin(self.load(conn, Scope::Start(spec), write)).await?;
        parent_state.runs.extend(child_state.runs);
        parent_state.requests.extend(child_state.requests);
        parent_state.accounts.extend(child_state.accounts);
        parent_state.sessions.extend(child_state.sessions);
        Ok(parent_state)
    }
    pub(crate) async fn load(
        &self,
        conn: &mut PgConnection,
        scope: Scope<'_>,
        write: bool,
    ) -> Result<Ledger> {
        if let Scope::Owner(run, command_key) = scope {
            // Keep this owner-only future out of ordinary driver/store stack frames.
            return Box::pin(self.load_owner(conn, run, command_key, write)).await;
        }
        if let Scope::Child(h, operation_key, spec) = &scope {
            // Keep child-admission state off every ordinary driver/store future's stack.
            return Box::pin(self.load_child(conn, h, operation_key, spec, write)).await;
        }
        let mut s = Ledger::default();
        let budget_scope = scope;
        let (scope, selection, selected_slot) = match scope {
            Scope::Attempt(h, id, budget) | Scope::Send(Claim { run: h, .. }, id, budget, _) => (
                Scope::Run(h, if budget { Mode::Work } else { Mode::Ops }),
                if budget {
                    Selection::Outstanding(id)
                } else {
                    Selection::Exact(id)
                },
                Some(id.to_owned()),
            ),
            Scope::Settle(h, id) => (Scope::Run(h, Mode::Work), Selection::Outstanding(id), None),
            Scope::Begin(h, request) => (
                Scope::Run(h, Mode::Work),
                match &request.extension {
                    Some(extension) => {
                        Selection::Extension(&request.key, &extension.source_operation)
                    }
                    None => Selection::Logical(&request.key),
                },
                Some(format!("{}:{}:{}", key(h), request.key, request.attempt)),
            ),
            Scope::Cancel(h) => (Scope::Run(h, Mode::Tree), Selection::All, None),
            Scope::Logical(h, k) => (Scope::Run(h, Mode::Ops), Selection::Logical(k), None),
            scope => (scope, Selection::All, None),
        };
        match scope {
            Scope::Cancel(..)
            | Scope::Attempt(..)
            | Scope::Send(..)
            | Scope::Settle(..)
            | Scope::Begin(..)
            | Scope::Logical(..)
            | Scope::Child(..)
            | Scope::Owner(..) => {
                unreachable!("normalized scope")
            }

            Scope::Account(id) => {
                if let Some(id) = id {
                    for v in self
                        .rows(conn, "budget_accounts", "id=$1", &[id], false)
                        .await?
                    {
                        let a: Account = decode(v)?;
                        s.accounts.insert(a.id.clone(), a);
                    }
                }
            }
            Scope::Request(spec) => {
                for v in self
                    .rows(
                        conn,
                        "runs",
                        "tenant=$1 AND principal=$2 AND request_key=$3 AND NOT service_root",
                        &[&spec.tenant, &spec.principal, &spec.request_key],
                        false,
                    )
                    .await?
                {
                    let r = load_run(&mut s, v)?;
                    s.runs.insert(key(&r.handle), r);
                }
            }
            Scope::Start(spec) => {
                // Only duplicate reception of the same identity contends on this lock.
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                    .bind(format!(
                        "{}:request:{}",
                        self.schema,
                        json!([spec.tenant, spec.principal, spec.request_key])
                    ))
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::load", e))?;
                for v in self
                    .rows(
                        conn,
                        "runs",
                        "tenant=$1 AND principal=$2 AND request_key=$3 AND NOT service_root",
                        &[&spec.tenant, &spec.principal, &spec.request_key],
                        write,
                    )
                    .await?
                {
                    let r = load_run(&mut s, v)?;
                    s.runs.insert(key(&r.handle), r);
                }
                // An existing receipt requires no new admission or parent/session mutation.
                let new = s.runs.is_empty();
                if new {
                    self.session(conn, &mut s, &spec.tenant, spec.session.as_deref(), write)
                        .await?;
                }
                if let Some(h) = &spec.parent {
                    for v in self
                        .rows(
                            conn,
                            "runs",
                            "tenant=$1 AND id=$2",
                            &[&h.tenant, &h.id],
                            write && new,
                        )
                        .await?
                    {
                        let r = load_run(&mut s, v)?;
                        s.runs.insert(key(h), r);
                    }
                }
                if new {
                    self.accounts(conn, &mut s, &[&spec.account], &[], false)
                        .await?;
                }
            }
            Scope::Run(h, mode) => {
                if !matches!(
                    mode,
                    Mode::Bare | Mode::Claim | Mode::Tree | Mode::Close | Mode::SettleClose
                ) {
                    // Session precedes Run locks. Run identity/session membership are immutable.
                    let session: Option<Option<String>> = sqlx::query_scalar(&format!(
                        "SELECT session_id FROM {}.runs WHERE tenant=$1 AND id=$2",
                        self.schema
                    ))
                    .bind(&h.tenant)
                    .bind(&h.id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::load", e))?;
                    if let Some(Some(id)) = session {
                        self.session(conn, &mut s, &h.tenant, Some(&id), write)
                            .await?;
                    }
                }
                let mut tree = matches!(mode, Mode::Tree);
                let mut pending = VecDeque::from([h.clone()]);
                while let Some(at) = pending.pop_front() {
                    for v in self
                        .rows(
                            conn,
                            "runs",
                            "tenant=$1 AND id=$2",
                            &[&at.tenant, &at.id],
                            write,
                        )
                        .await?
                    {
                        let r = load_run(&mut s, v)?;
                        tree |= at == *h && matches!(mode, Mode::Close) && r.phase.is_some();
                        s.runs.insert(key(&at), r);
                        if tree {
                            // Discover children only after locking their parent: child admission
                            // takes the same parent lock, so newly committed descendants cannot escape.
                            for v in self
                                .rows(
                                    conn,
                                    "runs",
                                    "parent_tenant=$1 AND parent_id=$2 AND erasure IS NULL ORDER BY tenant,id",
                                    &[&at.tenant, &at.id],
                                    false,
                                )
                                .await?
                            {
                                let child = load_run(&mut s, v)?;
                                pending.push_back(child.handle);
                            }
                        }
                    }
                }
                if let Some(r) = s.runs.get(&key(h)).cloned() {
                    if !matches!(
                        mode,
                        Mode::Bare | Mode::Claim | Mode::Tree | Mode::Close | Mode::SettleClose
                    ) && let Some(id) = &r.spec.session
                    {
                        // Only one active predecessor is needed to enforce the input order.
                        for v in self.rows(conn,"runs","tenant=$1 AND session_id=$2 AND sequence < $3::numeric AND NOT (state ? 'Terminal') ORDER BY sequence LIMIT 1", &[&h.tenant,id,&r.sequence.to_string()],false).await? {
                            let prior = load_run(&mut s, v)?; s.runs.insert(key(&prior.handle),prior);
                        }
                    }
                    // The parent lock serializes direct child admission. A
                    // descendant can add work only while nonterminal, which
                    // this snapshot treats as a pending phase close.
                    if r.phase.is_some() && matches!(mode, Mode::Finalize | Mode::Phase) {
                        s.phase_children_pending =
                            Box::pin(self.phase_children_pending(conn, h)).await?;
                    }
                    if matches!(mode, Mode::SettleClose) {
                        Box::pin(self.load_settlement_children(conn, h, &mut s)).await?;
                        // Late-result writes and rejections acquire the same Run lock.
                        s.unreviewed_late_attempts = sqlx::query_scalar(&format!(
                            "SELECT a.id FROM {schema}.attempts a
                             WHERE a.tenant=$1 AND a.run_id=$2 AND NOT a.settled
                             AND EXISTS (SELECT FROM {schema}.late_results l
                                         WHERE l.operation=a.id AND NOT l.rejected)",
                            schema = self.schema,
                        ))
                        .bind(&h.tenant)
                        .bind(&h.id)
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(|e| storage("PgStore::load", e))?
                        .into_iter()
                        .collect();
                    }
                }
                let handles: Vec<_> = if tree {
                    s.runs.values().map(|r| r.handle.clone()).collect()
                } else {
                    vec![h.clone()]
                };
                for at in handles {
                    if matches!(mode, Mode::Close | Mode::Tree | Mode::SettleClose)
                        && s.runs.get(&key(&at)).is_some_and(|run| {
                            run.stop != Progress::Confirmed || run.cleanup != Progress::Confirmed
                        })
                        && sqlx::query_scalar(&format!(
                            "SELECT {}.run_has_retained_effects($1,$2,$3)",
                            self.schema
                        ))
                        .bind(&at.tenant)
                        .bind(&at.id)
                        // Ordinary terminal transitions already track reclamation via executions.
                        .bind(
                            matches!(mode, Mode::SettleClose)
                                || matches!(budget_scope, Scope::Cancel(_)),
                        )
                        .fetch_one(&mut *conn)
                        .await
                        .map_err(|e| storage("PgStore::load retained effects", e))?
                    {
                        s.retained_effects.insert(at.clone());
                    }
                    if matches!(
                        mode,
                        Mode::Ops
                            | Mode::Work
                            | Mode::Tree
                            | Mode::Finalize
                            | Mode::Phase
                            | Mode::Close
                            | Mode::SettleClose
                            | Mode::Claim
                    ) {
                        let mut args = vec![at.tenant.as_str(), at.id.as_str()];
                        let filter = match selection {
                            Selection::All if matches!(mode, Mode::SettleClose) => {
                                r#"tenant=$1 AND run_id=$2 AND
                                    (NOT settled OR (state='"Unknown"'::jsonb AND send_count>0))"#
                            }
                            Selection::All
                                if matches!(mode, Mode::Tree | Mode::Close | Mode::Claim) =>
                            {
                                "tenant=$1 AND run_id=$2 AND NOT settled"
                            }
                            Selection::All => "tenant=$1 AND run_id=$2",
                            Selection::Exact(id) => {
                                args.push(id);
                                "id=$3"
                            }
                            Selection::Outstanding(id) => {
                                args.push(id);
                                "(tenant=$1 AND run_id=$2 AND NOT settled) OR id=$3"
                            }
                            Selection::Extension(k, id) => {
                                args.push(k);
                                args.push(id);
                                "tenant=$1 AND run_id=$2 AND (operation_key=$3 OR id=$4)"
                            }
                            Selection::Logical(k) => {
                                args.push(k);
                                "tenant=$1 AND run_id=$2 AND operation_key=$3"
                            }
                        };
                        // All placeholders have a declared type even for exact-ID lookups.
                        let filter = if matches!(selection, Selection::Exact(_)) {
                            "id=$3 AND $1::text IS NOT NULL AND $2::text IS NOT NULL"
                        } else {
                            filter
                        };
                        for v in self.rows(conn, "attempts", filter, &args, false).await? {
                            let op = decode_operation(v)?;
                            s.operations.insert(op.id.clone(), op);
                        }
                    }
                    if selected_slot.is_some()
                        || matches!(
                            mode,
                            Mode::Claim
                                | Mode::Work
                                | Mode::Phase
                                | Mode::Tree
                                | Mode::Close
                                | Mode::SettleClose
                        )
                    {
                        if let Some(k) = &selected_slot {
                            for v in self.rows(conn, "slots", "key=$1", &[k], false).await? {
                                add_slot(&mut s, v)?;
                            }
                        } else {
                            for v in self
                                .rows(
                                    conn,
                                    "slots",
                                    "tenant=$1 AND run=$2",
                                    &[&at.tenant, &at.id],
                                    false,
                                )
                                .await?
                            {
                                add_slot(&mut s, v)?;
                            }
                        }
                    }
                    if matches!(
                        mode,
                        Mode::Claim | Mode::Tree | Mode::Close | Mode::Phase | Mode::SettleClose
                    ) {
                        for v in self
                            .rows(conn, "queue_entries", "key=$1", &[&key(&at)], false)
                            .await?
                        {
                            add_queue(&mut s, v)?;
                        }
                    }
                }
                if matches!(
                    mode,
                    Mode::Budget
                        | Mode::Work
                        | Mode::Finalize
                        | Mode::Phase
                        | Mode::Claim
                        | Mode::Tree
                        | Mode::Close
                        | Mode::SettleClose
                ) && let Some(run) = s.runs.get(&key(h))
                {
                    let account = run.spec.account.clone();
                    let (mut roots, mut stored) = (vec![], vec![]);
                    match budget_scope {
                        Scope::Begin(_, request) => {
                            if selected_slot.as_ref().is_some_and(|id| {
                                s.operations
                                    .get(id)
                                    .is_none_or(Operation::released_by_worker)
                            }) {
                                roots.push(account.as_str());
                                roots.extend(
                                    request.shared_budget_accounts.iter().map(String::as_str),
                                );
                            }
                        }
                        Scope::Attempt(_, id, _)
                        | Scope::Send(_, id, _, _)
                        | Scope::Settle(_, id) => {
                            if let Some(op) = s.operations.get(id).filter(|op| op.run == *h) {
                                stored.extend(op.budget_accounts.iter().cloned());
                                if op.request.outcome_retry
                                    && let Some(previous) = s.operations.values().find(|previous| {
                                        previous.run == *h
                                            && !previous.settled
                                            && previous.request.key == op.request.key
                                            && previous.request.attempt.checked_add(1)
                                                == Some(op.request.attempt)
                                    })
                                {
                                    stored.extend(previous.budget_accounts.iter().cloned());
                                }
                            }
                        }
                        _ if matches!(mode, Mode::Claim | Mode::Tree | Mode::Close) => {
                            stored.extend(
                                s.operations
                                    .values()
                                    .filter(|op| op.before_body())
                                    .flat_map(|op| op.budget_accounts.iter().cloned()),
                            );
                        }
                        _ if matches!(mode, Mode::SettleClose) => {
                            stored.extend(
                                s.operations
                                    .values()
                                    .filter(|op| !op.settled)
                                    .flat_map(|op| op.budget_accounts.iter().cloned()),
                            );
                        }
                        _ if matches!(mode, Mode::Work) => {
                            roots.push(account.as_str());
                            stored.extend(
                                s.operations
                                    .values()
                                    .filter(|op| !op.settled)
                                    .flat_map(|op| op.budget_accounts.iter().cloned()),
                            );
                        }
                        _ => roots.push(account.as_str()),
                    }
                    let ids: Vec<_> = stored.iter().map(String::as_str).collect();
                    if !roots.is_empty() || !ids.is_empty() {
                        self.accounts(conn, &mut s, &roots, &ids, write).await?;
                    }
                }
            }
            Scope::Slot(k, run) => {
                // Same-key scheduler calls serialize; unrelated slot identities do not.
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                    .bind(format!("{}:slot:{k}", self.schema))
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::load", e))?;
                if let Some(run) = run {
                    self.guard_run_erasure(conn, run, write).await?;
                }
                for v in self.rows(conn, "slots", "key=$1", &[k], write).await? {
                    add_slot(&mut s, v)?;
                }
                for v in self.rows(conn, "attempts", "id=$1", &[k], false).await? {
                    let op = decode_operation(v)?;
                    s.operations.insert(op.id.clone(), op);
                }
            }
            Scope::Queue(e) => {
                if let Some(id) = e.key.strip_prefix(&format!("{}:", e.tenant)) {
                    let run = RunHandle {
                        tenant: e.tenant.clone(),
                        id: id.into(),
                    };
                    self.guard_run_erasure(conn, &run, write).await?;
                }
            }
        }
        Ok(s)
    }
    /// The column list is internal and fixed. Compound protocol values are JSONB;
    /// entity identity, lifetime and ownership each have their own relational row.
    async fn put(
        &self,
        conn: &mut PgConnection,
        table: &str,
        columns: &str,
        conflict: &str,
        value: Value,
    ) -> Result<()> {
        let cols: Vec<_> = columns.split(',').collect();
        let select = cols
            .iter()
            .map(|c| format!("x.{c}"))
            .collect::<Vec<_>>()
            .join(",");
        let update = cols
            .iter()
            .map(|c| format!("{c}=EXCLUDED.{c}"))
            .collect::<Vec<_>>()
            .join(",");
        sqlx::query(&format!("INSERT INTO {}.{table} ({columns}) SELECT {select} FROM jsonb_populate_record(NULL::{}.{table},$1) x ON CONFLICT ({conflict}) DO UPDATE SET {update}",self.schema,self.schema))
            .bind(value).execute(conn).await.map_err(|e| storage("PgStore::put", e))?;
        Ok(())
    }
    /// Compare the stored text with the locked row: jsonb equality treats 1 and 1.0
    /// as the same value. Only the names of distinct columns come back, including
    /// when a shadowed body is cleared.
    pub(crate) async fn update_attempt<'a>(
        &self,
        conn: &mut PgConnection,
        columns: impl IntoIterator<Item = &'a str>,
        new: Value,
    ) -> Result<()> {
        let comparisons = columns
            .into_iter()
            .map(|column| {
                format!("CASE WHEN t.{column}::text IS DISTINCT FROM x.{column}::text THEN '{column}' END")
            })
            .collect::<Vec<_>>()
            .join(",");
        let changed: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT array_remove(ARRAY[{comparisons}]::text[], NULL)
             FROM {schema}.attempts t, jsonb_populate_record(NULL::{schema}.attempts,$1) x
             WHERE t.id=x.id FOR UPDATE OF t",
            schema = self.schema,
        ))
        .bind(&new)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::update_attempt", e))?;
        if changed.iter().any(|column| column == "request") {
            sqlx::query(&format!(
                "SELECT {}.update_attempt_request($1,$2)",
                self.schema
            ))
            .bind(new["id"].as_str().ok_or(Error::Storage)?)
            .bind(&new["request"])
            .execute(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::update_attempt_request", e))?;
        }
        self.update_columns(
            conn,
            "attempts",
            changed
                .iter()
                .filter(|column| *column != "request")
                .map(String::as_str),
            "t.id=x.id",
            &new,
        )
        .await
    }

    async fn update_columns<'a>(
        &self,
        conn: &mut PgConnection,
        table: &str,
        columns: impl Iterator<Item = &'a str>,
        key: &str,
        new: &Value,
    ) -> Result<()> {
        let updates = columns
            .map(|column| format!("{column}=x.{column}"))
            .collect::<Vec<_>>();
        if !updates.is_empty() {
            sqlx::query(&format!(
                "UPDATE {schema}.{table} t SET {updates}
                 FROM jsonb_populate_record(NULL::{schema}.{table},$1) x WHERE {key}",
                schema = self.schema,
                updates = updates.join(","),
            ))
            .bind(new)
            .execute(conn)
            .await
            .map_err(|e| storage("PgStore::update_columns", e))?;
        }
        Ok(())
    }

    async fn prepare_unsuccessful_purge(
        &self,
        conn: &mut PgConnection,
        before: &mut Ledger,
        state: &mut Ledger,
    ) -> Result<()> {
        for (key, run) in &mut state.runs {
            if !run.unsuccessful_purge_candidate()
                || run.transcript_purged()
                || before.runs.get(key) == Some(run)
                || self.phase_children_pending(conn, &run.handle).await?
                || self.has_unreclaimed_executions(conn, &run.handle).await?
            {
                continue;
            }
            // Close and cancellation scopes load outstanding attempts only.
            // The Run lock serializes new observations until the purge commits.
            for value in self
                .rows(
                    conn,
                    "attempts",
                    "tenant=$1 AND run_id=$2",
                    &[&run.handle.tenant, &run.handle.id],
                    false,
                )
                .await?
            {
                let attempt = decode_operation(value)?;
                before
                    .operations
                    .entry(attempt.id.clone())
                    .or_insert_with(|| attempt.clone());
                state
                    .operations
                    .entry(attempt.id.clone())
                    .or_insert(attempt);
            }
            if state
                .operations
                .values()
                .any(|op| op.run == run.handle && !op.transcript_purge_ready())
            {
                continue;
            }
            for attempt in state
                .operations
                .values_mut()
                .filter(|op| op.run == run.handle)
            {
                attempt.clear_transcript();
            }
            let request = state.requests.get_mut(key).ok_or(Error::Storage)?;
            let fingerprint = sqlx::query_scalar(&format!(
                "SELECT request_fingerprint FROM {}.runs WHERE (tenant,id)=($1,$2)",
                self.schema
            ))
            .bind(&run.handle.tenant)
            .bind(&run.handle.id)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| storage("transcript purge fingerprint", e))?;
            request.clear_transcript();
            run.purge_transcript(fingerprint, None);
        }
        Ok(())
    }

    async fn save(&self, conn: &mut PgConnection, before: &Ledger, s: &Ledger) -> Result<()> {
        if !s.owner_receipts.is_empty() {
            Box::pin(self.save_owner(conn, before, s)).await?;
        }
        for (k, r) in &s.runs {
            if before.runs.get(k) != Some(r) {
                const COLUMNS: &str = "handle,spec,request_spec,service_root,schema,revision,sequence,owner,generation,state,checkpoint,cancel,stop,cleanup,settlement,settlement_retry,delivery,output,receipt,completion,phase,transcript_purge";
                let value = |ledger: &Ledger, run: &RunRecord| -> Result<Value> {
                    let mut value = json!(run);
                    value["request_spec"] = json!(ledger.requests.get(k).ok_or(Error::Storage)?);
                    value["service_root"] = json!(ledger.service_roots.contains(k));
                    Ok(value)
                };
                let new = value(s, r)?;
                if let Some(old) = before.runs.get(k) {
                    let prior = value(before, old)?;
                    let columns = COLUMNS
                        .split(',')
                        .filter(|column| prior.get(*column) != new.get(*column));
                    self.update_columns(
                        conn,
                        "runs",
                        columns,
                        "t.tenant=x.handle->>'tenant' AND t.id=x.handle->>'id'",
                        &new,
                    )
                    .await?;
                } else {
                    let columns = format!("{COLUMNS},request_fingerprint");
                    let mut new = new;
                    new["request_fingerprint"] = json!(digest(&new["request_spec"]));
                    sqlx::query(&format!(
                        "INSERT INTO {schema}.runs ({columns})
                         SELECT {columns} FROM jsonb_populate_record(NULL::{schema}.runs,$1)",
                        schema = self.schema
                    ))
                    .bind(new)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::insert_run", e))?;
                }
                if r.transcript_purged()
                    && !before.runs.get(k).is_some_and(RunRecord::transcript_purged)
                {
                    self.purge_transcript_copies(conn, &r.handle).await?;
                }
                if r.pending_phase().is_some()
                    && before
                        .runs
                        .get(k)
                        .and_then(RunRecord::pending_phase)
                        .is_none()
                {
                    self.purge_transcript_copies(conn, &r.handle).await?;
                    self.redact_owner_payloads(conn, &r.handle).await?;
                }
            }
        }
        for (k, a) in &s.accounts {
            if before.accounts.get(k) != Some(a) {
                self.put(
                    conn,
                    "budget_accounts",
                    "id,tenant,parent,\"limit\",reserved,used,unknown,exhausted,warnings,policy,quantity_reserved,quantity_used,quantity_warnings",
                    "id",
                    json!(a),
                )
                .await?;
            }
        }
        for (k, (sequence, revision)) in &s.sessions {
            if before.sessions.get(k) != s.sessions.get(k) {
                self.put(
                    conn,
                    "sessions",
                    "key,sequence,context_revision",
                    "key",
                    json!({"key":k,"sequence":sequence,"context_revision":revision}),
                )
                .await?;
            }
        }
        for (k, o) in &s.operations {
            let previous = before.operations.get(k);
            let purging = previous.is_some_and(|op| o.retired && !op.retired)
                || (s
                    .runs
                    .get(&key(&o.run))
                    .is_some_and(RunRecord::transcript_purged)
                    && !before
                        .runs
                        .get(&key(&o.run))
                        .is_some_and(RunRecord::transcript_purged));
            if previous != Some(o) || (purging && o.result_metadata_only) {
                let new = encode_operation(o)?;
                if previous.is_some() {
                    const RESULT_BODIES: [&str; 3] =
                        ["result", "unsettled_result", "usage_observations"];
                    let preserve_bodies = o.result_metadata_only && !purging;
                    let columns = ATTEMPT_COLUMNS
                        .split(',')
                        .filter(|column| !preserve_bodies || !RESULT_BODIES.contains(column));
                    Box::pin(self.update_attempt(conn, columns, new)).await?;
                } else {
                    sqlx::query(&format!(
                        "INSERT INTO {schema}.attempts ({ATTEMPT_COLUMNS})
                         SELECT {ATTEMPT_COLUMNS}
                         FROM jsonb_populate_record(NULL::{schema}.attempts,$1)",
                        schema = self.schema,
                    ))
                    .bind(new)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::insert_attempt", e))?;
                }
                let attributed = before.operations.get(k).map(|old| &old.budget_accounts);
                if attributed != Some(&o.budget_accounts) {
                    // A re-admitted attempt may be charged to other shared accounts.
                    if attributed.is_some() {
                        sqlx::query(&format!(
                            "DELETE FROM {}.attempt_accounts WHERE attempt_id=$1",
                            self.schema
                        ))
                        .bind(&o.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| storage("PgStore::save", e))?;
                    }
                    for account in &o.budget_accounts {
                        sqlx::query(&format!(
                            "INSERT INTO {}.attempt_accounts(attempt_id,account_id) VALUES($1,$2)",
                            self.schema
                        ))
                        .bind(&o.id)
                        .bind(account)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| storage("PgStore::save", e))?;
                    }
                }
            }
        }
        for (k, v) in &s.slots {
            if !before.slots.contains_key(k) {
                self.insert_slot(conn, v).await?;
            }
        }
        for k in before.slots.keys().filter(|k| !s.slots.contains_key(*k)) {
            sqlx::query(&format!("DELETE FROM {}.slots WHERE key=$1", self.schema))
                .bind(k)
                .execute(&mut *conn)
                .await
                .map_err(|e| storage("PgStore::save", e))?;
            self.free(conn, &format!("slot:{k}")).await?;
        }
        for e in &s.queue {
            if !before.queue.iter().any(|old| old.key == e.key) {
                self.insert_queue(conn, e).await?;
            }
        }
        for e in before
            .queue
            .iter()
            .filter(|e| !s.queue.iter().any(|new| new.key == e.key))
        {
            self.remove_queue(conn, &e.key).await?;
        }
        Ok(())
    }
    pub(crate) async fn initialize_capacity(&self, conn: &mut PgConnection) -> Result<()> {
        // Seed shared scopes before admitting any Run. Otherwise first use could
        // wait on another transaction's uncommitted initialization of free permits.
        for (kind, limit) in &self.capacity.global {
            self.seed_permits(conn, &format!("g:{kind:?}"), *limit)
                .await?;
        }
        for (group, limit) in &self.capacity.provider_quota {
            self.seed_permits(conn, &provider_quota_scope(group), *limit)
                .await?;
        }
        self.seed_permits(conn, "q:global", self.capacity.queue)
            .await
    }
    async fn seed_permits(&self, conn: &mut PgConnection, scope: &str, limit: usize) -> Result<()> {
        sqlx::query(&format!("INSERT INTO {}.capacity_slots(scope,ordinal) SELECT $1,n FROM generate_series(1,$2::bigint) n WHERE NOT EXISTS (SELECT 1 FROM {}.capacity_slots p WHERE p.scope=$1 AND p.ordinal=n) ON CONFLICT DO NOTHING",self.schema,self.schema))
            .bind(scope).bind(i64::try_from(limit).map_err(|e| storage("PgStore::seed_permits", e))?).execute(conn).await.map_err(|e| storage("PgStore::seed_permits", e))?;
        Ok(())
    }
    async fn permits(
        &self,
        conn: &mut PgConnection,
        holder: &str,
        scopes: Vec<(String, usize)>,
    ) -> Result<()> {
        for (scope, limit) in scopes {
            self.seed_permits(conn, &scope, limit).await?;
            let limit = i64::try_from(limit).map_err(|e| storage("PgStore::permits", e))?;
            let has_surplus_holders: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS (SELECT 1 FROM {}.capacity_slots
                 WHERE scope=$1 AND ordinal>$2 AND holder IS NOT NULL)",
                self.schema
            ))
            .bind(&scope)
            .bind(limit)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::permits", e))?;
            if has_surplus_holders {
                // While high ordinals drain, serialize the count and acquisition
                // for this scope. Once they are gone, bounded row locks suffice.
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                    .bind(format!("{}:capacity:{scope}", self.schema))
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| storage("PgStore::permits", e))?;
                let held: i64 = sqlx::query_scalar(&format!(
                    "SELECT count(*) FROM {}.capacity_slots WHERE scope=$1 AND holder IS NOT NULL",
                    self.schema
                ))
                .bind(&scope)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| storage("PgStore::permits", e))?;
                if held >= limit {
                    return Err(Error::Backpressure);
                }
            }
            let mut ordinal: Option<i64> = sqlx::query_scalar(&format!("SELECT ordinal FROM {}.capacity_slots WHERE scope=$1 AND ordinal<=$2 AND holder IS NULL ORDER BY ordinal FOR UPDATE SKIP LOCKED LIMIT 1",self.schema))
                .bind(&scope).bind(limit).fetch_optional(&mut *conn).await.map_err(|e| storage("PgStore::permits", e))?;
            if ordinal.is_none() {
                // A skipped free row is contention, not proof of exhaustion.
                // PostgreSQL rechecks holder after waiting for a concurrent
                // updater; lock_timeout bounds the wait and maps to TransientStorage.
                ordinal = sqlx::query_scalar(&format!("SELECT ordinal FROM {}.capacity_slots WHERE scope=$1 AND ordinal<=$2 AND holder IS NULL ORDER BY ordinal FOR UPDATE LIMIT 1",self.schema))
                    .bind(&scope).bind(limit).fetch_optional(&mut *conn).await.map_err(|e| storage("PgStore::permits", e))?;
            }
            let ordinal = ordinal.ok_or(Error::Backpressure)?;
            sqlx::query(&format!(
                "UPDATE {}.capacity_slots SET holder=$1 WHERE scope=$2 AND ordinal=$3",
                self.schema
            ))
            .bind(holder)
            .bind(scope)
            .bind(ordinal)
            .execute(&mut *conn)
            .await
            .map_err(|e| storage("PgStore::permits", e))?;
        }
        Ok(())
    }
    pub(crate) async fn free(&self, conn: &mut PgConnection, holder: &str) -> Result<()> {
        // Stable ordering also covers release of multiple permit scopes.
        sqlx::query(&format!("SELECT ordinal FROM {}.capacity_slots WHERE holder=$1 ORDER BY scope,ordinal FOR UPDATE",self.schema))
            .bind(holder).fetch_all(&mut *conn).await.map_err(|e| storage("PgStore::free", e))?;
        let freed = sqlx::query(&format!(
            "UPDATE {}.capacity_slots SET holder=NULL WHERE holder=$1",
            self.schema
        ))
        .bind(holder)
        .execute(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::free", e))?;
        if freed.rows_affected() > 0 && holder.starts_with("slot:") {
            self.notify_service_ready(conn).await?;
        }
        Ok(())
    }
    async fn insert_slot(&self, conn: &mut PgConnection, v: &SlotRequest) -> Result<()> {
        let kind = json!(v.kind);
        let inserted = sqlx::query(&format!(
            "INSERT INTO {}.slots(key,tenant,run,kind,provider_quota_group) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            self.schema
        ))
        .bind(&v.key)
        .bind(&v.tenant)
        .bind(&v.run)
        .bind(kind)
        .bind(&v.provider_quota_group)
        .execute(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::insert_slot", e))?
        .rows_affected();
        if inserted == 0 {
            let old = self.rows(conn, "slots", "key=$1", &[&v.key], false).await?;
            let mut state = Ledger::default();
            for v in old {
                add_slot(&mut state, v)?;
            }
            return if state.slots.get(&v.key) == Some(v) {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        let scopes = self.slot_scopes(v.kind, &v.tenant, &v.run, v.provider_quota_group.as_deref());
        self.permits(conn, &format!("slot:{}", v.key), scopes).await
    }

    pub(crate) fn slot_scopes(
        &self,
        kind: OperationKind,
        tenant: &str,
        run: &str,
        provider_quota_group: Option<&str>,
    ) -> Vec<(String, usize)> {
        let mut scopes = vec![
            (
                format!("g:{kind:?}"),
                *self.capacity.global.get(&kind).unwrap_or(&0),
            ),
            (
                format!("t:{}:{kind:?}", json!(tenant)),
                *self.capacity.tenant.get(&kind).unwrap_or(&0),
            ),
            (
                format!("r:{}:{kind:?}", json!([tenant, run])),
                *self.capacity.run.get(&kind).unwrap_or(&0),
            ),
        ];
        if let Some(group) = provider_quota_group {
            scopes.push((
                provider_quota_scope(group),
                *self.capacity.provider_quota.get(group).unwrap_or(&0),
            ));
        }
        scopes
    }
    async fn insert_queue(&self, conn: &mut PgConnection, e: &QueueEntry) -> Result<()> {
        sqlx::query(&format!(
            "INSERT INTO {}.queue_tenants(tenant) VALUES($1) ON CONFLICT DO NOTHING",
            self.schema
        ))
        .bind(&e.tenant)
        .execute(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::insert_queue", e))?;
        let n=sqlx::query(&format!("INSERT INTO {}.queue_entries(key,tenant,deadline,scheduling) VALUES($1,$2,$3::text::numeric,$4) ON CONFLICT DO NOTHING",self.schema))
            .bind(&e.key).bind(&e.tenant).bind(e.deadline.to_string()).bind(json!(e.scheduling)).execute(&mut *conn).await.map_err(|e| storage("PgStore::insert_queue", e))?.rows_affected();
        if n == 0 {
            let mut state = Ledger::default();
            for v in self
                .rows(conn, "queue_entries", "key=$1", &[&e.key], false)
                .await?
            {
                add_queue(&mut state, v)?;
            }
            return if state.queue.front().is_some_and(|old| {
                old.tenant == e.tenant
                    && old.scheduling == e.scheduling
                    && old.deadline == e.deadline
            }) {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        self.permits(
            conn,
            &format!("queue:{}", e.key),
            vec![
                ("q:global".into(), self.capacity.queue),
                (format!("q:{}", json!(e.tenant)), self.capacity.tenant_queue),
            ],
        )
        .await
    }
    pub(crate) async fn remove_queue(&self, conn: &mut PgConnection, k: &str) -> Result<()> {
        sqlx::query(&format!(
            "DELETE FROM {}.queue_entries WHERE key=$1",
            self.schema
        ))
        .bind(k)
        .execute(&mut *conn)
        .await
        .map_err(|e| storage("PgStore::remove_queue", e))?;
        self.free(conn, &format!("queue:{k}")).await
    }
    pub(crate) async fn take_queue(&self, now: u64) -> Result<Option<QueueEntry>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::take_queue", e))?;
        sqlx::Executor::execute(&mut *tx,"SET LOCAL synchronous_commit=on; SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='30s'").await.map_err(|e| storage("PgStore::take_queue", e))?;
        let expired: Option<String>=sqlx::query_scalar(&format!("SELECT key FROM {}.queue_entries WHERE deadline <= $1::text::numeric ORDER BY position FOR UPDATE SKIP LOCKED LIMIT 1",self.schema))
            .bind(now.to_string()).fetch_optional(&mut *tx).await.map_err(|e| storage("PgStore::take_queue", e))?;
        if let Some(k) = expired {
            self.remove_queue(&mut tx, &k).await?;
            self.commit(tx).await?;
            return Err(Error::QueueTimeout);
        }
        // Only dispatch ordering is coordinated. SKIP LOCKED means an idle worker
        // can poll again; no Run, reservation or slot call acquires this row.
        let policy: Option<(Option<String>, i32)> = sqlx::query_as(&format!(
            "SELECT last_tenant,priority_streak FROM {}.queue_policy WHERE singleton FOR UPDATE SKIP LOCKED",
            self.schema
        ))
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::take_queue", e))?;
        let Some((last_tenant, streak)) = policy else {
            return Ok(None);
        };
        let tenant: Option<String> = sqlx::query_scalar(&format!(
            "SELECT tenant FROM {}.queue_tenants t WHERE EXISTS (SELECT 1 FROM {}.queue_entries e WHERE e.tenant=t.tenant) ORDER BY CASE WHEN $1::text IS NULL OR tenant>$1 THEN 0 ELSE 1 END, CASE WHEN $1::text IS NULL THEN (SELECT min(position) FROM {}.queue_entries e WHERE e.tenant=t.tenant) END, tenant FOR UPDATE OF t SKIP LOCKED LIMIT 1",self.schema,self.schema,self.schema))
            .bind(last_tenant).fetch_optional(&mut *tx).await.map_err(|e| storage("PgStore::take_queue", e))?;
        let Some(tenant) = tenant else {
            return Ok(None);
        };
        let values: Vec<Value> = sqlx::query_scalar(&format!("SELECT to_jsonb(e) FROM {}.queue_entries e WHERE tenant=$1 ORDER BY position FOR UPDATE SKIP LOCKED", self.schema))
            .bind(&tenant).fetch_all(&mut *tx).await.map_err(|e| storage("PgStore::take_queue", e))?;
        let entries: Vec<QueueEntry> = values
            .into_iter()
            .map(|v| {
                let w: QueueWire = decode(v)?;
                Ok(QueueEntry {
                    key: w.key,
                    tenant: w.tenant,
                    scheduling: w.scheduling,
                    deadline: w.deadline,
                })
            })
            .collect::<Result<_>>()?;
        let Some(index) = runtrell::budget::queue_index(&entries, streak as usize) else {
            return Ok(None);
        };
        let e = entries[index].clone();
        let high = entries.iter().map(|e| e.scheduling.priority).max().unwrap();
        self.remove_queue(&mut tx, &e.key).await?;
        sqlx::query(&format!(
            "UPDATE {}.queue_policy SET last_tenant=$1,priority_streak=$2 WHERE singleton",
            self.schema
        ))
        .bind(&e.tenant)
        .bind(if e.scheduling.priority == high {
            streak.saturating_add(1).min(i32::from(u16::MAX))
        } else {
            0
        })
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::take_queue", e))?;
        self.commit(tx).await?;
        Ok(Some(QueueEntry {
            key: e.key,
            tenant: e.tenant,
            scheduling: e.scheduling,
            deadline: e.deadline,
        }))
    }
    pub async fn slot_count(&self, kind: OperationKind) -> Result<usize> {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {}.slots WHERE kind=$1",
            self.schema
        ))
        .bind(json!(kind))
        .fetch_one(&self.pool)
        .await
        .map_err(|e| storage("PgStore::slot_count", e))?;
        usize::try_from(n).map_err(|e| storage("PgStore::slot_count", e))
    }
    pub async fn queue_len(&self) -> Result<usize> {
        let n: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {}.queue_entries",
            self.schema
        ))
        .fetch_one(&self.pool)
        .await
        .map_err(|e| storage("PgStore::queue_len", e))?;
        usize::try_from(n).map_err(|e| storage("PgStore::queue_len", e))
    }
    #[cfg(feature = "test-support")]
    pub(crate) fn track_test_outcomes(&self) {
        let options = self.pool.connect_options();
        let schema = self.schema.clone();
        let projection = self.attempt_projection("a");
        let identity = format!(
            "{:?}",
            (
                options.get_host(),
                options.get_port(),
                options.get_database(),
                &schema
            )
        );
        runtrell::test_outcomes::track_store(Some(identity), move || async move {
            let pool = crate::pool_options()
                .max_connections(1)
                .connect_with(options.as_ref().clone())
                .await
                .expect("open test outcome reader");
            // Read the retained ledger in one snapshot. The regular RunStore
            // API rejects reads after an erasure fence, including settled rows.
            let sql = format!(
                "SELECT r.handle, r.request_key, r.state,
                    ARRAY(SELECT {projection} FROM {schema}.attempts a
                          WHERE a.tenant=r.tenant AND a.run_id=r.id ORDER BY a.id)
                 FROM {schema}.runs r ORDER BY r.tenant, r.id"
            );
            use sqlx::types::Json;
            type OutcomeRow = (Json<RunHandle>, String, Json<RunState>, Vec<Value>);
            let rows = sqlx::query_as::<_, OutcomeRow>(&sql)
                .fetch_all(&pool)
                .await
                .expect("read test outcome ledger");
            rows.into_iter()
                .map(|(Json(handle), request, Json(state), attempts)| {
                    let operations = attempts
                        .into_iter()
                        .map(|row| decode_operation(row).expect("decode test operation"));
                    runtrell::test_outcomes::observe(handle, request, &state, operations)
                })
                .collect()
        });
    }

    /// Discover Runs with outstanding work or held slots at the caller's Unix
    /// millisecond timestamp, omitting terminal settlement retries before their due time.
    pub async fn recovery_candidates(&self, now: u64) -> Result<Vec<RunHandle>> {
        let values: Vec<Value> = sqlx::query_scalar(&format!(
            "SELECT r.handle FROM {0}.runs r
             WHERE {SETTLEMENT_DUE} AND (
                NOT (r.state ? 'Terminal') OR r.stop IN ('\"Pending\"','\"Unknown\"')
                OR r.cleanup IN ('\"Pending\"','\"Unknown\"')
                OR r.settlement IN ('\"Pending\"','\"Unknown\"')
                OR EXISTS(SELECT 1 FROM {0}.slots s WHERE s.tenant=r.tenant AND s.run=r.id)
             ) ORDER BY r.tenant,r.id",
            self.schema,
        ))
        .bind(now.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| storage("PgStore::recovery_candidates", e))?;
        values.into_iter().map(decode).collect()
    }
    pub async fn held_slots(&self, run: &RunHandle) -> Result<Vec<SlotRequest>> {
        self.read(Scope::Run(run, Mode::Claim), |s| {
            engine::get(s, run)?;
            Ok(s.slots.values().cloned().collect())
        })
        .await
    }
}
fn provider_quota_scope(group: &str) -> String {
    format!("provider:{}", json!(group))
}

fn add_slot(s: &mut Ledger, v: Value) -> Result<()> {
    let w: SlotWire = decode(v)?;
    s.slots.insert(
        w.key.clone(),
        SlotRequest {
            key: w.key,
            tenant: w.tenant,
            run: w.run,
            kind: w.kind,
            provider_quota_group: w.provider_quota_group,
        },
    );
    Ok(())
}
fn add_queue(s: &mut Ledger, v: Value) -> Result<()> {
    let w: QueueWire = decode(v)?;
    s.queue.push_back(QueueEntry {
        key: w.key,
        tenant: w.tenant,
        scheduling: w.scheduling,
        deadline: w.deadline,
    });
    Ok(())
}

fn load_run(s: &mut Ledger, value: Value) -> Result<RunRecord> {
    if !value["erasure"].is_null() {
        return Err(Error::Closed);
    }
    let request = decode(value["request_spec"].clone())?;
    let service_root: bool = decode(value["service_root"].clone())?;
    let run: RunRecord = decode(value)?;
    let run_key = key(&run.handle);
    if service_root {
        s.service_roots.insert(run_key.clone());
    }
    s.requests.insert(run_key, request);
    Ok(run)
}
