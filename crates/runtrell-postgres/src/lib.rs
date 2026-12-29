// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]
//! Shared durable control store. See `docs/design/postgres.md` for transaction scope.
use runtrell::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row, postgres::PgPoolOptions};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
mod allowance;
mod engine;
mod erasure;
mod execution;
mod observation;
mod owner;
mod service;
pub use service::ServiceMetrics;
mod worker;
pub use worker::{
    MemoryRequestTooLarge, MemoryReservation, RunHandler, WorkerLimits, WorkerResources,
    WorkerYield, run_worker,
};
mod persistence;
pub use erasure::RunErasureState;
pub use observation::storage_error;
use observation::storage_error as storage;
pub use runtrell::LateResult;

/// Creates pool options that discard connections with abandoned transactions.
///
/// Use these options for pools passed to [`PgStore::initialize`] or
/// [`PgStore::connect`]. Keep the release hook and the default `USAGE`
/// privilege on PL/pgSQL. Connection setup hooks must leave new connections
/// idle.
pub fn pool_options() -> PgPoolOptions {
    PgPoolOptions::new().after_release(|conn, _| Box::pin(connection_is_idle(conn)))
}

async fn connection_is_idle(conn: &mut PgConnection) -> std::result::Result<bool, sqlx::Error> {
    // SQLx drains pending replies and queued rollbacks before sending this
    // standalone command. PostgreSQL only permits transaction control inside
    // DO when the command starts outside an explicit transaction.
    let probe =
        sqlx::Executor::execute(conn, "DO LANGUAGE plpgsql $$ BEGIN ROLLBACK; END $$").await;
    match probe {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error
                    .as_database_error()
                    .and_then(|db| db.code())
                    .as_deref(),
                Some("2D000" | "25P02")
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone)]
pub struct PgStore {
    pool: PgPool,
    schema: String,
    capacity: Capacity,
    fail_next: Arc<AtomicBool>,
}
#[derive(Clone, Default)]
struct Ledger {
    runs: BTreeMap<String, RunRecord>,
    requests: BTreeMap<String, RunSpec>,
    service_roots: BTreeSet<String>,
    accounts: BTreeMap<String, Account>,
    operations: BTreeMap<String, Operation>,
    owner_receipts: BTreeMap<String, OwnerReceipt>,
    sessions: BTreeMap<String, (u64, u64)>,
    slots: BTreeMap<String, SlotRequest>,
    queue: VecDeque<QueueEntry>,
    phase_children_pending: bool,
    ready_settlement_children: BTreeSet<RunHandle>,
    unreviewed_late_attempts: BTreeSet<String>,
}
#[derive(Serialize, Deserialize)]
struct SlotWire {
    key: String,
    tenant: String,
    run: String,
    kind: OperationKind,
    provider_quota_group: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct QueueWire {
    key: String,
    tenant: String,
    scheduling: SchedulingPolicy,
    deadline: u64,
}
/// Tables the schema creates; `connect` requires every one.
const SCHEMA_TABLES: [&str; 17] = [
    "owner_receipts",
    "schema_config",
    "runs",
    "sessions",
    "budget_accounts",
    "allowance_periods",
    "allowance_receipts",
    "attempts",
    "attempt_accounts",
    "slots",
    "queue_tenants",
    "queue_entries",
    "capacity_slots",
    "late_results",
    "queue_policy",
    "executions",
    "service_runs",
];
const SCHEMA_VERSION: i32 = 13;

impl PgStore {
    fn new(pool: PgPool, schema: &str, capacity: Capacity) -> Result<Self> {
        if schema.is_empty()
            || schema.len() > 63
            || schema.to_ascii_lowercase().starts_with("pg_")
            || !schema
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !schema.as_bytes()[0].is_ascii_alphabetic() && schema.as_bytes()[0] != b'_'
        {
            return Err(Error::Invalid("schema identifier".into()));
        }
        let mut permit_limits = capacity
            .global
            .values()
            .chain(capacity.tenant.values())
            .chain(capacity.run.values())
            .chain(capacity.provider_quota.values())
            .copied()
            .chain([
                capacity.queue,
                capacity.tenant_queue,
                capacity.service_principal_queue,
            ]);
        if permit_limits.any(|limit| i64::try_from(limit).is_err()) {
            return Err(Error::Invalid(
                "PostgreSQL capacity permit count exceeds bigint".into(),
            ));
        }
        Ok(Self {
            pool,
            schema: format!("\"{schema}\""),
            capacity,
            fail_next: Arc::default(),
        })
    }

