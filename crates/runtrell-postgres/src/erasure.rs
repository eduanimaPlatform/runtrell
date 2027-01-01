// SPDX-License-Identifier: Apache-2.0
//! Run-tree erasure: fence and scrub SQL first, then erase host payloads.
use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunErasureState {
    Pending,
    Done,
}

impl PgStore {
    pub(crate) async fn has_unreclaimed_executions(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
    ) -> Result<bool> {
        sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM {}.executions WHERE tenant=$1 AND run_id=$2 AND NOT reclaimed)",
            self.schema,
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .fetch_one(conn)
        .await
        .map_err(|e| storage("transcript purge", e))
    }

    /// Runs under the same locked transaction as the purge marker.
    pub(crate) async fn purge_transcript_copies(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
    ) -> Result<()> {
        if self.has_unreclaimed_executions(conn, run).await? {
            return Err(Error::Pending("execution not reclaimed".into()));
        }
        sqlx::query(&format!(
            "DELETE FROM {}.executions WHERE tenant=$1 AND run_id=$2",
            self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .execute(&mut *conn)
        .await
        .map_err(|e| storage("transcript purge", e))?;

        let rows: Vec<(String, String, String, String, Value)> = sqlx::query_as(&format!(
            "SELECT l.operation,l.generation,l.worker,l.digest,l.result
             FROM {}.late_results l JOIN {}.attempts a ON l.operation=a.id
             WHERE a.tenant=$1 AND a.run_id=$2",
            self.schema, self.schema,
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| storage("transcript purge", e))?;
        for (operation, generation, worker, fingerprint, value) in rows {
            let mut result: ExternalResult = decode(value)?;
            result.clear_transcript(false);
            sqlx::query(&format!(
                "UPDATE {}.late_results SET result=$5 WHERE operation=$1 AND generation=$2 AND worker=$3 AND digest=$4",
                self.schema,
            ))
            .bind(operation)
            .bind(generation)
            .bind(worker)
            .bind(fingerprint)
            .bind(json!(result))
            .execute(&mut *conn)
            .await
            .map_err(|e| storage("transcript purge", e))?;
        }
        Ok(())
    }

    pub(crate) async fn redact_owner_payloads(
        &self,
        conn: &mut PgConnection,
        run: &RunHandle,
    ) -> Result<()> {
        sqlx::query(&format!(
            "UPDATE {}.owner_receipts SET receipt={}.erase_receipt_payload(receipt)
             WHERE receipt#>>'{{run,tenant}}'=$1 AND receipt#>>'{{run,id}}'=$2
             AND receipt<>{}.erase_receipt_payload(receipt)",
            self.schema, self.schema, self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .execute(conn)
        .await
        .map_err(|e| storage("PgStore::redact_owner_payloads", e))?;
        Ok(())
    }

    /// Read only erasure state; a missing run returns `NotFound`.
    pub async fn erasure_status(&self, run: &RunHandle) -> Result<Option<RunErasureState>> {
        let marker: Option<Option<String>> = sqlx::query_scalar(&format!(
            "SELECT erasure FROM {}.runs WHERE tenant=$1 AND id=$2",
            self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| storage("PgStore::erasure_status", e))?;
        match marker.ok_or(Error::NotFound)?.as_deref() {
            None => Ok(None),
            Some("pending") => Ok(Some(RunErasureState::Pending)),
            Some("done") => Ok(Some(RunErasureState::Done)),
            _ => Err(Error::Storage),
        }
    }

    /// Erase a terminal Run tree in an embedded host that owns both SQL and
    /// external payloads. The host authorizes the root and supplies every backend.
    pub async fn erase_run<P: RunPayloadStore>(
        &self,
        run: &RunHandle,
        payloads: &P,
        now: u64,
    ) -> Result<()> {
        let mut tx = self.execution_write().await?;
        sqlx::query(&format!(
            "SELECT {}.request_run_erasure($1,$2)",
            self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::request_run_erasure", e))?;
        self.stage_erasure_in(&mut tx, run, now).await?;
        self.commit(tx).await?;
        self.erase_staged_payloads(run, payloads).await
    }

    /// Fence a requested Run tree and scrub its SQL copies as the trusted worker.
    pub async fn stage_erasure(&self, run: &RunHandle, now: u64) -> Result<()> {
        let mut tx = self.execution_write().await?;
        self.stage_erasure_in(&mut tx, run, now).await?;
        self.commit(tx).await
    }

    async fn stage_erasure_in(
        &self,
        tx: &mut PgConnection,
        run: &RunHandle,
        now: u64,
    ) -> Result<()> {
        let rows = self.lock_tree(tx, run).await?;
        if rows
            .iter()
            .all(|(_, marker)| marker.as_deref() == Some("done"))
        {
            return Ok(());
        }
        // The first attempt must validate the entire tree before changing any row.
        for (record, marker) in &rows {
            if marker.is_some() {
                continue;
            }
            if !matches!(record.state, RunState::Terminal(_))
                || record
                    .owner
                    .as_ref()
                    .is_some_and(|owner| now < owner.lease_until)
                || !matches!(record.stop, Progress::Confirmed | Progress::NotRequired)
                || !matches!(record.cleanup, Progress::Confirmed | Progress::NotRequired)
                || !matches!(
                    record.settlement,
                    Progress::Confirmed | Progress::NotRequired
                )
            {
                return Err(Error::Pending(
                    "run not settled or physically cleaned".into(),
                ));
            }
            let attempts: Vec<Value> = sqlx::query_scalar(&format!(
                "SELECT {} FROM {}.attempts a WHERE tenant=$1 AND run_id=$2 ORDER BY id FOR UPDATE",
                self.attempt_projection("a"),
                self.schema
            ))
            .bind(&record.handle.tenant)
            .bind(&record.handle.id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            for value in attempts {
                let op = decode_operation(value)?;
                if !op.transcript_purge_ready() {
                    return Err(Error::Pending("operation not settled".into()));
                }
            }
            let unreclaimed: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(SELECT 1 FROM {}.executions WHERE tenant=$1 AND run_id=$2 AND NOT reclaimed)", self.schema
            ))
            .bind(&record.handle.tenant).bind(&record.handle.id)
            .fetch_one(&mut *tx).await.map_err(|e| storage("PgStore::erase_run", e))?;
            if unreclaimed {
                return Err(Error::Pending("execution not reclaimed".into()));
            }
            // A terminal Run can still have a stale lifetime permit. An operation
            // permit without a settled matching attempt may represent live work.
            let slots: Vec<(String, Value)> = sqlx::query_as(&format!(
                "SELECT key,kind FROM {}.slots WHERE tenant=$1 AND run=$2 ORDER BY key FOR UPDATE",
                self.schema
            ))
            .bind(&record.handle.tenant)
            .bind(&record.handle.id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            for (key, kind) in slots {
                let kind: OperationKind = decode(kind)?;
                let safe = match kind {
                    OperationKind::Run => {
                        key == format!("active:{}:{}", record.handle.tenant, record.handle.id)
                    }
                    OperationKind::ChildRun => {
                        sqlx::query_scalar::<_, bool>(&format!(
                            "SELECT EXISTS(SELECT 1 FROM {}.attempts WHERE id=$1 AND tenant=$2 AND run_id=$3 AND settled AND request->>'kind'='ChildRun')",
                            self.schema
                        ))
                        .bind(&key)
                        .bind(&record.handle.tenant)
                        .bind(&record.handle.id)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(|e| storage("PgStore::erase_run", e))?
                    }
                    _ => false,
                };
                if !safe {
                    return Err(Error::Pending("operation slot still held".into()));
                }
            }
        }
        for (record, marker) in &rows {
            if marker.is_some() {
                continue;
            }
            let h = &record.handle;
            let spec = scrub_spec(&record.spec);
            sqlx::query(&format!(
                "SELECT {}.stage_run_erasure($1,$2,$3)",
                self.schema
            ))
            .bind(&h.tenant)
            .bind(&h.id)
            .bind(json!(spec))
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            self.redact_owner_payloads(tx, h).await?;
            let attempts: Vec<Value> = sqlx::query_scalar(&format!(
                "SELECT {} FROM {}.attempts a WHERE tenant=$1 AND run_id=$2 ORDER BY id FOR UPDATE",
                self.attempt_projection("a"),
                self.schema
            ))
            .bind(&h.tenant)
            .bind(&h.id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            for value in attempts {
                let mut op = decode_operation(value)?;
                op.request.input = Value::Null;
                op.request.extension = None;
                op.request.provider_quota_group = None;
                op.body_admission = None;
                op.request.target.clear();
                op.request.version.clear();
                op.request.account_binding.clear();
                op.request.shared_budget_accounts.clear();
                op.request.scope = None;
                op.request.recovery_proof = None;
                op.request.recovery_until = None;
                op.result = op.result.map(scrub_result);
                // Erased attempts keep one normalized accounting result. The
                // control copy is only needed while the operation is live.
                op.result_metadata_only = false;
                for usage in &mut op.usage_observations {
                    scrub_usage(usage);
                }
                if let Some(recovery) = &mut op.recovery {
                    recovery.basis.clear();
                    scrub_usage(&mut recovery.previous);
                    scrub_usage(&mut recovery.settled);
                }
                op.unsettled_result = None;
                op.usage_receipt = None;
                op.send_worker = None;
                op.lookup_failure = None;
                op.accepted_external_id = None;
                for entry in &mut op.approvals {
                    // Keep decision, order and send attribution for audit. All
                    // review context and free-form reasons belong to the Run.
                    entry.request.id.clear();
                    entry.request.target.clear();
                    entry.request.input_digest.clear();
                    entry.request.principal.clear();
                    entry.request.catalog_revision.clear();
                    entry.request.route.name.clear();
                    entry.request.route.timeout_ms = 0;
                    entry.request.route.escalate_on_timeout = false;
                    entry.request.has_next = false;
                    entry.request.deadline = 0;
                    if let Some(ApprovalDecision::Escalate { reason }) = &mut entry.decision {
                        reason.clear();
                    }
                }
                self.update_attempt(
                    tx,
                    "request,result,usage_observations,recovery,control_result,usage_receipt,send_worker,unsettled_result,lookup_failure,accepted_external_id,approvals,body_admission".split(','),
                    encode_operation(&op)?,
                )
                .await?;
            }
            sqlx::query(&format!("DELETE FROM {}.late_results WHERE operation IN (SELECT id FROM {}.attempts WHERE tenant=$1 AND run_id=$2)",self.schema,self.schema))
                .bind(&h.tenant).bind(&h.id).execute(&mut *tx).await.map_err(|e| storage("PgStore::erase_run", e))?;
            sqlx::query(&format!(
                "DELETE FROM {}.executions WHERE tenant=$1 AND run_id=$2",
                self.schema
            ))
            .bind(&h.tenant)
            .bind(&h.id)
            .execute(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            let slots: Vec<String> = sqlx::query_scalar(&format!(
                "SELECT key FROM {}.slots WHERE tenant=$1 AND run=$2 ORDER BY key FOR UPDATE",
                self.schema
            ))
            .bind(&h.tenant)
            .bind(&h.id)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| storage("PgStore::erase_run", e))?;
            for key in slots {
                sqlx::query(&format!("DELETE FROM {}.slots WHERE key=$1", self.schema))
                    .bind(&key)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| storage("PgStore::erase_run", e))?;
                self.free(tx, &format!("slot:{key}")).await?;
            }
            self.remove_queue(tx, &engine::key(h)).await?;
        }
        Ok(())
    }

    /// Delete the saved payload targets and confirm erasure as the payload executor.
    pub async fn erase_staged_payloads<P: RunPayloadStore>(
        &self,
        run: &RunHandle,
        payloads: &P,
    ) -> Result<()> {
        let targets: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT {}.ready_erasure_targets($1,$2)",
            self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| storage("PgStore::ready_erasure_targets", e))?;
        let Some(targets) = targets else {
            return Ok(());
        };
        for target in decode::<Vec<RunHandle>>(targets.clone())? {
            payloads.erase_payloads(&target).await?;
        }
        let mut tx = self.execution_write().await?;
        sqlx::query(&format!(
            "SELECT {}.finish_run_erasure($1,$2,$3)",
            self.schema
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .bind(targets)
        .execute(&mut *tx)
        .await
        .map_err(|e| storage("PgStore::finish_run_erasure", e))?;
        self.commit(tx).await
    }

    async fn lock_tree(
        &self,
        conn: &mut PgConnection,
        root: &RunHandle,
    ) -> Result<Vec<(RunRecord, Option<String>)>> {
        // Read the effective specification as a separate JSON document, as in
        // the ordinary Run loader. Erasure needs no copy of the request spec.
        let values: Vec<(Value, Value)> = sqlx::query_as(&format!(
            "SELECT target - ARRAY['spec','request_spec'], target->'spec'
             FROM {}.lock_erasure_targets($1,$2) AS locked(target)",
            self.schema
        ))
        .bind(&root.tenant)
        .bind(&root.id)
        .fetch_all(conn)
        .await
        .map_err(|e| storage("PgStore::lock_erasure_targets", e))?;
        values
            .into_iter()
            .map(|(mut value, spec)| {
                let marker = decode(value["erasure"].clone())?;
                value["spec"] = spec;
                Ok((decode(value)?, marker))
            })
            .collect()
    }
}

fn scrub_spec(spec: &RunSpec) -> RunSpec {
    let mut clean = RunSpec::new(&spec.tenant, &spec.request_key, spec.account.clone(), "");
    clean.principal = spec.principal.clone();
    clean.parent = spec.parent.clone();
    clean.session = spec.session.clone();
    clean.config_version.clear();
    clean.purpose.clear();
    clean.validator.clear();
    clean.validator_version.clear();
    clean.continuation.instruction.clear();
    clean
}

fn scrub_result(result: ExternalResult) -> ExternalResult {
    match result {
        ExternalResult::Applied { mut usage, .. } => {
            scrub_usage(&mut usage);
            ExternalResult::Applied {
                physical_evidence: None,
                output: Value::Null,
                usage,
                external_id: None,
            }
        }
        ExternalResult::Failed { mut usage, .. } => {
            scrub_usage(&mut usage);
            ExternalResult::Failed {
                physical_evidence: None,
                code: "erased".into(),
                usage,
                retry_after: None,
                repair_hint: None,
                provider_diagnostic: None,
            }
        }
        ExternalResult::Accepted { .. } => ExternalResult::Accepted {
            external_id: String::new(),
        },
        mut ambiguous @ ExternalResult::Ambiguous(_) => {
            ambiguous.clear_ambiguity_diagnostic();
            ambiguous
        }
    }
}

fn scrub_usage(usage: &mut Usage) {
    usage.clear_transcript();
    usage.provider_allowance = None;
}
