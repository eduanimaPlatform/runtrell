// SPDX-License-Identifier: Apache-2.0
//! Durable dispatch for Runs registered by execution-service admission.
use crate::{
    engine::{claim_run, fence, get_mut},
    persistence::{Mode, SETTLEMENT_DUE, Scope},
    *,
};
use sqlx::{Acquire, Postgres, Transaction};

const UNFINISHED: &str = "(NOT (r.state ? 'Terminal') OR r.stop IN ('\"Pending\"','\"Unknown\"')
    OR r.cleanup IN ('\"Pending\"','\"Unknown\"')
    OR r.settlement IN ('\"Pending\"','\"Unknown\"'))";

const ELIGIBLE: &str = "(r.lease_until IS NULL OR r.lease_until <= $1::text::numeric)
    AND (r.cancel IS NOT NULL OR r.state->>'Waiting' IS DISTINCT FROM $2)";
pub(crate) const SERVICE_READY_CHANNEL: &str = "runtrell_service_ready";

// Count both physical holders and leased retries that have not yet attempted
// acquisition. The latter prevent one release from re-driving an entire lane.
// Configured limits also account for scopes whose slot rows are seeded lazily.
fn readiness(schema: &str) -> String {
    format!(
        "({SETTLEMENT_DUE} AND (CASE WHEN s.capacity_scopes IS NULL THEN s.ready_at <= $1::text::numeric
         ELSE (COALESCE(LEAST((r.spec->>'deadline')::numeric, s.capacity_deadline) <= $1::text::numeric, false) OR NOT EXISTS (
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
    /// Register a service Run in the host admission transaction, alongside its
    /// immutable specification and scoped idempotency receipt. Each call stages
    /// a new root Run; the host must resolve receipt replays before calling this.
    /// The runtime request key remains part of the immutable specification.
    pub async fn start_service_in(
        &self,
        outer: &mut Transaction<'_, Postgres>,
        spec: RunSpec,
        source: &str,
        now: u64,
    ) -> Result<RunHandle> {
        if source.is_empty() {
            return Err(Error::Invalid("empty request source".into()));
        }
        let mut tx = outer
            .begin()
            .await
            .map_err(|e| storage("service admission", e))?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("{}:service-admission", self.schema))
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("service admission lock", e))?;
        let principal = spec.principal.clone();
        let run = self.start_service_root_in(&mut tx, spec).await?;
        let (total, tenant, principal_occupancy): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT count(*), count(*) FILTER (WHERE s.tenant=$1),
                    count(*) FILTER (WHERE s.tenant=$1 AND r.principal=$2)
             FROM {0}.service_runs s JOIN {0}.runs r ON (r.tenant,r.id)=(s.tenant,s.run_id)
             WHERE {UNFINISHED}",
            self.schema,
        ))
        .bind(&run.tenant)
        .bind(principal)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("service occupancy", e))?;
        if total as usize >= self.capacity.queue
            || tenant as usize >= self.capacity.tenant_queue
            || principal_occupancy as usize >= self.capacity.service_principal_queue
        {
            return Err(Error::Backpressure);
        }
        sqlx::query(&format!(
            "INSERT INTO {}.service_runs (tenant,run_id,source,ready_at)
             VALUES ($1,$2,$3,$4::text::numeric)",
            self.schema,
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .bind(source)
        .bind(now.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("service admission", e))?;
        self.notify_service_ready(&mut tx).await?;
        tx.commit()
            .await
            .map_err(|e| storage("service admission", e))?;
        Ok(run)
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
        let current: Option<bool> = sqlx::query_scalar(&format!(
            "SELECT true FROM {0}.runs r JOIN {0}.service_runs s
             ON (r.tenant,r.id)=(s.tenant,s.run_id)
             WHERE r.tenant=$1 AND r.id=$2 AND r.owner_worker=$3
               AND r.owner_generation=$4::text::numeric AND r.lease_until>$5::text::numeric
             FOR UPDATE OF r",
            self.schema,
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .bind(&claim.worker)
        .bind(claim.generation.to_string())
        .bind(now.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| storage("service capacity fence", e))?;
        if current.is_some() {
            let scopes = self
                .slot_scopes(kind, &claim.run.tenant, &claim.run.id, provider_quota_group)
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>();
            sqlx::query(&format!(
                "UPDATE {}.service_runs SET capacity_scopes=$3, capacity_deadline=$4::text::numeric WHERE tenant=$1 AND run_id=$2",
                self.schema,
            ))
            .bind(&claim.run.tenant)
            .bind(&claim.run.id)
            .bind(json!(scopes))
            .bind(deadline.map(|at| at.to_string()))
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("service capacity wait", e))?;
        }
        self.commit(tx).await
    }

    pub(crate) async fn clear_capacity_wait(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
    ) -> Result<()> {
        sqlx::query(&format!(
            "UPDATE {}.service_runs SET capacity_scopes=NULL, capacity_deadline=NULL
             WHERE tenant=$1 AND run_id=$2 AND capacity_scopes IS NOT NULL",
            self.schema,
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .execute(conn)
        .await
        .map_err(|e| storage("service capacity acquired", e))?;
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
                      s.source,(r.spec->'scheduling'->>'priority')::int DESC,s.position",
            self.schema,
        ))
        .bind(now.to_string())
        .bind(OPERATOR_ACTION_WAIT)
        .bind(self.capacity.service_source_runs.to_string())
        .bind(self.capacity.service_principal_runs.to_string())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| storage("service candidates", e))?;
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
            let locked: Option<bool> = sqlx::query_scalar(&format!(
                "SELECT r.owner IS NOT NULL FROM {0}.runs r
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
            let Some(takeover) = locked else {
                pick.rollback()
                    .await
                    .map_err(|e| storage("service candidate", e))?;
                continue;
            };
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
        tx.rollback()
            .await
            .map_err(|e| storage("service dispatch", e))?;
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
