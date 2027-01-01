// SPDX-License-Identifier: Apache-2.0
use crate::{Caller, Failure, Kind, Resolved, Snapshot, wire::*};
use runtrell::{Capacity, RunHandle};
use runtrell_postgres::PgStore;
use serde_json::Value;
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

const SCHEMA: &str = include_str!("schema.sql");

impl Store {
    /// Install the admission schema alongside the runtime schema as its owner.
    pub async fn initialize(pool: PgPool, schema: &str, capacity: Capacity) -> Result<(), Failure> {
        Self::initialize_with_schema(pool, schema, capacity, "").await
    }

    /// [`Self::initialize`] with trusted host DDL in the same definition and
    /// transaction. `{{schema}}` in `host_sql` is replaced with the quoted
    /// schema name. The host DDL is part of the recorded definition, and every
    /// later start must supply the same text.
    pub async fn initialize_with_schema(
        pool: PgPool,
        schema: &str,
        capacity: Capacity,
        host_sql: &str,
    ) -> Result<(), Failure> {
        PgStore::initialize_with_schema(pool, schema, capacity, SCHEMA, host_sql).await?;
        Ok(())
    }

    /// Open an already initialized schema with a restricted admission login.
    pub async fn connect(pool: PgPool, schema: &str, capacity: Capacity) -> Result<Self, Failure> {
        Self::connect_with_schema(pool, schema, capacity, "").await
    }

    /// [`Self::connect`] for a schema installed with `host_sql`.
    pub async fn connect_with_schema(
        pool: PgPool,
        schema: &str,
        capacity: Capacity,
        host_sql: &str,
    ) -> Result<Self, Failure> {
        let store = Self::connect_trusted_with_schema(pool, schema, capacity, host_sql).await?;
        store.runtime.verify_admission_privileges().await?;
        Ok(store)
    }

    /// Open for an admission process that the host itself trusts to write
    /// runtime state. The definition and capacity are checked, the privileges of
    /// the login are not: confining them is the host's responsibility. Use
    /// [`Self::connect_with_schema`] for a restricted admission login.
    pub async fn connect_trusted_with_schema(
        pool: PgPool,
        schema: &str,
        capacity: Capacity,
        host_sql: &str,
    ) -> Result<Self, Failure> {
        let runtime =
            PgStore::connect_with_schema(pool.clone(), schema, capacity, SCHEMA, host_sql).await?;
        let schema = format!("\"{schema}\"");
        sqlx::query(&format!(
            "SELECT * FROM {schema}.owned_service_admission('', '', '', '') LIMIT 0"
        ))
        .execute(&pool)
        .await?;
        sqlx::query(&format!(
            "SELECT * FROM {schema}.owned_service_events('', '', '', '', NULL) LIMIT 0"
        ))
        .execute(&pool)
        .await?;
        Ok(Self {
            pool,
            runtime,
            schema,
        })
    }

    /// Check that the schema is the installation of this service with
    /// `host_sql`, for a host process that does not serve admissions.
    pub async fn verify_schema(
        pool: PgPool,
        schema: &str,
        host_sql: &str,
    ) -> Result<(), runtrell::Error> {
        PgStore::verify_schema(pool, schema, SCHEMA, host_sql).await
    }

