// SPDX-License-Identifier: Apache-2.0
//! Durable dispatch for Runs registered by execution-service admission.
use crate::{
    engine::{claim_run, fence, get_mut},
    persistence::{Mode, SETTLEMENT_DUE, Scope},
    *,
};
use sqlx::{Acquire, Postgres, Transaction};

// A terminal cancellation may still need transcript cleanup after the last
// claim released its slot. Attempt it once per revision if the purge is blocked.
// A sealed phase keeps retrying until the host confirms its payload erasure.
const UNFINISHED: &str = "(NOT (r.state ? 'Terminal') OR r.stop IN ('\"Pending\"','\"Unknown\"')
    OR r.cleanup IN ('\"Pending\"','\"Unknown\"')
    OR r.settlement IN ('\"Pending\"','\"Unknown\"')
    OR (r.state->'Terminal' ? 'Cancelled' AND r.cancel IS NOT NULL AND r.transcript_purge IS NULL
        AND r.spec->>'transcript' IN ('purge_on_failure', 'purge_on_terminal')
        AND (s.yield_revision IS NULL OR r.revision > s.yield_revision
            OR r.phase->'seals'->-1->'purged_at' = 'null'::jsonb)))";

const ELIGIBLE: &str =
    "r.erasure IS NULL AND (r.lease_until IS NULL OR r.lease_until <= $1::text::numeric)
    AND (r.cancel IS NOT NULL OR r.state->>'Waiting' IS DISTINCT FROM $2)";
// A failed purge never holds a Run permit. This predicate is independent of
// dispatch eligibility and capacity, and remains true until cleanup commits.
const UNREADABLE_PURGE_PENDING: &str = "r.erasure IS NULL AND r.transcript_purge IS NULL
    AND r.state = '{\"Terminal\":{\"Failed\":\"invalid_stored_specification\"}}'
    AND (r.spec->>'transcript' IN ('retain', 'purge_on_success')) IS NOT TRUE";
pub(crate) const SERVICE_READY_CHANNEL: &str = "runtrell_service_ready";

// Count both physical holders and leased retries that have not yet attempted
// acquisition. The latter prevent one release from re-driving an entire lane.
// Configured limits also account for scopes whose slot rows are seeded lazily.
fn readiness(schema: &str) -> String {
    format!(
        "({SETTLEMENT_DUE} AND (CASE WHEN s.capacity_scopes IS NULL THEN s.ready_at <= $1::text::numeric
         ELSE (COALESCE(LEAST(
            CASE WHEN pg_input_is_valid(r.spec->>'deadline', 'numeric')
                 THEN (r.spec->>'deadline')::numeric END,
            s.capacity_deadline) <= $1::text::numeric, false) OR NOT EXISTS (
           SELECT 1 FROM jsonb_each_text(s.capacity_scopes) AS required(scope, capacity)
           WHERE required.capacity::bigint <=
             (SELECT count(*) FROM {schema}.capacity_slots slot
                WHERE slot.scope=required.scope AND slot.holder IS NOT NULL)
             + (SELECT count(*) FROM {schema}.service_runs retry
                  JOIN {schema}.runs owned ON (owned.tenant,owned.id)=(retry.tenant,retry.run_id)
                  WHERE retry.capacity_scopes ? required.scope
                    AND owned.lease_until > $1::text::numeric
                    AND (retry.tenant,retry.run_id)<>(s.tenant,s.run_id))
         )) END
         OR (r.cancel IS NOT NULL AND (s.yield_revision IS NULL OR r.revision > s.yield_revision))))"
    )
}

