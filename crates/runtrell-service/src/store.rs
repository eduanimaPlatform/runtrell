// SPDX-License-Identifier: Apache-2.0
use crate::{Caller, Failure, Kind, Resolved, Snapshot, wire::*};
use runtrell::{Capacity, RunHandle, RunRecord, RunStore};
use runtrell_postgres::PgStore;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) struct Admission {
    pub specification_digest: String,
    pub input_revision: String,
}

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
    runtime: PgStore,
    schema: String,
}

impl Store {
    /// Install the admission schema alongside the runtime schema before serving traffic.
    pub async fn initialize(
        pool: PgPool,
        schema: &str,
        capacity: Capacity,
    ) -> Result<Self, Failure> {
        let runtime = PgStore::initialize(pool.clone(), schema, capacity).await?;
        // PgStore has already validated the identifier.
        let schema = format!("\"{schema}\"");
        let mut transaction = pool.begin().await?;
        sqlx::raw_sql(&include_str!("storage.sql").replace("{{schema}}", &schema))
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(Self {
            pool,
            runtime,
            schema,
        })
    }

    /// Open an already initialized admission and runtime schema.
    pub async fn connect(pool: PgPool, schema: &str, capacity: Capacity) -> Result<Self, Failure> {
        let runtime = PgStore::connect(pool.clone(), schema, capacity).await?;
        let schema = format!("\"{schema}\"");
        sqlx::query(&format!(
            "SELECT 1 FROM {schema}.service_admissions LIMIT 0"
        ))
        .execute(&pool)
        .await?;
        sqlx::query(&format!("SELECT 1 FROM {schema}.service_events LIMIT 0"))
            .execute(&pool)
            .await?;
        Ok(Self {
            pool,
            runtime,
            schema,
        })
    }

    pub(crate) async fn submit(
        &self,
        caller: &Caller,
        request: &SubmitRequest,
        resolved: Resolved,
    ) -> Result<RunRef, Failure> {
        let schema = &self.schema;
        let mut transaction = self.pool.begin().await?;
        let scope = serde_json::to_string(&(
            &caller.tenant,
            &caller.principal,
            &caller.request_source,
            &request.idempotency_key,
        ))
        .map_err(|_| Kind::Unavailable)?;
        // Serialize this key before testing capacity. Hash collisions merely
        // serialize otherwise independent submissions.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&scope)
            .execute(&mut *transaction)
            .await?;
        let existing = sqlx::query(&format!(
            "SELECT run_id, specification_digest FROM {schema}.service_admissions
             WHERE tenant=$1 AND principal=$2 AND request_source=$3 AND idempotency_key=$4"
        ))
        .bind(&caller.tenant)
        .bind(&caller.principal)
        .bind(&caller.request_source)
        .bind(&request.idempotency_key)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(row) = existing {
            if row.try_get::<String, _>("specification_digest")? != resolved.digest {
                return Err(Kind::Conflict.into());
            }
            let run_id = row.try_get("run_id")?;
            transaction.commit().await?;
            return Ok(RunRef { run_id });
        }
        let mut spec = resolved.spec;
        spec.tenant.clone_from(&caller.tenant);
        spec.principal.clone_from(&caller.principal);
        // The underlying embedded store scopes its own key without request source.
        spec.request_key = format!("execution-service:{:x}", Sha256::digest(scope.as_bytes()));
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Kind::Unavailable)?;
        let now_ms = u64::try_from(elapsed.as_millis()).map_err(|_| Kind::Unavailable)?;
        let handle = self
            .runtime
            .start_service_in(&mut transaction, spec, &caller.request_source, now_ms)
            .await?;
        sqlx::query(&format!(
            "INSERT INTO {schema}.service_admissions
             (tenant, principal, request_source, idempotency_key, specification_digest, input_revision, run_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7)"
        ))
        .bind(&caller.tenant)
        .bind(&caller.principal)
        .bind(&caller.request_source)
        .bind(&request.idempotency_key)
        .bind(&resolved.digest)
        .bind(&resolved.input_revision)
        .bind(&handle.id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(&format!(
            "INSERT INTO {schema}.service_events
             SELECT tenant, id, 1, {schema}.service_snapshot(state, cancel, stop, cleanup, settlement)
             FROM {schema}.runs WHERE tenant=$1 AND id=$2"
        ))
        .bind(&handle.tenant)
        .bind(&handle.id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(RunRef { run_id: handle.id })
    }

    pub(crate) async fn owned(&self, caller: &Caller, id: &str) -> Result<Admission, Failure> {
        let row = sqlx::query(&format!(
            "SELECT specification_digest, input_revision FROM {}.service_admissions
             WHERE tenant=$1 AND principal=$2 AND request_source=$3 AND run_id=$4",
            self.schema
        ))
        .bind(&caller.tenant)
        .bind(&caller.principal)
        .bind(&caller.request_source)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Kind::NotFound)?;
        Ok(Admission {
            specification_digest: row.try_get("specification_digest")?,
            input_revision: row.try_get("input_revision")?,
        })
    }