    pub(crate) async fn submit(
        &self,
        caller: &Caller,
        idempotency_key: &str,
        digest: &str,
        mut resolved: Resolved,
    ) -> Result<RunRef, Failure> {
        let requested = serde_json::json!(resolved.spec);
        let phase = resolved.spec.initialize_phases()?;
        let fingerprint = runtrell::digest(&requested);
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Kind::StorageFailure)?;
        let now_ms = u64::try_from(elapsed.as_millis()).map_err(|_| Kind::StorageFailure)?;
        let run_id = sqlx::query_scalar(&format!(
            "SELECT {}.admit_run($1,$2,$3,$4,$5,$6,$7,$8,$9::text::numeric)",
            self.schema
        ))
        .bind(&requested)
        .bind(serde_json::json!(resolved.spec))
        .bind(&fingerprint)
        .bind(phase.as_ref().map(|_| fingerprint.as_str()))
        .bind(&caller.request_source)
        .bind(idempotency_key)
        .bind(digest)
        .bind(&resolved.input_revision)
        .bind(now_ms.to_string())
        .fetch_one(&self.pool)
        .await?;
        Ok(RunRef { run_id })
    }

    pub(crate) async fn owned(&self, caller: &Caller, id: &str) -> Result<Admission, Failure> {
        let row = sqlx::query(&format!(
            "SELECT specification_digest, input_revision FROM {}.owned_service_admission($1,$2,$3,$4)",
            self.schema
        ))
        .bind(&caller.tenant)
        .bind(id)
        .bind(&caller.principal)
        .bind(&caller.request_source)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Kind::NotFound)?;
        Ok(Admission {
            specification_digest: row.try_get("specification_digest")?,
            input_revision: row.try_get("input_revision")?,
        })
    }

    pub(crate) async fn result_run(
        &self,
        caller: &Caller,
        handle: &RunHandle,
    ) -> Result<(RunStatus, Option<String>, String), Failure> {
        let row = sqlx::query(&format!(
            "SELECT run_id, sequence, snapshot, completion, configuration_revision
             FROM {}.owned_service_result_run($1,$2,$3,$4)",
            self.schema
        ))
        .bind(&handle.tenant)
        .bind(&handle.id)
        .bind(&caller.principal)
        .bind(&caller.request_source)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| runtrell_postgres::storage_error("service result", error))?
        .ok_or(Kind::NotFound)?;
        if row.try_get::<Option<String>, _>("run_id")?.is_none() {
            return Err(Kind::Pending.into());
        }
        Ok((
            status_from_row(&row)?,
            row.try_get("completion")?,
            row.try_get("configuration_revision")?,
        ))
    }

    pub(crate) async fn cancel(&self, caller: &Caller, handle: &RunHandle) -> Result<(), Failure> {
        sqlx::query(&format!("SELECT {}.cancel_run($1,$2,$3,$4)", self.schema))
            .bind(&handle.tenant)
            .bind(&handle.id)
            .bind(&caller.principal)
            .bind(&caller.request_source)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn status(
        &self,
        caller: &Caller,
        handle: &RunHandle,
    ) -> Result<RunStatus, Failure> {
        let row = sqlx::query(&self.event_query())
            .bind(&handle.tenant)
            .bind(&handle.id)
            .bind(&caller.principal)
            .bind(&caller.request_source)
            .bind(None::<i64>)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Kind::NotFound)?;
        status_from_row(&row)
    }

    fn event_query(&self) -> String {
        format!(
            "SELECT * FROM {}.owned_service_events($1,$2,$3,$4,$5)",
            self.schema
        )
    }

    pub(crate) async fn events(
        &self,
        caller: &Caller,
        handle: &RunHandle,
        after: u64,
    ) -> Result<Vec<RunEvent>, Failure> {
        let after = i64::try_from(after).map_err(|_| Kind::Cursor)?;
        let rows = sqlx::query(&self.event_query())
            .bind(&handle.tenant)
            .bind(&handle.id)
            .bind(&caller.principal)
            .bind(&caller.request_source)
            .bind(after)
            .fetch_all(&self.pool)
            .await?;
        let bounds = rows.first().ok_or(Kind::NotFound)?;
        let first: i64 = bounds.try_get("first")?;
        let last: i64 = bounds.try_get("last")?;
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
    let snapshot: Snapshot = serde_json::from_value(value).map_err(|_| Kind::StorageFailure)?;
    let mut status = snapshot.status(row.try_get("run_id")?, row.try_get("completion")?);
    status.latest_sequence = row.try_get::<i64, _>("sequence")? as u64;
    Ok(status)
}
