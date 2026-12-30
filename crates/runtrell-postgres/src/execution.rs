// SPDX-License-Identifier: Apache-2.0
//! Execution receipts do not imply Run success, settlement or physical rediscovery.
use crate::*;
use runtrell::execution::{ExecutionLedger, ExecutionRecord, ExecutionStore};

pub(crate) const WRITE_SETTINGS: &str = "
    SET LOCAL synchronous_commit = on;
    SELECT pg_catalog.set_config(
        'lock_timeout',
        COALESCE(NULLIF(pg_catalog.current_setting('runtrell.write_lock_timeout', true), ''), '5s'),
        true
    ), pg_catalog.set_config(
        'statement_timeout',
        COALESCE(NULLIF(pg_catalog.current_setting('runtrell.write_statement_timeout', true), ''), '30s'),
        true
    )";

impl PgStore {
    pub(crate) async fn guard_run_erasure(
        &self,
        conn: &mut PgConnection,
        owner: &RunHandle,
        lock: bool,
    ) -> Result<()> {
        let sql = format!(
            "SELECT erasure IS NOT NULL OR ($3 AND transcript_purge IS NOT NULL) FROM {}.runs WHERE tenant=$1 AND id=$2{}",
            self.schema,
            if lock { " FOR UPDATE" } else { "" }
        );
        let marker: Option<bool> = sqlx::query_scalar(&sql)
            .bind(&owner.tenant)
            .bind(&owner.id)
            .bind(lock)
            .fetch_optional(conn)
            .await
            .map_err(|e| storage("PgStore::guard_run_erasure", e))?;
        if marker == Some(true) {
            return Err(Error::Closed);
        }
        Ok(())
    }
    pub(crate) async fn execution_write(&self) -> Result<sqlx::Transaction<'_, sqlx::Postgres>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| storage("PgStore::execution_write", e))?;
        sqlx::Executor::execute(&mut *tx, WRITE_SETTINGS)
            .await
            .map_err(|e| storage("PgStore::execution_write", e))?;
        Ok(tx)
    }
    async fn guard_phase_execution(
        &self,
        conn: &mut PgConnection,
        owner: &RunHandle,
        operation: &str,
    ) -> Result<()> {
        // The caller already holds the Run lock, which serializes with sealing.
        let fenced: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(
                SELECT 1 FROM {}.runs r LEFT JOIN {}.attempts a
                ON a.tenant=r.tenant AND a.run_id=r.id AND a.id=$3
                WHERE r.tenant=$1 AND r.id=$2 AND r.phase IS NOT NULL
                AND (a.id IS NULL OR a.retired)
            )",
            self.schema, self.schema,
        ))
        .bind(&owner.tenant)
        .bind(&owner.id)
        .bind(operation)
        .fetch_one(conn)
        .await
        .map_err(|e| storage("PgStore::guard_phase_execution", e))?;
        if fenced {
            return Err(Error::Closed);
        }
        Ok(())
    }

    async fn execution_row(
        &self,
        conn: &mut PgConnection,
        owner: &RunHandle,
        operation: &str,
        lock: bool,
    ) -> Result<ExecutionRecord> {
        let value = sqlx::query_scalar::<_, Value>(&format!(
            "SELECT to_jsonb(e) - 'tenant' - 'run_id' - 'reclaimed' FROM {}.executions e WHERE tenant=$1 AND run_id=$2 AND context_operation=$3{}",
            self.schema, if lock { " FOR UPDATE" } else { "" }))
            .bind(&owner.tenant).bind(&owner.id).bind(operation)
            .fetch_optional(conn).await.map_err(|e| storage("PgStore::execution_row", e))?.ok_or(Error::NotFound)?;
        decode(value)
    }

    async fn save_execution(&self, conn: &mut PgConnection, next: &ExecutionRecord) -> Result<()> {
        sqlx::query(&format!("UPDATE {}.executions SET revision=$4::text::numeric,cancel_requested=$5,observation=$6,resources=$7,reclaimed=$8 WHERE tenant=$1 AND run_id=$2 AND context_operation=$3", self.schema))
            .bind(&next.owner.tenant).bind(&next.owner.id).bind(&next.context_operation)
            .bind(next.revision.to_string()).bind(next.cancel_requested)
            .bind(next.observation.as_ref().map(serde_json::to_value).transpose().map_err(|e| storage("PgStore::save_execution", e))?)
            .bind(serde_json::to_value(&next.resources).map_err(|e| storage("PgStore::save_execution", e))?).bind(next.reclaimed())
            .execute(conn)
            .await
            .map_err(|e| storage("PgStore::save_execution", e))?;
        Ok(())
    }

    /// The scoped settlement transaction already holds the owning Run lock.
    pub(crate) async fn settle_execution_cost_at_reservation(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
        operation: &str,
    ) -> Result<()> {
        let mut record = self
            .execution_row(conn, run, operation, true)
            .await
            .map_err(|e| {
                if e == Error::NotFound {
                    Error::Pending("execution not reclaimed".into())
                } else {
                    e
                }
            })?;
        record.settle_cost_at_reservation()?;
        self.save_execution(conn, &record).await
    }
}
impl ExecutionStore for PgStore {
    fn execution_ledger(&self) -> impl ExecutionLedger + '_ {
        self.clone()
    }
}

