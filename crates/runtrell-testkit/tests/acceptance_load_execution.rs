// SPDX-License-Identifier: Apache-2.0
use runtrell::{execution::*, memory::MemoryStore, *};
use runtrell_testkit::*;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::pin,
    sync::{Arc, atomic::Ordering},
    task::{Context, Waker},
};

async fn run(store: &MemoryStore, key: &str) -> (Claim, String) {
    let account = store
        .create_account("t", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let handle = store
        .start(RunSpec::new("t", key, account.clone(), "input"))
        .await
        .unwrap();
    (
        store.claim(&handle, "worker", 0, 100).await.unwrap(),
        account,
    )
}

fn request() -> ExecutionRequest {
    ExecutionRequest::process("fixture", vec![])
}

struct RecycledObservation {
    backend: FakeExecutionBackend,
    other: ToolContext,
    same_owner: bool,
}

impl ExecutionBackend for RecycledObservation {
    fn capabilities(&self) -> Capabilities {
        self.backend.capabilities()
    }
    async fn acquire(&self, c: &ToolContext, r: &ExecutionRequest) -> Result<ExecutionRef> {
        self.backend.acquire(c, r).await
    }
    async fn start(&self, c: &ToolContext, e: &ExecutionRef) -> Result<()> {
        self.backend.start(c, e).await
    }
    async fn lookup(&self, c: &ToolContext) -> Result<Option<Observation>> {
        let observation = self.backend.lookup(c).await?;
        if observation
            .as_ref()
            .is_some_and(|o| o.state == ExecutionState::Destroyed)
        {
            if self.same_owner {
                let mut stale = observation.unwrap();
                stale.execution.runtime_version = "retired-runtime".into();
                stale.cost_micro_usd = Some(97);
                return Ok(Some(stale));
            }
            return self.backend.lookup(&self.other).await;
        }
        Ok(observation)
    }
    async fn cancel(&self, c: &ToolContext) -> Result<()> {
        self.backend.cancel(c).await
    }
    async fn stop(&self, c: &ToolContext) -> Result<Progress> {
        self.backend.stop(c).await
    }
    async fn destroy(&self, c: &ToolContext) -> Result<Progress> {
        self.backend.destroy(c).await
    }
}

#[tokio::test]
async fn takeover_rejects_stale_result_and_recycled_execution_observation() {
    rejects_recycled_execution(false).await;
}

#[tokio::test]
async fn rejects_late_release_from_a_different_runtime_version() {
    rejects_recycled_execution(true).await;
}

async fn rejects_recycled_execution(same_owner: bool) {
    let _outcomes = test_outcomes::guard();
    let store = Arc::new(MemoryStore::default());
    let (old, account) = run(&store, "old").await;
    let (other, _) = run(&store, "other").await;
    let rt = runtime(store.clone(), FakeModel::default(), vec![]);
    let backend = FakeExecutionBackend::default();
    backend.lose.store(true, Ordering::SeqCst);
    let ledger = MemoryExecutionLedger::default();
    let reserve = Amount::new(0, 100);
    let unresolved = rt
        .execute_backend(&old, "code", request(), reserve, &ledger, &backend)
        .await
        .unwrap();
    assert_eq!(unresolved, ambiguous_fixture());
    let op = store.operation(&old.run, "code").await.unwrap().unwrap();
    rt.clock.set(old.lease_until);
    let current = store
        .claim(&old.run, "replacement", rt.clock.now(), 100)
        .await
        .unwrap();
    assert!(current.generation > old.generation);
    let state = store.get(&current.run).await.unwrap();
    let stale = ExternalResult::Applied {
        physical_evidence: None,
        output: json!({"answer": "old worker"}),
        usage: Usage::measured(0, 0, 97),
        external_id: Some(op.id.clone()),
    };
    assert_eq!(
        store.record(&old, &op.id, stale, rt.clock.now()).await,
        Err(Error::OwnershipLost)
    );
    assert_eq!(
        store
            .checkpoint(
                &old,
                state.revision,
                Checkpoint {
                    schema: 1,
                    revision: state.revision,
                    payload: Value::Null,
                    messages: vec![],
                    cursor: 0,
                },
                rt.clock.now()
            )
            .await,
        Err(Error::OwnershipLost)
    );

    let other_context = ToolContext {
        managed_send: None,
        recovery_proof: None,
        claim: other.clone(),
        principal: "host".into(),
        operation: op.id.clone(),
        attempt: 1,
        deadline: None,
        permission: "execute".into(),
        additional_permissions: vec![],
        account_binding: "host".into(),
    };
    let recycled_ref = backend.acquire(&other_context, &request()).await.unwrap();
    assert_eq!(recycled_ref.id, op.id);
    *backend.output.lock().unwrap() = Some(json!({"answer": "other execution"}));
    backend.start(&other_context, &recycled_ref).await.unwrap();
    assert_eq!(
        backend.destroy(&other_context).await.unwrap(),
        Progress::Confirmed
    );
    let other_evidence = backend.lookup(&other_context).await.unwrap();
    *backend.output.lock().unwrap() = None;
    let recycled = RecycledObservation {
        backend: backend.clone(),
        other: other_context,
        same_owner,
    };
    let after = rt
        .execute_backend(&current, "code", request(), reserve, &ledger, &recycled)
        .await;
    assert_eq!(after, Err(Error::UsageUnknown));
    assert_eq!(
        store
            .operation(&current.run, "code")
            .await
            .unwrap()
            .unwrap()
            .lookup_failure,
        Some(LookupFailure::PermissionDenied)
    );
    let evidence = ledger.get(&current.run, &op.id).await.unwrap();
    assert_eq!(evidence.observation.unwrap().execution.owner, current.run);
    assert!(!evidence.resources[&Resource::Disk].released);
    assert_eq!(
        store.account(&account).await.unwrap().used,
        Amount::default()
    );
    assert_eq!(store.account(&account).await.unwrap().reserved, reserve);
    assert!(store.list_operations(&other.run).await.unwrap().is_empty());
    assert_eq!(
        backend.lookup(&recycled.other).await.unwrap(),
        other_evidence
    );

    let result = rt
        .execute_backend(&current, "code", request(), reserve, &ledger, &backend)
        .await
        .unwrap();
    assert!(
        matches!(result, ExternalResult::Applied { output, .. } if output == json!({"answer":42}))
    );
    let op = store
        .operation(&current.run, "code")
        .await
        .unwrap()
        .unwrap();
    assert!(op.settled);
    assert_eq!(op.send_count, 1);
    assert_eq!(
        store.account(&account).await.unwrap().used,
        Amount::default()
    );
}

#[tokio::test]
async fn sandbox_capacity_is_held_during_acquisition_and_unconfirmed_cleanup() {
    let _outcomes = test_outcomes::guard();
    let mut limits = Capacity::default();
    limits.global.insert(OperationKind::Sandbox, 2);
    let store = Arc::new(MemoryStore::new(limits));
    let (claim, account) = run(&store, "acquiring").await;
    let (stopping, _) = run(&store, "stopping").await;
    let (other, _) = run(&store, "contender").await;
    let rt = runtime(store.clone(), FakeModel::default(), vec![]);
    let ledger = MemoryExecutionLedger::default();
    let backend = FakeExecutionBackend::default();
    backend.create_late.store(true, Ordering::SeqCst);
    let reserve = Amount::new(0, 100);
    let stop_backend = FakeExecutionBackend::default();
    stop_backend.fail_cleanup.store(true, Ordering::SeqCst);
    let _ = rt
        .execute_backend(
            &stopping,
            "code",
            request(),
            reserve,
            &ledger,
            &stop_backend,
        )
        .await;
    let stop_op = store
        .operation(&stopping.run, "code")
        .await
        .unwrap()
        .unwrap();
    let pending = ledger.get(&stopping.run, &stop_op.id).await.unwrap();
    assert!(pending.resources[&Resource::Cpu].released);
    assert!(!pending.reclaimed());
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 1);
    let mut acquiring =
        pin!(rt.execute_backend(&claim, "code", request(), reserve, &ledger, &backend));
    assert!(
        acquiring
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 2);
    assert_eq!(
        rt.execute_backend(&other, "code", request(), reserve, &ledger, &backend)
            .await,
        Err(Error::Backpressure)
    );
    rt.cancel_backend(&claim, "code", &ledger, &backend)
        .await
        .unwrap();
    assert_eq!(store.get(&claim.run).await.unwrap().stop, Progress::Unknown);
    assert_eq!(store.account(&account).await.unwrap().reserved, reserve);
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 2);

    backend.fail_cleanup.store(true, Ordering::SeqCst);
    backend.create_late.store(false, Ordering::SeqCst);
    let _ = acquiring.await;
    let op = store.operation(&claim.run, "code").await.unwrap().unwrap();
    let record = ledger.get(&claim.run, &op.id).await.unwrap();
    assert!(record.resources[&Resource::Cpu].released);
    assert!(!record.resources[&Resource::Disk].released);
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 2);
    assert_eq!(
        rt.execute_backend(&other, "code", request(), reserve, &ledger, &backend)
            .await,
        Err(Error::Backpressure)
    );
    // Control work still progresses while both Sandbox permits are held.
    rt.cancel_backend(&stopping, "code", &ledger, &stop_backend)
        .await
        .unwrap();
    assert!(
        ledger
            .get(&stopping.run, &stop_op.id)
            .await
            .unwrap()
            .reclaimed()
    );
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 1);
    assert!(matches!(
        rt.execute_backend(&other, "code", request(), reserve, &ledger, &backend)
            .await
            .unwrap(),
        ExternalResult::Applied { .. }
    ));
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 1);
    rt.cancel_backend(&claim, "code", &ledger, &backend)
        .await
        .unwrap();
    assert!(ledger.get(&claim.run, &op.id).await.unwrap().reclaimed());
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    assert_eq!(store.slot_count(OperationKind::Sandbox).await, 0);
}