impl PgStore {
    // The caller holds the candidate's Run lock. Keep all results and accounting.
    // Free capacity only when the saved attempts and external effects are closed.
    async fn close_unreadable_service_run(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
    ) -> Result<bool> {
        let schema = &self.schema;
        let active_slot = format!("active:{}", engine::key(run));
        let closed = sqlx::query(&format!(
            "UPDATE {schema}.runs r SET owner=NULL, revision=revision+1,
                state='{{\"Terminal\":{{\"Failed\":\"invalid_stored_specification\"}}}}'
             WHERE (r.tenant,r.id)=($1,$2) AND NOT r.state ? 'Terminal'
               AND r.stop IN ('\"NotRequired\"','\"Confirmed\"')
               AND r.cleanup IN ('\"NotRequired\"','\"Confirmed\"')
               AND r.settlement IN ('\"NotRequired\"','\"Confirmed\"')
               AND ((r.stop, r.cleanup) = ('\"Confirmed\"','\"Confirmed\"')
                    OR NOT {schema}.run_has_retained_effects(r.tenant,r.id))
               AND r.delivery <> '\"Unknown\"' AND NOT r.delivery ? 'Accepted'
               AND NOT EXISTS (
                   SELECT FROM {schema}.attempts a
                   WHERE (a.tenant,a.run_id)=($1,$2)
                     AND (NOT a.settled OR a.unknown_usage OR a.unsettled_result IS NOT NULL
                          OR a.state NOT IN ('\"Applied\"','\"Failed\"')
                          OR EXISTS (SELECT FROM {schema}.late_results l WHERE l.operation=a.id))
               )
               AND NOT EXISTS (
                   SELECT FROM {schema}.executions e WHERE (e.tenant,e.run_id)=($1,$2) AND NOT e.reclaimed
               )
               AND NOT EXISTS (SELECT FROM {schema}.runs child WHERE (child.parent_tenant,child.parent_id)=($1,$2))
               AND NOT EXISTS (SELECT FROM {schema}.slots p WHERE (p.tenant,p.run)=($1,$2)
                               AND (p.key<>$3 OR p.kind<>'\"Run\"'))"
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .bind(&active_slot)
        .execute(&mut *conn)
        .await
        .map_err(|error| storage("service candidate closure", error))?
        .rows_affected() == 1;
        if closed {
            sqlx::query(&format!("DELETE FROM {schema}.slots WHERE key=$1"))
                .bind(&active_slot)
                .execute(&mut *conn)
                .await
                .map_err(|error| storage("service candidate slot release", error))?;
            self.free(conn, &format!("slot:{active_slot}")).await?;
            self.remove_queue(conn, &engine::key(run)).await?;
        }
        Ok(closed)
    }

    async fn purge_unreadable_service_run(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        run: &RunHandle,
    ) -> Result<()> {
        let schema = &self.schema;
        let mut purge = tx
            .begin()
            .await
            .map_err(|e| storage("transcript purge", e))?;
        let result = async {
            let row: Option<(Value, Value, Value)> = sqlx::query_as(&format!(
                "SELECT spec, request_spec, jsonb_build_object('request_key',request_key,'account',account,
                    'principal',principal,'session_id',session_id,'parent_tenant',parent_tenant,'parent_id',parent_id)
                 FROM {schema}.runs r
                 WHERE (r.tenant,r.id)=($1,$2) AND {UNREADABLE_PURGE_PENDING}
                 FOR UPDATE SKIP LOCKED"
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .fetch_optional(&mut *purge)
            .await
            .map_err(|e| storage("transcript purge", e))?;
            let Some((spec, request, row)) = row else { return Ok(false) };
            let mut spec =
                serde_json::from_value::<RunSpec>(spec).unwrap_or_else(|_| {
                    // The generated columns preserve routing identity even
                    // when the behavioral fields cannot be deserialized.
                    let mut spec = RunSpec::new(
                        &run.tenant,
                        row["request_key"].as_str().unwrap_or_default(),
                        row["account"].as_str().unwrap_or_default().into(),
                        "",
                    );
                    spec.principal = row["principal"].as_str().unwrap_or_default().into();
                    spec.session = row["session_id"].as_str().map(str::to_owned);
                    spec.parent = match (row["parent_tenant"].as_str(), row["parent_id"].as_str()) {
                        (Some(tenant), Some(id)) => Some(RunHandle {
                            tenant: tenant.into(),
                            id: id.into(),
                        }),
                        _ => None,
                    };
                    spec
                });
            spec.transcript = match spec.transcript {
                TranscriptPolicy::PurgeOnFailure => TranscriptPolicy::PurgeOnFailure,
                _ => TranscriptPolicy::PurgeOnTerminal,
            };
            let request = serde_json::from_value::<RunSpec>(request)
                .unwrap_or_else(|_| spec.clone());
            sqlx::query(&format!(
                "UPDATE {schema}.runs SET spec=$3, request_spec=$4 WHERE (tenant,id)=($1,$2)"
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .bind(json!(spec))
            .bind(json!(request))
            .execute(&mut *purge)
            .await
            .map_err(|e| storage("transcript purge", e))?;
            self.write_scoped(&mut purge, Scope::Run(run, Mode::Bare), |state| {
                // Use the usual terminal transcript purge and its readiness
                // checks. The revision change makes this Run a purge candidate.
                get_mut(state, run)?.revision += 1;
                Ok(())
            })
            .await?;
            let done = sqlx::query_scalar(&format!(
                "SELECT transcript_purge IS NOT NULL FROM {schema}.runs WHERE (tenant,id)=($1,$2)"
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .fetch_one(&mut *purge)
            .await
            .map_err(|e| storage("transcript purge", e))?;
            Ok::<bool, Error>(done)
        }
        .await;
        if matches!(result, Ok(true)) {
            purge
                .commit()
                .await
                .map_err(|e| storage("transcript purge", e))?;
        } else {
            purge
                .rollback()
                .await
                .map_err(|e| storage("transcript purge", e))?;
        }
        Ok(())
    }

    /// Stage a root Run in a trusted host transaction. The execution-service
    /// admission login uses its own durable receipt function.
    pub async fn start_service_in(
        &self,
        outer: &mut Transaction<'_, Postgres>,
        spec: RunSpec,
        source: &str,
        now: u64,
    ) -> Result<RunHandle> {
        let mut tx = outer
            .begin()
            .await
            .map_err(|e| storage("service admission", e))?;
        let mut spec = spec;
        let requested = json!(spec);
        let phase = spec.initialize_phases()?;
        let fingerprint = digest(&requested);
        let run_id = sqlx::query_scalar(&format!(
            "SELECT {}.create_service_run($1,$2,$3,$4,$5,$6::text::numeric)",
            self.schema,
        ))
        .bind(&requested)
        .bind(json!(spec))
        .bind(&fingerprint)
        .bind(phase.as_ref().map(|_| fingerprint.as_str()))
        .bind(source)
        .bind(now.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("service admission", e))?;
        tx.commit()
            .await
            .map_err(|e| storage("service admission", e))?;
        Ok(RunHandle {
            tenant: spec.tenant,
            id: run_id,
        })
    }

    pub(crate) async fn register_service_child(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        parent: &RunHandle,
        child: &RunHandle,
        now: u64,
    ) -> Result<()> {
        sqlx::query(&format!(
            "INSERT INTO {0}.service_runs (tenant,run_id,source,ready_at)
             SELECT $3,$4,source,$5::text::numeric FROM {0}.service_runs
             WHERE tenant=$1 AND run_id=$2 ON CONFLICT (tenant,run_id) DO NOTHING",
            self.schema,
        ))
        .bind(&parent.tenant)
        .bind(&parent.id)
        .bind(&child.tenant)
        .bind(&child.id)
        .bind(now.to_string())
        .execute(&mut **tx)
        .await
        .map_err(|e| storage("service child", e))?;
        self.notify_service_ready(tx).await
    }

    pub(crate) async fn notify_service_ready(&self, conn: &mut PgConnection) -> Result<()> {
        sqlx::query("SELECT pg_notify($1,$2)")
            .bind(SERVICE_READY_CHANNEL)
            .bind(&self.schema)
            .execute(conn)
            .await
            .map_err(|e| storage("service wake", e))?;
        Ok(())
    }

    /// Retain the required scopes if capacity rolled back an operation intent.
    /// The new transaction rechecks ownership before recording a wait so a
    /// stale handler cannot park a successor's claim.
    pub(crate) async fn remember_capacity_wait(
        &self,
        claim: &Claim,
        kind: OperationKind,
        provider_quota_group: Option<&str>,
        deadline: Option<u64>,
        now: u64,
    ) -> Result<()> {
        let mut tx = self.execution_write().await?;
        let scopes = self
            .slot_scopes(kind, &claim.run.tenant, &claim.run.id, provider_quota_group)
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        self.set_capacity_wait(&mut tx, claim, now, Some(json!(scopes)), deadline)
            .await?;
        self.commit(tx).await
    }

    pub(crate) async fn set_capacity_wait(
        &self,
        conn: &mut PgConnection,
        claim: &Claim,
        now: u64,
        scopes: Option<Value>,
        deadline: Option<u64>,
    ) -> Result<()> {
        sqlx::query(&format!(
            "SELECT {}.set_service_capacity_wait($1,$2,$3,$4::text::numeric,$5::text::numeric,$6,$7::text::numeric)",
            self.schema,
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .bind(&claim.worker)
        .bind(claim.generation.to_string())
        .bind(now.to_string())
        .bind(scopes)
        .bind(deadline.map(|at| at.to_string()))
        .execute(conn)
        .await
        .map_err(|e| storage("service capacity wait", e))?;
        Ok(())
    }

    /// Select, reserve shared Run capacity and lease eligible service work.
    /// The caller must already hold a local Run slot.
    pub async fn claim_next(&self, worker: &str, now: u64, lease: u64) -> Result<Option<Claim>> {
        self.claim_next_while(worker, now, lease, || true).await
    }

    pub(crate) async fn claim_next_while(
        &self,
        worker: &str,
        now: u64,
        lease: u64,
        accepting: impl Fn() -> bool + Send,
    ) -> Result<Option<Claim>> {
        if worker.is_empty() || lease == 0 {
            return Err(Error::Invalid("worker or lease".into()));
        }
        let mut tx = self.execution_write().await?;
        let dispatch: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!("{}:service-dispatch", self.schema))
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| storage("service dispatch lock", e))?;
        if !dispatch || !accepting() {
            tx.rollback()
                .await
                .map_err(|e| storage("service dispatch", e))?;
            return Ok(None);
        }
        let pending: Vec<(String, String)> = sqlx::query_as(&format!(
            "SELECT r.tenant,r.id FROM {0}.runs r JOIN {0}.service_runs s
             ON (s.tenant,s.run_id)=(r.tenant,r.id) WHERE {UNREADABLE_PURGE_PENDING}
             ORDER BY r.tenant,r.id",
            self.schema
        ))
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| storage("transcript purge candidates", e))?;
        let retried_purge = !pending.is_empty();
        for (tenant, id) in pending {
            self.purge_unreadable_service_run(&mut tx, &RunHandle { tenant, id })
                .await?;
        }
        let ready = readiness(&self.schema);
        let candidates: Vec<(String, String)> = sqlx::query_as(&format!(
            "WITH lanes AS (
                SELECT tenant, source, max(last_claim) AS last_source,
                       max(max(last_claim)) OVER (PARTITION BY tenant) AS last_tenant
                FROM {0}.service_runs GROUP BY tenant,source
             ),
             active AS (
                SELECT serving.tenant, serving.source, serving.run_id, occupied_run.principal
                FROM {0}.service_runs serving
                JOIN {0}.runs occupied_run ON (occupied_run.tenant,occupied_run.id)=(serving.tenant,serving.run_id)
                JOIN {0}.slots slot ON (slot.tenant,slot.run)=(serving.tenant,serving.run_id)
                WHERE slot.kind='\"Run\"'
             )
             SELECT r.tenant,r.id FROM {0}.service_runs s
             JOIN {0}.runs r ON (r.tenant,r.id)=(s.tenant,s.run_id)
             JOIN lanes l ON (l.tenant,l.source)=(s.tenant,s.source)
             WHERE {ready}
               AND {ELIGIBLE}
               AND ({UNFINISHED} OR EXISTS (
                    SELECT 1 FROM active WHERE tenant=s.tenant AND run_id=s.run_id
               ))
               AND (EXISTS (SELECT 1 FROM active WHERE tenant=s.tenant AND run_id=s.run_id)
                    OR (
                       (SELECT count(*) FROM active WHERE tenant=s.tenant AND source=s.source) < $3::text::numeric
                       AND (SELECT count(*) FROM active WHERE tenant=s.tenant AND principal=r.principal) < $4::text::numeric
                    ))
             ORDER BY l.last_tenant NULLS FIRST,s.tenant,l.last_source NULLS FIRST,
                      s.source, CASE WHEN pg_input_is_valid(r.spec #>> '{{scheduling,priority}}', 'integer')
                                     THEN (r.spec #>> '{{scheduling,priority}}')::int END DESC NULLS LAST,
                      s.position",
            self.schema,
        ))
        .bind(now.to_string())
        .bind(OPERATOR_ACTION_WAIT)
        .bind(self.capacity.service_source_runs.to_string())
        .bind(self.capacity.service_principal_runs.to_string())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| storage("service candidates", e))?;
        let mut closed_candidate = false;
        for (tenant, id) in candidates {
            if !accepting() {
                tx.rollback()
                    .await
                    .map_err(|e| storage("service dispatch", e))?;
                return Ok(None);
            }
            let mut pick = tx
                .begin()
                .await
                .map_err(|e| storage("service candidate", e))?;
            let run = RunHandle { tenant, id };
            let locked: Option<(bool, String, String)> = sqlx::query_as(&format!(
                "SELECT r.owner IS NOT NULL, r.spec::text, r.request_spec::text FROM {0}.runs r
                 JOIN {0}.service_runs s ON (r.tenant,r.id)=(s.tenant,s.run_id)
                 WHERE r.tenant=$3 AND r.id=$4 AND {ready} AND {ELIGIBLE}
                 AND ({UNFINISHED} OR EXISTS (
                    SELECT 1 FROM {0}.slots occupied
                    WHERE occupied.tenant=r.tenant AND occupied.run=r.id AND occupied.kind='\"Run\"'
                 ))
                 FOR UPDATE OF r,s SKIP LOCKED",
                self.schema
            ))
            .bind(now.to_string())
            .bind(OPERATOR_ACTION_WAIT)
            .bind(&run.tenant)
            .bind(&run.id)
            .fetch_optional(&mut *pick)
            .await
            .map_err(|e| storage("service candidate lock", e))?;
            let Some((takeover, spec, request_spec)) = locked else {
                pick.rollback()
                    .await
                    .map_err(|e| storage("service candidate", e))?;
                continue;
            };
            // Keep invalid stored specifications local to the candidate. SQL
            // and transaction errors still propagate to the worker.
            if let Err(error) = serde_json::from_str::<RunSpec>(&spec)
                .and_then(|_| serde_json::from_str::<RunSpec>(&request_spec))
            {
                storage("service candidate specification", error);
                let closed = self.close_unreadable_service_run(&mut pick, &run).await?;
                closed_candidate |= closed;
                if closed {
                    self.purge_unreadable_service_run(&mut pick, &run).await?;
                }
                tracing::warn!(target: "runtrell_postgres::service", run_id = %run.id, closed,
                    "invalid stored Run specification");
                pick.commit()
                    .await
                    .map_err(|e| storage("service candidate", e))?;
                continue;
            }
            let claim = match self
                .write_scoped(&mut pick, Scope::Run(&run, Mode::Claim), |s| {
                    claim_run(s, &run, worker, now, lease)
                })
                .await
            {
                Ok(claim) => claim,
                Err(Error::Backpressure) => {
                    pick.rollback()
                        .await
                        .map_err(|e| storage("service candidate", e))?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            sqlx::query(&format!(
                "UPDATE {}.service_runs SET last_claim=nextval(pg_get_serial_sequence($4,'position')), takeovers=takeovers+$3 WHERE tenant=$1 AND run_id=$2",
                self.schema
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .bind(i64::from(takeover))
            .bind(format!("{}.service_runs", self.schema))
            .execute(&mut *pick)
            .await
            .map_err(|e| storage("service dispatch", e))?;
            pick.commit()
                .await
                .map_err(|e| storage("service candidate", e))?;
            if !accepting() {
                tx.rollback()
                    .await
                    .map_err(|e| storage("service dispatch", e))?;
                return Ok(None);
            }
            self.commit(tx).await?;
            return Ok(Some(claim));
        }
        if closed_candidate || retried_purge {
            self.commit(tx).await?;
        } else {
            tx.rollback()
                .await
                .map_err(|e| storage("service dispatch", e))?;
        }
        Ok(None)
    }

    /// Release a service claim after work has reached a durable safe boundary.
    /// Preserve its checkpoint and outstanding operation receipts.
    pub async fn handoff(
        &self,
        claim: &Claim,
        reason: &str,
        ready_at: u64,
        now: u64,
    ) -> Result<()> {
        let mut tx = self.execution_write().await?;
        let transition = self.write_scoped(&mut tx, Scope::Run(&claim.run, Mode::Claim), |s| {
            fence(s, claim, now, false)?;
            let run = get_mut(s, &claim.run)?;
            run.owner = None;
            let capacity_wait = matches!(&run.state, RunState::Waiting(wait) if wait == "capacity")
                || reason == "capacity" && matches!(run.state, RunState::Running);
            if !matches!(run.state, RunState::Terminal(_))
                && !matches!(&run.state, RunState::Waiting(wait) if wait == OPERATOR_ACTION_WAIT)
            {
                let reason = if capacity_wait { "capacity" } else { reason };
                run.state = RunState::Waiting(reason.into());
            }
            run.revision += 1;
            let revision = run.revision;
            crate::engine::settle_run_before_body(s, &claim.run, now)?;
            s.slots
                .remove(&format!("active:{}:{}", claim.run.tenant, claim.run.id));
            Ok((revision, capacity_wait))
        })
        .await;
        let (revision, capacity_wait) = match transition {
            Ok(transition) => transition,
            Err(Error::OwnershipLost) => {
                tx.rollback()
                    .await
                    .map_err(|e| storage("service handoff", e))?;
                self.settle_expired(&claim.run, now).await?;
                return Err(Error::OwnershipLost);
            }
            Err(error) => return Err(error),
        };
        let updated = sqlx::query(&format!(
            "UPDATE {}.service_runs
             SET ready_at=CASE WHEN $5 AND capacity_scopes IS NOT NULL
                        THEN $6::text::numeric ELSE $3::text::numeric END,
                 yield_revision=$4::text::numeric,
                 capacity_scopes=CASE WHEN $5 THEN capacity_scopes ELSE NULL END,
                 capacity_deadline=CASE WHEN $5 THEN capacity_deadline ELSE NULL END
             WHERE tenant=$1 AND run_id=$2",
            self.schema
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .bind(ready_at.to_string())
        .bind(revision.to_string())
        .bind(capacity_wait)
        .bind(now.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("service handoff", e))?;
        if updated.rows_affected() != 1 {
            return Err(Error::NotFound);
        }
        if capacity_wait {
            // The blocking permit may have been released before handoff.
            self.notify_service_ready(&mut tx).await?;
        }
        self.commit(tx).await
    }
}

/// Service measurements with bounded dimensions. Durations use the runtime
/// Clock's Unix milliseconds. Pool fields describe this handle's own pool.
#[derive(Debug, PartialEq, Eq)]
pub struct ServiceMetrics {
    pub eligible: i64,
    pub oldest_wait_ms: Option<u64>,
    pub delayed: i64,
    pub operator_wait: i64,
    pub active: i64,
    pub run_slots: i64,
    pub run_slot_limit: usize,
    pub takeovers: i64,
    pub uncertain_operations: i64,
    pub pending_cleanup: i64,
    pub pending_settlement: i64,
    pub pool_connections: u32,
    pub pool_idle: usize,
    pub pool_max_connections: u32,
}

impl PgStore {
    pub async fn service_metrics(&self, now: u64) -> Result<ServiceMetrics> {
        let ready = readiness(&self.schema);
        let row = sqlx::query(&format!(
            "WITH work AS (
               SELECT r.stop,r.cleanup,r.settlement,
                      GREATEST(s.ready_at,(r.settlement_retry->>'next_at')::numeric) AS ready_at,
                      COALESCE(r.lease_until > $1::text::numeric, false) AS active,
                      r.cancel IS NULL AND COALESCE(r.state->>'Waiting' = $2,false) AS operator,
                      {ready} AS ready
                 FROM {0}.service_runs s JOIN {0}.runs r ON (r.tenant,r.id)=(s.tenant,s.run_id)
                WHERE {UNFINISHED}
             )
             SELECT count(*) FILTER (WHERE ready AND NOT active AND NOT operator) AS eligible,
                    min(ready_at) FILTER (WHERE ready AND NOT active AND NOT operator)::text AS oldest,
                    count(*) FILTER (WHERE NOT ready AND NOT active AND NOT operator) AS delayed,
                    count(*) FILTER (WHERE operator AND NOT active) AS operator_wait,
                    count(*) FILTER (WHERE active) AS active,
                    count(*) FILTER (WHERE stop IN ('\"Pending\"','\"Unknown\"')
                        OR cleanup IN ('\"Pending\"','\"Unknown\"')) AS pending_cleanup,
                    count(*) FILTER (WHERE settlement IN ('\"Pending\"','\"Unknown\"')) AS pending_settlement,
                    (SELECT count(*) FROM {0}.slots WHERE kind='\"Run\"') AS run_slots,
                    (SELECT COALESCE(sum(takeovers),0)::bigint FROM {0}.service_runs) AS takeovers,
                    (SELECT count(*) FROM {0}.attempts a
                      JOIN {0}.service_runs s ON (a.tenant,a.run_id)=(s.tenant,s.run_id)
                      WHERE NOT a.settled AND a.state IN ('\"Sent\"','\"Unknown\"')) AS uncertain
             FROM work",
            self.schema
        ))
        .bind(now.to_string())
        .bind(OPERATOR_ACTION_WAIT)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| storage("service metrics", e))?;
        let oldest: Option<String> = row.get("oldest");
        let oldest = oldest
            .map(|value| value.parse::<u64>())
            .transpose()
            .map_err(|e| storage("service metrics age", e))?;
        Ok(ServiceMetrics {
            eligible: row.get("eligible"),
            oldest_wait_ms: oldest.map(|ready| now.saturating_sub(ready)),
            delayed: row.get("delayed"),
            operator_wait: row.get("operator_wait"),
            active: row.get("active"),
            run_slots: row.get("run_slots"),
            run_slot_limit: self
                .capacity
                .global
                .get(&OperationKind::Run)
                .copied()
                .unwrap_or(0),
            takeovers: row.get("takeovers"),
            uncertain_operations: row.get("uncertain"),
            pending_cleanup: row.get("pending_cleanup"),
            pending_settlement: row.get("pending_settlement"),
            pool_connections: self.pool.size(),
            pool_idle: self.pool.num_idle(),
            pool_max_connections: self.pool.options().get_max_connections(),
        })
    }
}