    /// Explicitly creates or completes the host-owned schema: runs the migration
    /// DDL, writes `schema_config` and seeds shared capacity permits. Use a role
    /// that may create and alter the schema. To change capacity, stop processes
    /// using the old configuration, call this method, then attach with the new
    /// settings. Existing holders count toward the new limits until released.
    /// Processes that only attach use [`PgStore::connect`].
    /// Permit-backed limits must fit a PostgreSQL `bigint`.
    pub async fn initialize(pool: PgPool, schema: &str, capacity: Capacity) -> Result<Self> {
        let store = Self::new(pool, schema, capacity)?;
        let mut tx = store
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::Executor::execute(&mut *tx, "SET LOCAL synchronous_commit = on; SET LOCAL lock_timeout = '5s'; SET LOCAL statement_timeout = '30s'").await.map_err(|e| storage("PgStore::initialize", e))?;
        // Serialize concurrent initializers, including CREATE SCHEMA/INDEX catalog writes.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("runtrell-schema:{}", store.schema))
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        let has_config: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(format!("{}.schema_config", store.schema))
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        let version: Option<i32> = if has_config {
            sqlx::query_scalar(&format!(
                "SELECT version FROM {}.schema_config WHERE singleton",
                store.schema,
            ))
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?
        } else {
            None
        };
        if version.is_some_and(|version| version != SCHEMA_VERSION) {
            return Err(Error::Unsupported("postgres schema".into()));
        }
        sqlx::Executor::execute(
            &mut *tx,
            format!("CREATE SCHEMA IF NOT EXISTS {}", store.schema).as_str(),
        )
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::Executor::execute(
            &mut *tx,
            include_str!("../migrations/0001.sql")
                .replace("{{schema}}", &store.schema)
                .as_str(),
        )
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::Executor::execute(
            &mut *tx,
            include_str!("../migrations/0002_owner_receipts.sql")
                .replace("{{schema}}", &store.schema)
                .as_str(),
        )
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::Executor::execute(
            &mut *tx,
            include_str!("../migrations/0003_erasure.sql")
                .replace("{{schema}}", &store.schema)
                .as_str(),
        )
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::Executor::execute(
            &mut *tx,
            include_str!("../migrations/0004_allowances.sql")
                .replace("{{schema}}", &store.schema)
                .as_str(),
        )
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0005_service_runs.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0006_outcome_retry.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0007_capacity_wait.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        // Reopening an initialized schema can overlap with reservation writes.
        if version.is_none() {
            sqlx::raw_sql(
                &include_str!("../migrations/0008_accepted_external_id.sql")
                    .replace("{{schema}}", &store.schema),
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        }
        sqlx::raw_sql(
            &include_str!("../migrations/0009_storage_control.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0010_capacity_deadline.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0011_late_result_rejection.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0012_service_capacity_wait.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        sqlx::raw_sql(
            &include_str!("../migrations/0013_send_worker.sql")
                .replace("{{schema}}", &store.schema),
        )
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        let config = capacity_value(&store.capacity);
        sqlx::query(&format!("INSERT INTO {}.schema_config(singleton,version,capacity) VALUES(true,{SCHEMA_VERSION},$1) ON CONFLICT DO NOTHING", store.schema))
            .bind(&config).execute(&mut *tx).await.map_err(|e| storage("PgStore::initialize", e))?;
        let (version, saved): (i32, Value) = sqlx::query_as(&format!(
            "SELECT version,capacity FROM {}.schema_config WHERE singleton",
            store.schema
        ))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::initialize", e))?;
        if version != SCHEMA_VERSION {
            return Err(Error::Unsupported("postgres schema".into()));
        }
        if saved != config {
            sqlx::query(&format!(
                "UPDATE {}.schema_config SET capacity=$1 WHERE singleton",
                store.schema
            ))
            .bind(&config)
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
            // Parked waits recorded the previous limits. Let them retry once
            // and record the new limits if they still encounter backpressure.
            sqlx::query(&format!(
                "UPDATE {}.service_runs SET capacity_scopes=NULL, capacity_deadline=NULL, ready_at=0
                 WHERE capacity_scopes IS NOT NULL",
                store.schema
            ))
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        }
        store.initialize_capacity(&mut tx).await?;
        tx.commit()
            .await
            .map_err(|e| storage("PgStore::initialize", e))?;
        #[cfg(feature = "test-support")]
        store.track_test_outcomes();
        Ok(store)
    }

    /// Attaches to a runtime that [`PgStore::initialize`] already created, without
    /// changing it: one `READ ONLY` transaction, no DDL, and no write to
    /// `schema_config` or the capacity permits. Intended for least-privilege roles.
    ///
    /// Required privileges for this call: `USAGE` on the schema and `SELECT` on
    /// `schema_config` (existence of the other tables is checked through the
    /// catalog and needs nothing more). Operations performed on the returned store
    /// need the DML privileges of the tables they touch; see `docs/design/postgres.md`.
    ///
    /// Errors: `NotFound` when the schema, a table or the config row is missing;
    /// `PermissionDenied` when the role lacks the privileges above;
    /// `Unsupported("postgres schema")` for another schema version; `Conflict`
    /// when `capacity` differs from the stored configuration; `Invalid` for an
    /// invalid schema name or a permit-backed limit that exceeds `bigint`.
    pub async fn connect(pool: PgPool, schema: &str, capacity: Capacity) -> Result<Self> {
        let store = Self::new(pool, schema, capacity)?;
        let mut tx = store
            .pool
            .begin_with("BEGIN READ ONLY")
            .await
            .map_err(|e| storage("PgStore::connect", e))?;
        sqlx::Executor::execute(
            &mut *tx,
            "SET LOCAL lock_timeout = '5s'; SET LOCAL statement_timeout = '30s'",
        )
        .await
        .map_err(|e| storage("PgStore::connect", e))?;
        let row: Option<(i32, Value)> = sqlx::query_as(&format!(
            "SELECT version,capacity FROM {}.schema_config WHERE singleton",
            store.schema
        ))
        .fetch_optional(&mut *tx)
        .await
        .map_err(connect_error)?;
        let (version, saved) = row.ok_or(Error::NotFound)?;
        if version != SCHEMA_VERSION {
            return Err(Error::Unsupported("postgres schema".into()));
        }
        for table in SCHEMA_TABLES {
            let present: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
                .bind(format!("{}.{table}", store.schema))
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| storage("PgStore::connect", e))?;
            if !present {
                return Err(Error::NotFound);
            }
        }
        let has_attempt_columns: bool = sqlx::query_scalar(
            "SELECT count(*) = 9 FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attname IN ('recovery', 'approvals', 'superseded_by_outcome_retry', 'body_admission', 'releases', 'accepted_external_id', 'control_result', 'usage_receipt', 'send_worker') AND NOT attisdropped",
        )
        .bind(format!("{}.attempts", store.schema))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::connect", e))?;
        if !has_attempt_columns {
            return Err(Error::NotFound);
        }
        let has_run_columns: bool = sqlx::query_scalar(
            "SELECT count(*) = 3 FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attname IN ('erasure', 'settlement_retry', 'transcript_purge') AND NOT attisdropped",
        )
        .bind(format!("{}.runs", store.schema))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::connect", e))?;
        if !has_run_columns {
            return Err(Error::NotFound);
        }
        let has_capacity_scopes: bool = sqlx::query_scalar(
            "SELECT count(*) = 2 FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attname IN ('capacity_scopes', 'capacity_deadline') AND NOT attisdropped",
        )
        .bind(format!("{}.service_runs", store.schema))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::connect", e))?;
        if !has_capacity_scopes {
            return Err(Error::NotFound);
        }
        let has_late_result_rejection: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_attribute WHERE attrelid = to_regclass($1) \
             AND attname = 'rejected' AND NOT attisdropped)",
        )
        .bind(format!("{}.late_results", store.schema))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::connect", e))?;
        if !has_late_result_rejection {
            return Err(Error::NotFound);
        }
        let has_service_wait_guards: bool = sqlx::query_scalar(
            "SELECT to_regprocedure($1) IS NOT NULL AND EXISTS (
                SELECT FROM pg_trigger WHERE tgrelid = to_regclass($2)
                AND tgname = 'clear_terminal_service_wait' AND tgenabled IN ('O','A')
            )",
        )
        .bind(format!(
            "{}.set_service_capacity_wait(text,text,text,numeric,numeric,jsonb,numeric)",
            store.schema
        ))
        .bind(format!("{}.runs", store.schema))
        .fetch_one(&mut *tx)
        .await
        .map_err(connect_error)?;
        if !has_service_wait_guards {
            return Err(Error::NotFound);
        }
        if saved != capacity_value(&store.capacity) {
            return Err(Error::Conflict);
        }
        // Nothing was written; the read-only transaction ends by rollback.
        tx.rollback()
            .await
            .map_err(|e| storage("PgStore::connect", e))?;
        #[cfg(feature = "test-support")]
        store.track_test_outcomes();
        Ok(store)
    }

    /// Inject an actual SQL failure after all staged writes, before COMMIT.
    /// Reads do not consume this process-local test fault.
    pub fn fail_next_write(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    async fn retain_late_result(
        &self,
        c: &Claim,
        id: &str,
        result: &ExternalResult,
        now: u64,
    ) -> Result<()> {
        // A separate durable observation cannot mutate the operational ledger.
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::retain_late_result", e))?;
        sqlx::query("SET LOCAL synchronous_commit = on")
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::retain_late_result", e))?;
        self.guard_run_erasure(&mut tx, &c.run, true).await?;
        let (value, phase_retired): (Value, bool) = sqlx::query_as(&format!(
            "SELECT {},
             COALESCE((r.phase->'seals'->-1->>'generation')::numeric >= $2::text::numeric, false)
             FROM {}.attempts a JOIN {}.runs r ON r.tenant=a.tenant AND r.id=a.run_id
             WHERE a.id=$1",
            self.attempt_projection("a"),
            self.schema,
            self.schema,
        ))
        .bind(id)
        .bind(c.generation.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::retain_late_result", e))?
        .ok_or(Error::NotFound)?;
        let op = decode_operation(value)?;
        if op.run != c.run {
            return Err(Error::PermissionDenied);
        }
        if phase_retired || op.retired {
            return Ok(());
        }
        op.validate_late_result_binding(result, c.generation)?;
        let value =
            serde_json::to_value(result).map_err(|e| storage("PgStore::retain_late_result", e))?;
        sqlx::query(&format!("INSERT INTO {}.late_results(operation,generation,worker,digest,observed_at,result) VALUES($1,$2,$3,$4,$5::text::numeric,$6) ON CONFLICT DO NOTHING", self.schema))
            .bind(id).bind(c.generation.to_string()).bind(&c.worker).bind(digest(&value)).bind(now.to_string()).bind(value)
            .execute(&mut *tx).await.map_err(|e| storage("PgStore::retain_late_result", e))?;
        tx.commit()
            .await
            .map_err(|e| storage("PgStore::retain_late_result", e))
    }
    /// Current owner can inspect observations without treating them as authoritative results.
    pub async fn late_results(&self, c: &Claim, now: u64) -> Result<Vec<LateResult>> {
        self.check(c, now, false).await?;
        let rows = sqlx::query(&format!(
            "SELECT l.operation,l.generation,l.worker,l.observed_at::text AS at,l.result,l.digest
             FROM {}.late_results l JOIN {}.attempts a ON a.id=l.operation
             JOIN {}.runs r ON r.tenant=a.tenant AND r.id=a.run_id
             WHERE r.tenant=$1 AND r.id=$2 AND r.owner_worker=$3
             AND r.owner_generation=$4::text::numeric AND NOT a.retired AND NOT l.rejected
             ORDER BY l.observed_at,l.digest",
            self.schema, self.schema, self.schema,
        ))
        .bind(&c.run.tenant)
        .bind(&c.run.id)
        .bind(&c.worker)
        .bind(c.generation.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| storage("PgStore::late_results", e))?;
        rows.into_iter()
            .map(|r| {
                Ok(LateResult {
                    operation: r
                        .try_get("operation")
                        .map_err(|e| storage("PgStore::late_results", e))?,
                    generation: r
                        .try_get::<String, _>("generation")
                        .map_err(|e| storage("PgStore::late_results", e))?
                        .parse()
                        .map_err(|e| storage("PgStore::late_results", e))?,
                    worker: r
                        .try_get("worker")
                        .map_err(|e| storage("PgStore::late_results", e))?,
                    observed_at: r
                        .try_get::<String, _>("at")
                        .map_err(|e| storage("PgStore::late_results", e))?
                        .parse()
                        .map_err(|e| storage("PgStore::late_results", e))?,
                    result: decode(
                        r.try_get("result")
                            .map_err(|e| storage("PgStore::late_results", e))?,
                    )?,
                    digest: r
                        .try_get("digest")
                        .map_err(|e| storage("PgStore::late_results", e))?,
                })
            })
            .collect()
    }
}
fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|e| storage("PgStore::decode", e))
}
// JSONB can reorder object keys and normalize numbers. Keep model input as
// JSON text so byte-sensitive recovery proofs survive a database round trip.
fn encode_operation(op: &Operation) -> Result<Value> {
    let mut value = json!(op);
    value["control_result"] = if op.result_metadata_only {
        value["result"].take()
    } else {
        Value::Null
    };
    if matches!(
        op.request.kind,
        OperationKind::Model | OperationKind::Compaction
    ) {
        let request = value["request"].as_object_mut().ok_or(Error::Storage)?;
        let input = request.remove("input").ok_or(Error::Storage)?;
        request.insert(
            "model_input_json".into(),
            Value::String(serde_json::to_string(&input).map_err(|_| Error::Storage)?),
        );
    }
    Ok(value)
}