    pub(crate) async fn get(&self, handle: &RunHandle) -> Result<RunRecord, Failure> {
        Ok(self.runtime.get(handle).await?)
    }

    pub(crate) async fn cancel(&self, handle: &RunHandle) -> Result<(), Failure> {
        match self.runtime.cancel(handle, "client_canceled").await {
            Ok(()) | Err(runtrell::Error::Closed) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn status(&self, handle: &RunHandle) -> Result<RunStatus, Failure> {
        let row = sqlx::query(&format!(
            "SELECT run_id, sequence, snapshot FROM {}.service_events
             WHERE tenant=$1 AND run_id=$2 ORDER BY sequence DESC LIMIT 1",
            self.schema
        ))
        .bind(&handle.tenant)
        .bind(&handle.id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Kind::NotFound)?;
        status_from_row(&row)
    }

    pub(crate) async fn events(
        &self,
        handle: &RunHandle,
        after: u64,
    ) -> Result<Vec<RunEvent>, Failure> {
        let after = i64::try_from(after).map_err(|_| Kind::Cursor)?;
        let rows = sqlx::query(&format!(
            "WITH retained AS (
                SELECT run_id, sequence, snapshot FROM {}.service_events WHERE tenant=$1 AND run_id=$2
             ), bounds AS (
                SELECT min(sequence) AS first, max(sequence) AS last FROM retained
             )
             SELECT first, last, event.run_id, event.sequence, event.snapshot FROM bounds
             LEFT JOIN LATERAL (
                SELECT run_id, sequence, snapshot FROM retained WHERE sequence > $3 ORDER BY sequence LIMIT 64
             ) event ON true ORDER BY event.sequence",
            self.schema
        ))
        .bind(&handle.tenant)
        .bind(&handle.id)
        .bind(after)
        .fetch_all(&self.pool)
        .await?;
        let first: i64 = rows[0]
            .try_get::<Option<_>, _>("first")?
            .ok_or(Kind::NotFound)?;
        let last: i64 = rows[0].try_get("last")?;
        if after < first - 1 || after > last {
            return Err(Kind::Cursor.into());
        }
        let mut events = Vec::new();
        for row in rows {
            if let Some(sequence) = row.try_get::<Option<i64>, _>("sequence")? {
                events.push(RunEvent {
                    sequence: sequence as u64,
                    status: Some(status_from_row(&row)?),
                });
            }
        }
        Ok(events)
    }
}

fn status_from_row(row: &sqlx::postgres::PgRow) -> Result<RunStatus, Failure> {
    let value: Value = row.try_get("snapshot")?;
    let snapshot: Snapshot = serde_json::from_value(value).map_err(|_| Kind::Unavailable)?;
    let mut status = snapshot.status(row.try_get("run_id")?);
    status.latest_sequence = row.try_get::<i64, _>("sequence")? as u64;
    Ok(status)
}
