// SPDX-License-Identifier: Apache-2.0
//! A store whose chosen call fails once with a temporary storage failure.
use runtrell::*;
use serde_json::Value;
use std::sync::{Arc, Mutex};

pub(crate) struct Faulty<S> {
    inner: Arc<S>,
    /// Call name and how many of its calls still succeed before one fails.
    pub(crate) fault: Mutex<Option<(&'static str, u32)>>,
}
impl<S> Faulty<S> {
    pub(crate) fn new(inner: Arc<S>) -> Self {
        Self {
            inner,
            fault: Mutex::new(None),
        }
    }
    fn pass(&self, call: &str) -> Result<()> {
        let mut fault = self.fault.lock().unwrap();
        match &mut *fault {
            Some((name, left)) if *name == call && *left == 0 => {
                *fault = None;
                Err(Error::TransientStorage)
            }
            Some((name, left)) if *name == call => {
                *left -= 1;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl<S: ControlStore> RunStore for Faulty<S> {
    fn supports_phases(&self) -> bool {
        self.inner.supports_phases()
    }
    async fn seal_phase(
        &self,
        claim: &Claim,
        expected_revision: u64,
        output: Value,
        receipt: ValidationReceipt,
        now: u64,
    ) -> Result<RunRecord> {
        self.inner
            .seal_phase(claim, expected_revision, output, receipt, now)
            .await
    }
    async fn open_phase(
        &self,
        claim: &Claim,
        expected_revision: u64,
        input: PhaseInput,
        now: u64,
    ) -> Result<RunRecord> {
        self.inner
            .open_phase(claim, expected_revision, input, now)
            .await
    }
    fn supports_transcript_purge(&self) -> bool {
        self.inner.supports_transcript_purge()
    }
    async fn renew(&self, claim: &Claim, now: u64, lease: u64) -> Result<RenewOutcome> {
        self.inner.renew(claim, now, lease).await
    }
    async fn find_request(&self, spec: &RunSpec) -> Result<Option<RunHandle>> {
        self.inner.find_request(spec).await
    }
    async fn start(&self, spec: RunSpec) -> Result<RunHandle> {
        self.inner.start(spec).await
    }
    async fn admit_child(
        &self,
        claim: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> Result<RunHandle> {
        self.inner
            .admit_child(claim, operation_key, spec, now)
            .await
    }
    async fn get(&self, run: &RunHandle) -> Result<RunRecord> {
        self.inner.get(run).await
    }
    async fn get_embedded(&self, handle: &RunHandle) -> Result<RunRecord> {
        self.inner.get_embedded(handle).await
    }
    async fn claim(&self, run: &RunHandle, worker: &str, now: u64, lease: u64) -> Result<Claim> {
        self.inner.claim(run, worker, now, lease).await
    }
    async fn check(&self, claim: &Claim, now: u64, new_work: bool) -> Result<RunRecord> {
        self.pass("check")?;
        self.inner.check(claim, now, new_work).await
    }
    async fn checkpoint(
        &self,
        claim: &Claim,
        expected: u64,
        checkpoint: Checkpoint,
        now: u64,
    ) -> Result<()> {
        self.inner
            .checkpoint(claim, expected, checkpoint, now)
            .await
    }
    async fn cancel(&self, run: &RunHandle, reason: &str) -> Result<()> {
        self.inner.cancel(run, reason).await
    }
    async fn cancel_claim(&self, claim: &Claim, reason: &str, now: u64) -> Result<()> {
        self.inner.cancel_claim(claim, reason, now).await
    }
    async fn terminate(&self, claim: &Claim, terminal: Terminal, now: u64) -> Result<()> {
        self.pass("terminate")?;
        self.inner.terminate(claim, terminal, now).await
    }
    async fn terminate_at_reservation(&self, claim: &Claim, now: u64) -> Result<()> {
        self.pass("terminate_at_reservation")?;
        self.inner.terminate_at_reservation(claim, now).await
    }
    async fn finalize(&self, claim: &Claim, completion: Completion, now: u64) -> Result<()> {
        self.inner.finalize(claim, completion, now).await
    }
    async fn wait(&self, claim: &Claim, reason: &str, now: u64) -> Result<()> {
        self.inner.wait(claim, reason, now).await
    }
    async fn cleanup(
        &self,
        claim: &Claim,
        stop: Progress,
        cleanup: Progress,
        now: u64,
    ) -> Result<()> {
        self.inner.cleanup(claim, stop, cleanup, now).await
    }
}
impl<S: ControlStore> BudgetAuthority for Faulty<S> {
    async fn create_account_with_policy(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
        policy: AccountPolicy,
    ) -> Result<String> {
        self.inner
            .create_account_with_policy(tenant, limit, parent, policy)
            .await
    }
    async fn finalization_allowed(&self, claim: &Claim, now: u64) -> Result<()> {
        self.inner.finalization_allowed(claim, now).await
    }
    async fn exhaust(&self, claim: &Claim, now: u64) -> Result<()> {
        self.inner.exhaust(claim, now).await
    }
    async fn create_account(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
    ) -> Result<String> {
        self.inner.create_account(tenant, limit, parent).await
    }
    async fn account(&self, id: &str) -> Result<Account> {
        self.inner.account(id).await
    }
    async fn remaining(&self, claim: &Claim, now: u64) -> Result<Amount> {
        self.inner.remaining(claim, now).await
    }
    async fn warnings(&self, claim: &Claim, now: u64) -> Result<Vec<Warning>> {
        self.inner.warnings(claim, now).await
    }
}
impl<S: ControlStore> OperationStore for Faulty<S> {
    async fn budget_selection_time(&self) -> Result<u64> {
        self.inner.budget_selection_time().await
    }

    async fn approval(
        &self,
        claim: &Claim,
        operation: &str,
        update: ApprovalUpdate,
        now: u64,
    ) -> Result<ApprovalEntry> {
        self.pass("approval")?;
        self.inner.approval(claim, operation, update, now).await
    }
    async fn observe_usage_receipt(
        &self,
        claim: &Claim,
        id: &str,
        usage: Usage,
        now: u64,
    ) -> Result<()> {
        self.pass("observe_usage_receipt")?;
        self.inner
            .observe_usage_receipt(claim, id, usage, now)
            .await
    }

    async fn observe_result(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> Result<()> {
        self.inner.observe_result(claim, id, result, now).await
    }
    async fn record_lookup_failure(
        &self,
        claim: &Claim,
        id: &str,
        failure: LookupFailure,
        now: u64,
    ) -> Result<()> {
        self.inner
            .record_lookup_failure(claim, id, failure, now)
            .await
    }
    async fn proven_unsent(&self, claim: &Claim, id: &str, scope: &str, now: u64) -> Result<()> {
        self.inner.proven_unsent(claim, id, scope, now).await
    }
    async fn abort_unsent(&self, claim: &Claim, id: &str, now: u64) -> Result<ExternalResult> {
        self.inner.abort_unsent(claim, id, now).await
    }
    async fn abort_unsent_at_limit(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
        reason: CloseReason,
    ) -> Result<ExternalResult> {
        self.inner
            .abort_unsent_at_limit(claim, id, now, reason)
            .await
    }
    async fn begin_with(
        &self,
        claim: &Claim,
        request: DispatchRequest,
        options: ReservationOptions<'_>,
    ) -> Result<Operation> {
        self.inner.begin_with(claim, request, options).await
    }
    async fn save_model_recovery_proof(
        &self,
        claim: &Claim,
        operation: &str,
        proof: RecoveryProof,
        now: u64,
    ) -> Result<Operation> {
        self.inner
            .save_model_recovery_proof(claim, operation, proof, now)
            .await
    }
    async fn list_operations(&self, run: &RunHandle) -> Result<Vec<Operation>> {
        self.inner.list_operations(run).await
    }
    async fn operation(&self, run: &RunHandle, key: &str) -> Result<Option<Operation>> {
        self.inner.operation(run, key).await
    }
    async fn mark_pending_send(
        &self,
        claim: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        limit: Option<(u64, String)>,
    ) -> Result<()> {
        self.pass("mark_pending_send")?;
        self.inner
            .mark_pending_send(claim, id, approval, now, limit)
            .await
    }
    async fn begin_body(
        &self,
        claim: &Claim,
        id: &str,
        now: &(dyn Fn() -> Result<u64> + Sync),
    ) -> Result<()> {
        self.inner.begin_body(claim, id, now).await
    }
    async fn settle_expired(&self, run: &RunHandle, now: u64) -> Result<()> {
        self.inner.settle_expired(run, now).await
    }
    async fn settle_recovered(
        &self,
        run: &RunHandle,
        id: &str,
        recovery: SettlementRecovery,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        self.inner
            .settle_recovered(run, id, recovery, command, now)
            .await
    }
    async fn resume_held(
        &self,
        run: &RunHandle,
        expected_revision: u64,
        command: OwnerCommand,
        now: u64,
    ) -> Result<OwnerReceipt> {
        self.inner
            .resume_held(run, expected_revision, command, now)
            .await
    }
    async fn owner_receipt(&self, key: &str) -> Result<Option<OwnerReceipt>> {
        self.inner.owner_receipt(key).await
    }
    async fn settle_storage_limit(&self, claim: &Claim, id: &str, now: u64) -> Result<()> {
        self.pass("settle_storage_limit")?;
        self.inner.settle_storage_limit(claim, id, now).await
    }
    async fn record(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> Result<()> {
        self.pass("record")?;
        self.inner.record(claim, id, result, now).await
    }
}
impl<S: ControlStore> Scheduler for Faulty<S> {
    async fn acquire(&self, request: SlotRequest) -> Result<()> {
        self.inner.acquire(request).await
    }
    async fn release_slot(&self, key: &str) -> Result<()> {
        self.inner.release_slot(key).await
    }
    async fn enqueue(&self, entry: QueueEntry) -> Result<()> {
        self.inner.enqueue(entry).await
    }
    async fn dequeue(&self, now: u64) -> Result<Option<QueueEntry>> {
        self.inner.dequeue(now).await
    }
}