fn decode_operation(mut value: Value) -> Result<Operation> {
    let control = value["control_result"].take();
    value["result_metadata_only"] = json!(!control.is_null());
    if !control.is_null() {
        value["result"] = control;
    }
    if let Some(request) = value.get_mut("request").and_then(Value::as_object_mut)
        && let Some(input) = request.remove("model_input_json")
    {
        let input = input.as_str().ok_or(Error::Storage)?;
        request.insert(
            "input".into(),
            serde_json::from_str(input).map_err(|_| Error::Storage)?,
        );
    }
    decode(value)
}

fn capacity_value(c: &Capacity) -> Value {
    json!({
        "global": c.global,
        "tenant": c.tenant,
        "run": c.run,
        "provider_quota": c.provider_quota,
        "queue": c.queue,
        "tenant_queue": c.tenant_queue,
        "service_principal_queue": c.service_principal_queue,
        "service_source_runs": c.service_source_runs,
        "service_principal_runs": c.service_principal_runs,
    })
}
/// Maps the definite "absent" and "not permitted" SQLSTATEs of the config read.
fn connect_error(error: sqlx::Error) -> Error {
    match error
        .as_database_error()
        .and_then(|db| db.code())
        .as_deref()
    {
        Some("3F000" | "42P01") => Error::NotFound,
        Some("42501") => Error::PermissionDenied,
        _ => storage("PgStore::connect", error),
    }
}