impl ExecutionLedger for PgStore {
    async fn insert(&self, record: ExecutionRecord) -> Result<ExecutionRecord> {
        record.validate_intent()?;
        let mut tx = self.execution_write().await?;
        self.guard_run_erasure(&mut tx, &record.owner, true).await?;
        self.guard_phase_execution(&mut tx, &record.owner, &record.context_operation)
            .await?;
        sqlx::query(&format!("INSERT INTO {}.executions(owner,context_operation,request,revision,cancel_requested,observation,resources,reclaimed) VALUES($1,$2,$3,0,false,NULL,$4,false) ON CONFLICT DO NOTHING", self.schema))
            .bind(serde_json::to_value(&record.owner).map_err(|e| storage("PgStore::insert", e))?)
            .bind(&record.context_operation)
            .bind(serde_json::to_value(&record.request).map_err(|e| storage("PgStore::insert", e))?)
            .bind(serde_json::to_value(&record.resources).map_err(|e| storage("PgStore::insert", e))?)
            .execute(&mut *tx).await.map_err(|e| storage("PgStore::insert", e))?;
        let saved = self
            .execution_row(&mut tx, &record.owner, &record.context_operation, true)
            .await?;
        if saved.request != record.request {
            return Err(Error::Conflict);
        }
        self.commit(tx).await?;
        Ok(saved)
    }
    async fn get(&self, owner: &RunHandle, operation: &str) -> Result<ExecutionRecord> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| storage("PgStore::get", e))?;
        self.guard_run_erasure(&mut conn, owner, false).await?;
        self.execution_row(&mut conn, owner, operation, false).await
    }
    async fn cas(&self, expected: u64, record: ExecutionRecord) -> Result<ExecutionRecord> {
        let mut tx = self.execution_write().await?;
        self.guard_run_erasure(&mut tx, &record.owner, true).await?;
        let saved = self
            .execution_row(&mut tx, &record.owner, &record.context_operation, true)
            .await?;
        let next = saved.advance(expected, record)?;
        self.save_execution(&mut tx, &next).await?;
        self.commit(tx).await?;
        Ok(next)
    }
    async fn pending(&self) -> Result<Vec<ExecutionRecord>> {
        sqlx::query_scalar::<_, Value>(&format!("SELECT to_jsonb(e) - 'tenant' - 'run_id' - 'reclaimed' FROM {}.executions e WHERE NOT reclaimed ORDER BY tenant,run_id,context_operation", self.schema))
            .fetch_all(&self.pool).await.map_err(|e| storage("PgStore::pending", e))?.into_iter().map(decode).collect()
    }
}
