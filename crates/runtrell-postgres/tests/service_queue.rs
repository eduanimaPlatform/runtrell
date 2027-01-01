// SPDX-License-Identifier: Apache-2.0
use runtrell::*;
use runtrell_postgres::PgStore;
use runtrell_testkit::SendBody;

#[tokio::test]
async fn atomic_claim_rollback_and_generation_handoff() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("service_queue_{}", uuid::Uuid::new_v4().simple());
    let first = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let second = PgStore::connect(
        runtrell_postgres::pool_options()
            .connect(&url)
            .await
            .unwrap(),
        &schema,
        Capacity::default(),
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = first
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "key", account, "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    assert!(second.claim_next("second", 1, 10).await.unwrap().is_none());
    tx.commit().await.unwrap();

    first.fail_next_write();
    assert!(first.claim_next("first", 1, 10).await.is_err());
    assert_eq!(first.queue_len().await.unwrap(), 1);
    assert_eq!(first.slot_count(OperationKind::Run).await.unwrap(), 0);
    let (a, b) = tokio::join!(
        first.claim_next("first", 1, 10),
        second.claim_next("second", 1, 10)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a.is_some(), b.is_some());
    let claim = a.or(b).unwrap();
    assert_eq!(claim.run, run);
    assert_eq!(first.slot_count(OperationKind::Run).await.unwrap(), 1);
    first.fail_next_write();
    assert_eq!(
        first.handoff(&claim, "shutdown", 3, 2).await,
        Err(Error::Storage)
    );
    first.check(&claim, 2, false).await.unwrap();
    assert_eq!(first.slot_count(OperationKind::Run).await.unwrap(), 1);
    first.handoff(&claim, "shutdown", 3, 2).await.unwrap();
    assert_eq!(first.slot_count(OperationKind::Run).await.unwrap(), 0);
    assert!(second.claim_next("second", 2, 10).await.unwrap().is_none());
    let resumed = second.claim_next("second", 3, 10).await.unwrap().unwrap();
    assert!(resumed.generation > claim.generation);
    assert_eq!(
        first.check(&claim, 3, false).await.unwrap_err(),
        Error::OwnershipLost
    );
    let recovered = first
        .claim_next("replacement", 13, 10)
        .await
        .unwrap()
        .unwrap();
    assert!(recovered.generation > resumed.generation);
    assert_eq!(first.slot_count(OperationKind::Run).await.unwrap(), 1);
}

#[tokio::test]
async fn terminal_settlement_delay_leaves_other_service_runs_eligible() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("service_settlement_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "terminal-check", account.clone(), "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let claim = store.claim_next("owner", 1, 10).await.unwrap().unwrap();
    let reservation = Amount::new(10, 10);
    let req = DispatchRequest::new(
        "tool",
        OperationKind::Tool,
        "fake",
        serde_json::json!({}),
        reservation,
    );
    let op = store.begin(&claim, req, 1).await.unwrap();
    store.mark_sent(&claim, &op.id, 1).await.unwrap();
    store
        .terminate(&claim, Terminal::Failed("business ended".into()), 1)
        .await
        .unwrap();
    store.handoff(&claim, "terminal", 2, 1).await.unwrap();

    let recovery = store.claim_next("reconcile", 2, 10).await.unwrap().unwrap();
    assert_eq!(recovery.run, run);
    store.handoff(&recovery, "settlement", 3, 2).await.unwrap();

    let reopened = PgStore::connect(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    assert!(
        !reopened
            .recovery_candidates(3)
            .await
            .unwrap()
            .contains(&run)
    );
    assert!(
        reopened
            .recovery_candidates(4_002)
            .await
            .unwrap()
            .contains(&run)
    );
    let metrics = reopened.service_metrics(3).await.unwrap();
    assert_eq!(
        (
            metrics.delayed,
            metrics.pending_settlement,
            metrics.run_slots
        ),
        (1, 1, 0)
    );
    assert_eq!(
        reopened.account(&account).await.unwrap().reserved,
        reservation
    );
    let mut tx = pool.begin().await.unwrap();
    let other = reopened
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "other-run", account, "input"),
            "source",
            3,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let next = reopened
        .claim_next("worker", 3, 100_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.run, other);
    assert!(
        reopened
            .claim_next("worker", 4_001, 10)
            .await
            .unwrap()
            .is_none()
    );
    let due = reopened
        .claim_next("worker", 4_002, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(due.run, run);
}

use runtrell_postgres::{RunHandler, WorkerLimits, WorkerResources, WorkerYield, run_worker};
use runtrell_testkit::TestClock;
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex, mpsc as blocking_channel},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, watch};

struct StopHandler {
    started: mpsc::UnboundedSender<RunHandle>,
    stage_started: mpsc::UnboundedSender<Claim>,
    first_stage: Mutex<Option<blocking_channel::Receiver<()>>>,
    waiting_on_io: mpsc::UnboundedSender<RunHandle>,
    finish_io: Arc<Semaphore>,
}

impl RunHandler for StopHandler {
    async fn advance(
        &self,
        claim: Claim,
        resources: WorkerResources,
        mut stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        self.started.send(claim.run.clone()).unwrap();
        let first_stage = self.first_stage.lock().unwrap().take();
        let stage_started = self.stage_started.clone();
        let reservation = resources
            .reserve_memory(NonZeroUsize::new(6).unwrap())
            .await
            .unwrap();
        let (reservation, assembled) = reservation
            .run_blocking(move || {
                if let Some(gate) = first_stage {
                    stage_started.send(claim.clone()).unwrap();
                    let _ = gate.recv_timeout(Duration::from_secs(3));
                }
                claim.run
            })
            .await;
        drop(reservation);
        self.waiting_on_io.send(assembled).unwrap();
        self.finish_io.acquire().await.unwrap().forget();
        while !*stop.borrow_and_update() {
            if stop.changed().await.is_err() {
                break;
            }
        }
        Ok(WorkerYield {
            reason: "shutdown".into(),
            ready_at: 2,
        })
    }
}

#[tokio::test]
async fn one_worker_advances_two_runs_and_drains_without_claiming_a_third() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_stop_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut admitted = Vec::new();
    for key in ["first", "second", "third"] {
        admitted.push(
            store
                .start_service_in(
                    &mut tx,
                    RunSpec::new("tenant", key, account.clone(), "input"),
                    "source",
                    1,
                )
                .await
                .unwrap(),
        );
    }
    tx.commit().await.unwrap();

    let (started, mut observed) = mpsc::unbounded_channel();
    let (stage_started, mut entered_stage) = mpsc::unbounded_channel();
    let (finish_first_stage, first_stage) = blocking_channel::channel();
    let (waiting_on_io, mut io_wait) = mpsc::unbounded_channel();
    let finish_io = Arc::new(Semaphore::new(0));
    let handler = Arc::new(StopHandler {
        started,
        stage_started,
        first_stage: Mutex::new(Some(first_stage)),
        waiting_on_io,
        finish_io: finish_io.clone(),
    });
    let (stop, shutdown) = watch::channel(false);
    let clock = Arc::new(TestClock::default());
    clock.set(1);
    let control = store.clone();
    let worker_clock = clock.clone();
    let worker = tokio::spawn(async move {
        run_worker(
            control,
            "worker",
            WorkerLimits {
                runs: NonZeroUsize::new(2).unwrap(),
                memory_stages: NonZeroUsize::new(2).unwrap(),
                memory_budget_bytes: NonZeroUsize::new(10).unwrap(),
                poll: Duration::from_millis(10),
                lease_ms: 1_000,
                drain: Duration::from_secs(15),
            },
            worker_clock,
            handler,
            &Notify::new(),
            shutdown,
        )
        .await
    });
    let claim = tokio::time::timeout(Duration::from_secs(5), entered_stage.recv())
        .await
        .unwrap()
        .unwrap();
    clock.set(2);
    tokio::time::timeout(Duration::from_secs(2), async {
        while store
            .get(&claim.run)
            .await
            .unwrap()
            .owner
            .unwrap()
            .lease_until
            <= claim.lease_until
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker must renew the lease during memory-stage work");
    let seen = tokio::time::timeout(Duration::from_secs(15), async {
        [
            observed.recv().await.unwrap(),
            observed.recv().await.unwrap(),
        ]
    })
    .await
    .unwrap();
    assert!(seen.contains(&admitted[0]));
    assert!(seen.contains(&admitted[1]));
    assert!(io_wait.try_recv().is_err());
    finish_first_stage
        .send(())
        .expect("the memory stage must remain active through lease renewal");

    let first = tokio::time::timeout(Duration::from_secs(5), io_wait.recv())
        .await
        .unwrap()
        .unwrap();
    // Both runs must reach the simulated I/O wait with one memory stage permit.
    let second = tokio::time::timeout(Duration::from_secs(2), io_wait.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first, second);
    assert!(seen.contains(&first) && seen.contains(&second));
    finish_io.add_permits(2);
    let metrics = store.service_metrics(1).await.unwrap();
    assert_eq!(
        (metrics.active, metrics.eligible, metrics.run_slots),
        (2, 1, 2)
    );
    assert_eq!(metrics.oldest_wait_ms, Some(0));
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(observed.try_recv().is_err());
    assert_eq!(store.get(&admitted[2]).await.unwrap().generation, 0);
    let metrics = store.service_metrics(1).await.unwrap();
    assert_eq!((metrics.delayed, metrics.run_slots), (2, 0));
    assert_eq!(store.service_metrics(2).await.unwrap().eligible, 3);
}

#[tokio::test]
async fn rotation_skips_saturated_lanes_and_preserves_equal_priority_fifo() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("service_rotation_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(
        pool.clone(),
        &schema,
        Capacity {
            service_source_runs: 1,
            service_principal_runs: 1,
            ..Capacity::default()
        },
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut runs = Vec::new();
    for (tenant, source, principal, key) in [
        ("a", "x", "p", "1"),
        ("a", "x", "q", "2"),
        ("a", "y", "p", "3"),
        ("a", "z", "q", "4"),
        ("b", "x", "p", "5"),
    ] {
        let account = store
            .create_account_in(&mut tx, tenant, Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new(tenant, key, account, "input");
        spec.principal = principal.into();
        runs.push(
            store
                .start_service_in(&mut tx, spec, source, 1)
                .await
                .unwrap(),
        );
    }
    tx.commit().await.unwrap();

    let first = store.claim_next("one", 1, 100).await.unwrap().unwrap();
    assert_eq!(first.run, runs[0]);
    assert_eq!(
        store.claim_next("two", 1, 100).await.unwrap().unwrap().run,
        runs[4]
    );
    assert_eq!(
        store.claim_next("two", 1, 100).await.unwrap().unwrap().run,
        runs[3]
    );
    assert!(store.claim_next("two", 1, 100).await.unwrap().is_none());
    store.handoff(&first, "paused", 50, 2).await.unwrap();
    assert_eq!(
        store.claim_next("two", 2, 100).await.unwrap().unwrap().run,
        runs[2]
    );
}

#[tokio::test]
async fn cancellation_racing_claim_closes_new_work() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("service_cancel_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "key", account, "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (claim, cancel) = tokio::join!(
        store.claim_next("worker", 2, 100),
        store.cancel(&run, "requested")
    );
    cancel.unwrap();
    let terminal = store.get(&run).await.unwrap();
    assert_eq!(
        terminal.state,
        RunState::Terminal(Terminal::Cancelled("requested".into()))
    );
    if let Some(claim) = claim.unwrap() {
        assert_eq!(
            store.check(&claim, 2, true).await.unwrap_err(),
            Error::Closed
        );
        // A dead owner of an already terminal Run must not strand the Run slot.
        let recovery = store
            .claim_next("replacement", 102, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovery.run, run);
        store.handoff(&recovery, "done", 102, 102).await.unwrap();
    }
    assert!(
        store
            .claim_next("worker", 103, 100)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 0);
    store.cancel(&run, "repeat").await.unwrap();
    assert_eq!(store.get(&run).await.unwrap().state, terminal.state);
}

async fn cancellation_dispatch_fixture(kind: OperationKind) -> (PgStore, String, Claim, Operation) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("service_dispatch_cancel_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    store
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "key", account.clone(), "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let claim = store.claim_next("worker", 2, 100).await.unwrap().unwrap();
    let dispatch = DispatchRequest::new(
        "effect",
        kind,
        "fixture",
        serde_json::json!({}),
        Amount::new(10, 10),
    );
    let operation = store.begin(&claim, dispatch, 2).await.unwrap();
    (store, account, claim, operation)
}

async fn record_sent_operation(store: &PgStore, claim: &Claim, operation: &Operation) {
    let reconciled = ExternalResult::Applied {
        physical_evidence: None,
        output: serde_json::json!({"receipt": "fixture"}),
        usage: Usage::measured(1, 1, 2),
        external_id: Some("effect-1".into()),
    };
    for _ in 0..2 {
        store
            .record(claim, &operation.id, reconciled.clone(), 4)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn cancellation_racing_dispatch_preserves_the_operation_for_settlement() {
    let (store, account, claim, operation) =
        cancellation_dispatch_fixture(OperationKind::Model).await;
    let run = &claim.run;
    let (sent, canceled) = tokio::join!(
        store.mark_sent(&claim, &operation.id, 3),
        store.cancel(run, "requested"),
    );
    canceled.unwrap();
    let in_flight = store.service_metrics(3).await.unwrap();
    assert_eq!(in_flight.uncertain_operations, i64::from(sent.is_ok()));
    assert_eq!(in_flight.eligible, 0);
    let charged = match sent {
        Ok(()) => {
            record_sent_operation(&store, &claim, &operation).await;
            Amount::new(2, 2)
        }
        Err(Error::Closed) => {
            let saved = store
                .operation(run, &operation.request.key)
                .await
                .unwrap()
                .unwrap();
            if !saved.settled {
                store.abort_unsent(&claim, &operation.id, 4).await.unwrap();
            }
            Amount::new(0, 0)
        }
        Err(error) => panic!("unexpected dispatch outcome: {error}"),
    };
    assert_dispatch_settled(&store, &account, charged).await;
    store.cancel(run, "repeat").await.unwrap();
    assert_eq!(
        store.get(run).await.unwrap().state,
        RunState::Terminal(Terminal::Cancelled("requested".into()))
    );
    assert_eq!(
        store.mark_sent(&claim, &operation.id, 5).await,
        Err(Error::Closed)
    );
}

async fn assert_dispatch_settled(store: &PgStore, account: &str, charged: Amount) {
    let settled = store.account(account).await.unwrap();
    assert_eq!(settled.reserved, Amount::new(0, 0));
    assert_eq!(settled.used, charged);
    let metrics = store.service_metrics(4).await.unwrap();
    assert_eq!(metrics.uncertain_operations, 0);
    assert_eq!(metrics.pending_settlement, 0);
}

#[tokio::test]
async fn cancellation_before_model_dispatch_allows_abort() {
    let (store, account, claim, operation) =
        cancellation_dispatch_fixture(OperationKind::Model).await;
    store.cancel(&claim.run, "requested").await.unwrap();
    assert_eq!(
        store.mark_sent(&claim, &operation.id, 3).await,
        Err(Error::Closed)
    );

    let result = store.abort_unsent(&claim, &operation.id, 4).await.unwrap();
    let ExternalResult::Failed { code, usage, .. } = result else {
        panic!("expected a cancellation failure, got {result:?}");
    };
    assert_eq!(code, "CANCELLED_BEFORE_SEND");
    assert_eq!(usage.amount().unwrap(), Amount::new(0, 0));
    assert_dispatch_settled(&store, &account, Amount::new(0, 0)).await;
}

#[tokio::test]
async fn cancellation_before_tool_dispatch_allows_abort() {
    let (store, account, claim, operation) =
        cancellation_dispatch_fixture(OperationKind::Tool).await;
    store.cancel(&claim.run, "requested").await.unwrap();
    assert_eq!(
        store.mark_sent(&claim, &operation.id, 3).await,
        Err(Error::Closed)
    );
    let result = store.abort_unsent(&claim, &operation.id, 4).await.unwrap();
    let ExternalResult::Failed { code, usage, .. } = result else {
        panic!("expected a cancellation failure, got {result:?}");
    };
    assert_eq!(code, "CANCELLED_BEFORE_SEND");
    assert_eq!(usage.amount().unwrap(), Amount::default());
    assert_dispatch_settled(&store, &account, Amount::new(0, 0)).await;
}

#[tokio::test]
async fn dispatch_before_cancellation_allows_recording_the_sent_result() {
    let (store, account, claim, operation) =
        cancellation_dispatch_fixture(OperationKind::Model).await;
    store.mark_sent(&claim, &operation.id, 3).await.unwrap();
    store.cancel(&claim.run, "requested").await.unwrap();

    let in_flight = store.service_metrics(3).await.unwrap();
    assert_eq!(in_flight.uncertain_operations, 1);
    assert_eq!(in_flight.eligible, 0);
    record_sent_operation(&store, &claim, &operation).await;
    assert_dispatch_settled(&store, &account, Amount::new(2, 2)).await;
}

use runtrell_testkit::{BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel};
use tokio::sync::Semaphore;

struct GatedModel {
    fake: FakeModel,
    entered: mpsc::UnboundedSender<RunHandle>,
    gate: Semaphore,
}

impl ModelPort for GatedModel {
    fn limits(&self) -> ModelLimits {
        self.fake.limits()
    }
    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        self.fake.input_upper_bound(request)
    }
    fn recovery(&self) -> Option<(String, u64)> {
        self.fake.recovery()
    }
    async fn invoke(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> Result<ExternalResult> {
        self.entered.send(context.claim.run.clone()).unwrap();
        self.gate.acquire().await.unwrap().forget();
        self.fake.invoke(context, request).await
    }
    async fn lookup(&self, context: &ToolContext, request: PreparedModelRequest) -> Result<Lookup> {
        self.fake.lookup(context, request).await
    }
}

struct WorkerQuotaPolicy;

impl Policy for WorkerQuotaPolicy {
    fn authorize(&self, _run: &RunRecord, _target: &str, _permission: &str) -> Result<()> {
        Ok(())
    }

    fn provider_quota_group(
        &self,
        _run: &RunRecord,
        _request: &DispatchRequest,
    ) -> Result<Option<String>> {
        Ok(Some("shared".into()))
    }
}

struct DriverHandler(
    Runtime<
        PgStore,
        GatedModel,
        BusinessTool,
        WorkerQuotaPolicy,
        TestClock,
        DecisionValidator,
        DecisionFinalizer,
    >,
    std::sync::atomic::AtomicUsize,
);

impl RunHandler for DriverHandler {
    async fn advance(
        &self,
        claim: Claim,
        _resources: WorkerResources,
        stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let run = self
            .0
            .drive_claimed(&claim, &|| *stop.borrow())
            .await
            .expect("drive registered Run through the fake model");
        if run.state == RunState::Waiting("capacity".into()) {
            return Ok(WorkerYield {
                reason: "fixture retry".into(),
                ready_at: self.0.clock.now() + 1,
            });
        }
        assert_eq!(run.state, RunState::Terminal(Terminal::Succeeded));
        Ok(WorkerYield {
            reason: "complete".into(),
            ready_at: 1,
        })
    }
}

#[tokio::test]
async fn one_worker_reaches_two_fake_model_calls_before_either_returns() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_models_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.provider_quota.insert("shared".into(), 2);
    let store = PgStore::initialize(pool.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    let handler_store = PgStore::connect(
        runtrell_postgres::pool_options()
            .max_connections(2)
            .connect(&url)
            .await
            .unwrap(),
        &schema,
        capacity,
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let mut runs = Vec::new();
    for key in ["one", "two"] {
        runs.push(
            store
                .start_service_in(
                    &mut tx,
                    RunSpec::new("t", key, account.clone(), "input"),
                    "source",
                    1,
                )
                .await
                .unwrap(),
        );
    }
    tx.commit().await.unwrap();
    let (entered, mut observed) = mpsc::unbounded_channel();
    let fake = FakeModel::scripted(vec![
        FakeModel::decision(
            serde_json::json!({"decision":"keep"})
        );
        2
    ]);
    let clock = TestClock::default();
    clock.set(1);
    let handler = Arc::new(DriverHandler(
        Runtime {
            store: Arc::new(handler_store),
            model: GatedModel {
                fake: fake.clone(),
                entered,
                gate: Semaphore::new(0),
            },
            tools: vec![],
            policy: WorkerQuotaPolicy,
            clock: clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        },
        Default::default(),
    ));
    let (stop, shutdown) = watch::channel(false);
    let worker = {
        let store = store.clone();
        let handler = handler.clone();
        tokio::spawn(async move {
            run_worker(
                store,
                "model-worker",
                WorkerLimits {
                    runs: NonZeroUsize::new(2).unwrap(),
                    memory_stages: NonZeroUsize::new(1).unwrap(),
                    memory_budget_bytes: NonZeroUsize::MIN,
                    poll: Duration::from_millis(10),
                    lease_ms: 1_000,
                    drain: Duration::from_secs(15),
                },
                Arc::new(clock),
                handler,
                &Notify::new(),
                shutdown,
            )
            .await
        })
    };
    let image_slot = SlotRequest {
        key: "external-image".into(),
        tenant: "other-tenant".into(),
        run: "image-run".into(),
        kind: OperationKind::Tool,
        provider_quota_group: Some("shared".into()),
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let first = observed.recv().await.unwrap();
        let second = observed.recv().await.unwrap();
        assert_ne!(first, second);
        assert!(runs.contains(&first) && runs.contains(&second));
        assert_eq!(store.slot_count(OperationKind::Model).await.unwrap(), 2);
        assert!(fake.requests.lock().unwrap().is_empty());
        assert_eq!(
            store.acquire(image_slot.clone()).await,
            Err(Error::Backpressure)
        );
        handler.0.model.gate.add_permits(2);
        while store.slot_count(OperationKind::Run).await.unwrap() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(fake.requests.lock().unwrap().len(), 2);
    store.acquire(image_slot.clone()).await.unwrap();
    store.release_slot(&image_slot.key).await.unwrap();
    for run in runs {
        let record = store.get(&run).await.unwrap();
        assert_eq!(record.completion.unwrap(), format!("completion:{}", run.id));
        let operations = store.list_operations(&run).await.unwrap();
        assert_eq!(operations.len(), 1);
        assert!(operations[0].settled);
    }
}

struct TimedHandler {
    store: PgStore,
}

impl RunHandler for TimedHandler {
    async fn advance(
        &self,
        claim: Claim,
        _resources: WorkerResources,
        _stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.store
            .terminate(&claim, Terminal::Cancelled("fixture finished".into()), 1)
            .await?;
        Ok(WorkerYield {
            reason: "done".into(),
            ready_at: 1,
        })
    }
}

async fn timed_batch(worker_count: usize) -> Duration {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(3)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_scaling_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut runs = Vec::new();
    for key in 0..8 {
        runs.push(
            store
                .start_service_in(
                    &mut tx,
                    RunSpec::new("t", &key.to_string(), account.clone(), "input"),
                    "s",
                    1,
                )
                .await
                .unwrap(),
        );
    }
    tx.commit().await.unwrap();
    let (stop, shutdown) = watch::channel(false);
    let mut controls = Vec::new();
    for _ in 0..worker_count {
        let pool = runtrell_postgres::pool_options()
            .max_connections(2)
            .connect(&url)
            .await
            .unwrap();
        controls.push(
            PgStore::connect(pool, &schema, Capacity::default())
                .await
                .unwrap(),
        );
    }
    let started = std::time::Instant::now();
    let mut workers = tokio::task::JoinSet::new();
    for (index, control) in controls.into_iter().enumerate() {
        let shutdown = shutdown.clone();
        let handler = Arc::new(TimedHandler {
            store: store.clone(),
        });
        workers.spawn(async move {
            let clock = TestClock::default();
            clock.set(1);
            run_worker(
                control,
                &format!("worker-{index}"),
                WorkerLimits {
                    runs: NonZeroUsize::new(1).unwrap(),
                    memory_stages: NonZeroUsize::new(1).unwrap(),
                    memory_budget_bytes: NonZeroUsize::MIN,
                    poll: Duration::from_millis(20),
                    lease_ms: 1_000,
                    drain: Duration::from_secs(15),
                },
                Arc::new(clock),
                handler,
                &Notify::new(),
                shutdown,
            )
            .await
        });
    }
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let mut remaining = 0;
            for run in &runs {
                if !matches!(store.get(run).await.unwrap().state, RunState::Terminal(_)) {
                    remaining += 1;
                }
            }
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let elapsed = started.elapsed();
    stop.send(true).unwrap();
    while let Some(worker) = workers.join_next().await {
        worker.unwrap().unwrap();
    }
    assert_eq!(store.service_metrics(1).await.unwrap().run_slots, 0);
    elapsed
}

#[tokio::test]
#[ignore = "timing comparison; run on an idle local PostgreSQL host"]
async fn two_workers_finish_the_same_batch_faster_when_run_slots_limit() {
    let one = timed_batch(1).await;
    let two = timed_batch(2).await;
    eprintln!("eight fixture Runs: one worker {one:?}, two workers {two:?}");
    assert!(two < one);
}

struct RunWriteDuringRenewal {
    pool: sqlx::PgPool,
    schema: String,
    finished: Notify,
}

impl RunHandler for RunWriteDuringRenewal {
    async fn advance(
        &self,
        claim: Claim,
        _resources: WorkerResources,
        _stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query(&format!(
            "SELECT id FROM {}.runs WHERE tenant=$1 AND id=$2 FOR UPDATE",
            self.schema
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // Observe the heartbeat waiting on this transaction before releasing its lock.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(pid)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                if blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the renewal heartbeat must wait on the handler's lock");
        tx.commit().await.unwrap();
        self.finished.notify_one();
        Ok(WorkerYield {
            reason: "paused".into(),
            ready_at: 10,
        })
    }
}

#[tokio::test]
async fn renewal_does_not_block_its_handler_from_releasing_a_run_lock() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_renewal_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    store
        .start_service_in(&mut tx, RunSpec::new("t", "key", account, "input"), "s", 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let handler = Arc::new(RunWriteDuringRenewal {
        pool,
        schema,
        finished: Notify::new(),
    });
    let (stop, shutdown) = watch::channel(false);
    let control = store.clone();
    let task_handler = handler.clone();
    let worker = tokio::spawn(async move {
        let clock = TestClock::default();
        clock.set(1);
        run_worker(
            control,
            "worker",
            WorkerLimits {
                runs: NonZeroUsize::new(1).unwrap(),
                memory_stages: NonZeroUsize::new(1).unwrap(),
                memory_budget_bytes: NonZeroUsize::MIN,
                poll: Duration::from_millis(20),
                lease_ms: 300,
                drain: Duration::from_secs(15),
            },
            Arc::new(clock),
            task_handler,
            &Notify::new(),
            shutdown,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(60), handler.finished.notified())
        .await
        .expect("handler must commit before the PostgreSQL lock timeout");
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 0);
}

#[tokio::test]
async fn child_progresses_when_parent_yields_the_only_run_slot() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_children_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.global.insert(OperationKind::Run, 1);
    let store = PgStore::initialize(pool.clone(), &schema, capacity)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "parent", account.clone(), "input");
    spec.deadline = Some(90);
    let parent = store.start_service_in(&mut tx, spec, "s", 1).await.unwrap();
    tx.commit().await.unwrap();
    let parent_claim = store.claim_next("worker", 1, 100).await.unwrap().unwrap();
    let child = store
        .admit_child(
            &parent_claim,
            "delegate",
            RunSpec::new("t", "child", account.clone(), "child input"),
            1,
        )
        .await
        .unwrap();
    assert!(store.claim_next("worker", 1, 100).await.unwrap().is_none());

    store
        .handoff(&parent_claim, "children", 3, 1)
        .await
        .unwrap();
    let child_claim = store.claim_next("worker", 2, 100).await.unwrap().unwrap();
    assert_eq!(child_claim.run, child);
    let effective = store.get(&child).await.unwrap().spec;
    assert_eq!(effective.account, account);
    assert_eq!(effective.deadline, Some(90));
    store
        .terminate(
            &child_claim,
            Terminal::Cancelled("fixture finished".into()),
            2,
        )
        .await
        .unwrap();
    store.handoff(&child_claim, "done", 2, 2).await.unwrap();
    assert_eq!(
        store
            .claim_next("worker", 3, 100)
            .await
            .unwrap()
            .unwrap()
            .run,
        parent
    );
}

type StartedClaim = (Claim, tokio::sync::oneshot::Receiver<()>);

struct PendingHandler(mpsc::UnboundedSender<StartedClaim>);

impl RunHandler for PendingHandler {
    async fn advance(
        &self,
        claim: Claim,
        _resources: WorkerResources,
        _stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        let (running, dropped) = tokio::sync::oneshot::channel();
        self.0.send((claim, dropped)).unwrap();
        std::future::pending::<()>().await;
        drop(running);
        unreachable!()
    }
}

async fn worker_storage_fixture(acquire_timeout: Duration) -> (PgStore, sqlx::PgPool, PgStore) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("worker_storage_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let control_pool = runtrell_postgres::pool_options()
        .max_connections(1)
        .acquire_timeout(acquire_timeout)
        .connect(&url)
        .await
        .unwrap();
    let control = PgStore::connect(control_pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    store
        .start_service_in(&mut tx, RunSpec::new("t", "key", account, "input"), "s", 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (control, control_pool, store)
}

fn worker_with_pending_handler(
    control: PgStore,
    clock: impl Clock + 'static,
) -> (
    tokio::task::JoinHandle<Result<()>>,
    watch::Sender<bool>,
    mpsc::UnboundedReceiver<StartedClaim>,
) {
    let (stop, shutdown) = watch::channel(false);
    let (started, claims) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        run_worker(
            control,
            "worker",
            WorkerLimits {
                runs: NonZeroUsize::new(1).unwrap(),
                memory_stages: NonZeroUsize::new(1).unwrap(),
                memory_budget_bytes: NonZeroUsize::MIN,
                poll: Duration::from_millis(20),
                lease_ms: 300,
                drain: Duration::from_secs(1),
            },
            Arc::new(clock),
            Arc::new(PendingHandler(started)),
            &Notify::new(),
            shutdown,
        )
        .await
    });
    (task, stop, claims)
}

struct ObservedWorkerClock {
    clock: TestClock,
    reads: mpsc::UnboundedSender<u64>,
}

impl Clock for ObservedWorkerClock {
    fn now(&self) -> u64 {
        let now = self.clock.now();
        let _ = self.reads.send(now);
        now
    }

    async fn wait_until(&self, deadline: u64) {
        self.clock.wait_until(deadline).await;
    }
}

#[tokio::test]
async fn worker_retries_transient_claim_and_renewal_until_confirmed_expiry() {
    let (control, pool, store) = worker_storage_fixture(Duration::from_secs(1)).await;
    let clock = TestClock::default();
    clock.set(1);
    let connection = pool.acquire().await.unwrap();
    let (reads, mut attempts) = mpsc::unbounded_channel();
    let (worker, stop, mut claims) = worker_with_pending_handler(
        control,
        ObservedWorkerClock {
            clock: clock.clone(),
            reads,
        },
    );
    let watchdog = Duration::from_secs(60);
    // The claim loop reads the clock again only after its first acquire fails.
    for _ in 0..2 {
        assert_eq!(
            tokio::time::timeout(watchdog, attempts.recv())
                .await
                .unwrap(),
            Some(1)
        );
    }
    drop(connection);
    let (claim, mut dropped) = tokio::time::timeout(watchdog, claims.recv())
        .await
        .unwrap()
        .unwrap();
    let connection = pool.acquire().await.unwrap();
    clock.set(150);
    // The renewal loop reads the fixed clock again after a failed heartbeat.
    // Ignore reads made before the logical time advanced.
    tokio::time::timeout(watchdog, async {
        for _ in 0..2 {
            while attempts.recv().await.expect("worker clock is live") != 150 {}
        }
    })
    .await
    .expect("renewal must retry while the control connection remains held");
    drop(connection);
    let renewed = tokio::time::timeout(watchdog, async {
        loop {
            let owner = store.get(&claim.run).await.unwrap().owner.unwrap();
            if owner.lease_until > claim.lease_until {
                break owner;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("renewal must recover without restarting the handler");
    assert_eq!(renewed.generation, claim.generation);
    assert!(matches!(
        claims.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    let connection = pool.acquire().await.unwrap();
    // Crossing the old expiry must leave the handler alive under its renewed
    // lease, even when another heartbeat cannot acquire a connection.
    clock.set(claim.lease_until);
    tokio::time::timeout(watchdog, async {
        while attempts.recv().await.expect("worker clock is live") != claim.lease_until {}
    })
    .await
    .expect("worker must still advance under its renewed lease");
    assert!(matches!(
        dropped.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    clock.set(renewed.lease_until);
    assert!(
        tokio::time::timeout(watchdog, dropped)
            .await
            .expect("expiry must drop the handler even while storage is unavailable")
            .is_err()
    );
    let replacement = store
        .claim_next("replacement", renewed.lease_until, 300)
        .await
        .unwrap()
        .expect("expired ownership must be recoverable by a different worker");
    assert!(replacement.generation > claim.generation);
    stop.send(true).unwrap();
    drop(connection);
    tokio::time::timeout(watchdog, worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn worker_releases_unsent_reservation_when_its_lease_expires() {
    for recorded in [false, true] {
        let (control, pool, store) = worker_storage_fixture(Duration::from_secs(1)).await;
        let clock = TestClock::default();
        clock.set(1);
        let (worker, stop, mut claims) = worker_with_pending_handler(control, clock.clone());
        let (claim, dropped) = tokio::time::timeout(Duration::from_secs(3), claims.recv())
            .await
            .unwrap()
            .unwrap();
        let account = store.get(&claim.run).await.unwrap().spec.account;
        let request = DispatchRequest::new(
            "waiting",
            OperationKind::Model,
            "model",
            serde_json::json!({}),
            Amount::new(100, 100),
        );
        let op = store.begin(&claim, request.clone(), 1).await.unwrap();
        if recorded {
            store
                .mark_pending_send(&claim, &op.id, None, 1, None)
                .await
                .unwrap();
        }
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            request.reserve
        );

        // Keep the expired worker from settling through its single control connection.
        let connection = pool.acquire().await.unwrap();
        stop.send(true).unwrap();
        clock.set(claim.lease_until);
        assert!(
            tokio::time::timeout(Duration::from_secs(3), dropped)
                .await
                .unwrap()
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            request.reserve
        );
        drop(connection);

        // Takeover settles before-body reservations in the claim transaction.
        let replacement = store
            .claim_next("replacement", clock.now(), 300)
            .await
            .unwrap()
            .expect("the expired run must be available to a different worker");
        assert_eq!(replacement.run, claim.run);
        assert_eq!(replacement.generation, claim.generation + 1);

        let op = store
            .operation(&claim.run, "waiting")
            .await
            .unwrap()
            .unwrap();
        assert!(op.settled);
        assert_eq!(op.send_count, u32::from(recorded));
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::default()
        );
        let next = store
            .start(RunSpec::new("t", "after-worker-expiry", account, "input"))
            .await
            .unwrap();
        let next = store
            .claim(&next, "second", clock.now(), 1000)
            .await
            .unwrap();
        store.begin(&next, request, clock.now()).await.unwrap();
    }
}

#[tokio::test]
async fn worker_stops_on_permanent_claim_and_renewal_errors() {
    for close_after_claim in [false, true] {
        let (control, pool, _store) = worker_storage_fixture(Duration::from_secs(1)).await;
        let clock = TestClock::default();
        clock.set(1);
        if !close_after_claim {
            pool.close().await;
        }
        let (worker, _stop, mut claims) = worker_with_pending_handler(control, clock);
        if close_after_claim {
            assert!(
                tokio::time::timeout(Duration::from_secs(3), claims.recv())
                    .await
                    .unwrap()
                    .is_some()
            );
            pool.close().await;
        }
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), worker)
                .await
                .expect("permanent storage failure must stop the worker")
                .unwrap(),
            Err(Error::Storage)
        );
    }
}

#[tokio::test]
async fn regression_capacity_wait_ends_at_recovery_deadline() {
    verify_capacity_wait(
        CapacityRecovery::Proof {
            until: 12,
            expiry: 50,
        },
        None,
    )
    .await;
}

#[tokio::test]
async fn capacity_wait_ends_at_coincident_proof_and_recovery_deadlines() {
    verify_capacity_wait(
        CapacityRecovery::Proof {
            until: 12,
            expiry: 12,
        },
        None,
    )
    .await;
}

#[tokio::test]
async fn capacity_wait_is_eligible_only_when_matching_permits_are_free() {
    verify_capacity_wait(CapacityRecovery::None, None).await;
}

#[tokio::test]
async fn capacity_wait_does_not_wake_at_a_lookup_only_deadline() {
    verify_capacity_wait(CapacityRecovery::Lookup(12), None).await;
}

#[tokio::test]
async fn capacity_wait_ends_at_replay_deadline_without_a_saved_proof() {
    verify_capacity_wait(CapacityRecovery::Replay(12), None).await;
}

#[tokio::test]
async fn capacity_wait_ends_at_the_existing_resource_expiry() {
    verify_capacity_wait(CapacityRecovery::None, Some(12)).await;
    verify_capacity_wait(
        CapacityRecovery::Proof {
            until: 16,
            expiry: 50,
        },
        Some(12),
    )
    .await;
    verify_capacity_wait(
        CapacityRecovery::Proof {
            until: 12,
            expiry: 50,
        },
        Some(16),
    )
    .await;
}

#[tokio::test]
async fn capacity_wait_refuses_send_slot_acquisition_at_the_preparation_deadline() {
    let kind = OperationKind::Model;
    let (store, _, claim, initial) = cancellation_dispatch_fixture(kind).await;
    store.abort_unsent(&claim, &initial.id, 2).await.unwrap();
    let mut attempts = Vec::new();
    for (key, timeout) in [("host-limit", None), ("attempt-timeout", Some(10))] {
        let mut request = initial.request.clone();
        request.key = key.into();
        request.timeout = timeout;
        request.scope = Some(key.into());
        request.recovery_until = Some(100);
        let attempt = store.begin(&claim, request, 2).await.unwrap();
        store.mark_sent(&claim, &attempt.id, 2).await.unwrap();
        store
            .observe_result(
                &claim,
                &attempt.id,
                ExternalResult::ambiguous(
                    AmbiguityEvidence::DispatchRecorded,
                    AmbiguityReason::RecoveryUnconfirmed,
                ),
                2,
            )
            .await
            .unwrap();
        store
            .proven_unsent(&claim, &attempt.id, key, 2)
            .await
            .unwrap();
        attempts.push(attempt.id);
    }
    for n in 0..Capacity::default().global[&kind] {
        store
            .acquire(SlotRequest {
                key: format!("blocker-{n}"),
                tenant: "another-tenant".into(),
                run: "another-run".into(),
                kind,
                provider_quota_group: None,
            })
            .await
            .unwrap();
    }
    for (id, limit, code) in [
        (
            &attempts[0],
            Some((12, "host preparation deadline".into())),
            "host preparation deadline",
        ),
        (&attempts[1], None, "dispatch preparation deadline"),
        (
            &attempts[1],
            Some((13, "host preparation deadline".into())),
            "dispatch preparation deadline",
        ),
    ] {
        assert_eq!(
            store
                .mark_pending_send(&claim, id, None, 11, limit.clone())
                .await,
            Err(Error::Backpressure)
        );
        assert_eq!(
            store.mark_pending_send(&claim, id, None, 12, limit).await,
            Err(Error::Invalid(code.into()))
        );
    }
}

enum CapacityRecovery {
    None,
    Lookup(u64),
    Proof { until: u64, expiry: u64 },
    Replay(u64),
}

async fn verify_capacity_wait(recovery: CapacityRecovery, previous_expiry: Option<u64>) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("capacity_wait_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.provider_quota.insert("shared".into(), 1);
    capacity.provider_quota.insert("unrelated".into(), 1);
    let store = PgStore::initialize(pool.clone(), &schema, capacity)
        .await
        .unwrap();
    let blocker = SlotRequest {
        key: "blocker".into(),
        tenant: "another-tenant".into(),
        run: "another-run".into(),
        kind: OperationKind::Model,
        provider_quota_group: Some("shared".into()),
    };
    let unrelated = SlotRequest {
        key: "unrelated".into(),
        provider_quota_group: Some("unrelated".into()),
        ..blocker.clone()
    };
    store.acquire(unrelated.clone()).await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start_service_in(
            &mut tx,
            RunSpec::new("t", "waiting", account.clone(), "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    let mut deadline_spec = RunSpec::new("t", "deadline", account.clone(), "input");
    deadline_spec.deadline = Some(9);
    let expiring = store
        .start_service_in(&mut tx, deadline_spec, "source", 2)
        .await
        .unwrap();
    let cancelled = store
        .start_service_in(
            &mut tx,
            RunSpec::new("t", "cancelled", account, "input"),
            "source",
            2,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let claim = store.claim_next("worker", 1, 100).await.unwrap().unwrap();
    let model = DispatchRequest::new(
        "model",
        OperationKind::Model,
        "fake",
        serde_json::json!({}),
        Amount::new(1, 1),
    );
    let mut dispatch = if let Some(previous_expiry) = previous_expiry {
        let create = DispatchRequest::new(
            "create",
            OperationKind::Tool,
            "fixture",
            serde_json::json!({}),
            Amount::new(1, 1),
        );
        let source = store.begin(&claim, create, 1).await.unwrap();
        store.mark_sent(&claim, &source.id, 1).await.unwrap();
        store
            .record(
                &claim,
                &source.id,
                ExternalResult::Applied {
                    output: serde_json::json!({}),
                    usage: Usage {
                        resource_expires_at_ms: Some(previous_expiry),
                        ..Usage::measured(0, 0, 1)
                    },
                    external_id: Some("resource".into()),
                    physical_evidence: None,
                },
                1,
            )
            .await
            .unwrap();
        DispatchRequest::extend_resource(
            &source,
            "resource",
            previous_expiry,
            30,
            serde_json::json!({}),
            Amount::new(1, 1),
        )
    } else {
        model.clone()
    };
    dispatch.provider_quota_group = Some("shared".into());
    let recovery_deadline = match recovery {
        CapacityRecovery::None => None,
        CapacityRecovery::Lookup(until) => {
            dispatch.recovery_until = Some(until);
            None
        }
        CapacityRecovery::Proof { until, expiry } => {
            dispatch.recovery_until = Some(until);
            dispatch.recovery_proof = Some(RecoveryProof {
                generation: "fixture".into(),
                bytes: vec![1],
                expires_at: expiry,
            });
            Some(until)
        }
        CapacityRecovery::Replay(until) => {
            dispatch.recovery_until = Some(until);
            dispatch.scope = Some("replay".into());
            let attempt = store.begin(&claim, dispatch.clone(), 1).await.unwrap();
            store.mark_sent(&claim, &attempt.id, 1).await.unwrap();
            store
                .proven_unsent(&claim, &attempt.id, "replay", 1)
                .await
                .unwrap();
            store
                .abort_unsent_at_limit(&claim, &attempt.id, 1, CloseReason::NoSendSlot)
                .await
                .unwrap();
            Some(until)
        }
    };
    store.acquire(blocker.clone()).await.unwrap();
    assert_eq!(
        store.begin(&claim, dispatch.clone(), 1).await.unwrap_err(),
        Error::Backpressure
    );
    store.wait(&claim, "capacity", 1).await.unwrap();
    store.handoff(&claim, "capacity", 10, 1).await.unwrap();
    let mut parked_dispatch = model;
    parked_dispatch.provider_quota_group = Some("shared".into());
    for expected in [&expiring, &cancelled] {
        let parked = store.claim_next("worker", 2, 100).await.unwrap().unwrap();
        assert_eq!(&parked.run, expected);
        assert_eq!(
            store
                .begin(&parked, parked_dispatch.clone(), 2)
                .await
                .unwrap_err(),
            Error::Backpressure
        );
        store.wait(&parked, "capacity", 2).await.unwrap();
        store.handoff(&parked, "capacity", 10, 2).await.unwrap();
    }
    store
        .cancel(&cancelled, "fixture cancellation")
        .await
        .unwrap();
    assert!(store.claim_next("worker", 8, 100).await.unwrap().is_none());
    let expired = store.claim_next("worker", 9, 100).await.unwrap().unwrap();
    assert_eq!(expired.run, expiring);
    assert_eq!(
        store
            .begin(&expired, dispatch.clone(), 9)
            .await
            .unwrap_err(),
        Error::Deadline
    );
    store
        .terminate(&expired, Terminal::DeadlineReached, 9)
        .await
        .unwrap();
    store.handoff(&expired, "deadline", 9, 9).await.unwrap();
    store.release_slot(&unrelated.key).await.unwrap();
    assert!(
        store.claim_next("worker", 11, 100).await.unwrap().is_none(),
        "an unrelated release and elapsed retry time must not re-drive the run"
    );
    let deadline = previous_expiry.into_iter().chain(recovery_deadline).min();
    let wake_at = deadline.or(dispatch.recovery_until).unwrap_or(11);
    if deadline.is_none() {
        assert!(
            store
                .claim_next("worker", wake_at, 100)
                .await
                .unwrap()
                .is_none()
        );
        store.release_slot(&blocker.key).await.unwrap();
    }
    let resumed = store
        .claim_next("worker", wake_at, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.run, run);
    assert!(resumed.generation > claim.generation);
    let result = store.begin(&resumed, dispatch, wake_at).await;
    if previous_expiry == Some(wake_at) {
        assert_eq!(result, Err(Error::Deadline));
    } else if recovery_deadline.is_some() {
        let code = if matches!(recovery, CapacityRecovery::Proof { expiry, .. } if wake_at == expiry)
        {
            "recovery proof bounds/expiry"
        } else {
            "RECOVERY_PROOF_EXPIRED"
        };
        assert_eq!(result, Err(Error::Invalid(code.into())));
    } else {
        result.unwrap();
        return;
    }
    store
        .handoff(&resumed, "expired", wake_at + 1, wake_at)
        .await
        .unwrap();
    assert!(
        store
            .claim_next("worker", wake_at, 100)
            .await
            .unwrap()
            .is_none()
    );
}

struct CapacityWorkerFixture {
    store: PgStore,
    pool: sqlx::PgPool,
    schema: String,
    handler: Arc<DriverHandler>,
    clock: TestClock,
    observed: mpsc::UnboundedReceiver<RunHandle>,
    capacity: Capacity,
    runs: Vec<RunHandle>,
}

async fn capacity_worker_fixture(count: usize, quota: usize) -> CapacityWorkerFixture {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(12)
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("capacity_worker_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.provider_quota.insert("shared".into(), quota);
    capacity.global.insert(OperationKind::Run, count);
    capacity.tenant.insert(OperationKind::Run, count);
    capacity.tenant_queue = count;
    capacity.service_principal_queue = count;
    capacity.service_source_runs = count;
    capacity.service_principal_runs = count;
    let store = PgStore::initialize(pool.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut runs = Vec::new();
    for n in 0..count {
        let account = store
            .create_account_in(&mut tx, "t", Amount::new(1000, 1000), None)
            .await
            .unwrap();
        runs.push(
            store
                .start_service_in(
                    &mut tx,
                    RunSpec::new("t", &format!("run-{n}"), account, "input"),
                    "source",
                    1,
                )
                .await
                .unwrap(),
        );
    }
    // Keep a second tenant's quota holder active until the test releases it.
    if count == 1 {
        store
            .acquire(SlotRequest {
                key: "blocker".into(),
                tenant: "other".into(),
                run: "other-run".into(),
                kind: OperationKind::Tool,
                provider_quota_group: Some("shared".into()),
            })
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let (entered, observed) = mpsc::unbounded_channel();
    let clock = TestClock::default();
    clock.set(1);
    let handler = Arc::new(DriverHandler(
        Runtime {
            store: Arc::new(store.clone()),
            model: GatedModel {
                fake: FakeModel::scripted(vec![
                    FakeModel::decision(
                        serde_json::json!({"decision":"keep"})
                    );
                    count
                ]),
                entered,
                gate: Semaphore::new(0),
            },
            tools: vec![],
            policy: WorkerQuotaPolicy,
            clock: clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        },
        Default::default(),
    ));
    CapacityWorkerFixture {
        store,
        pool,
        schema,
        handler,
        clock,
        observed,
        capacity,
        runs,
    }
}

impl CapacityWorkerFixture {
    fn start_worker(
        &self,
        control: PgStore,
        poll: Duration,
    ) -> (watch::Sender<bool>, tokio::task::JoinHandle<Result<()>>) {
        let (stop, shutdown) = watch::channel(false);
        let handler = self.handler.clone();
        let clock = self.clock.clone();
        let count = self.runs.len();
        let task = tokio::spawn(async move {
            run_worker(
                control,
                "capacity-worker",
                WorkerLimits {
                    runs: NonZeroUsize::new(count).unwrap(),
                    memory_stages: NonZeroUsize::MIN,
                    memory_budget_bytes: NonZeroUsize::MIN,
                    poll,
                    lease_ms: 60_000,
                    drain: Duration::from_secs(5),
                },
                Arc::new(clock),
                handler,
                &Notify::new(),
                shutdown,
            )
            .await
        });
        (stop, task)
    }
}

#[tokio::test]
async fn matching_release_wakes_worker_before_periodic_rescan() {
    verify_capacity_wake(true).await;
}

#[tokio::test]
async fn periodic_rescan_recovers_a_missing_capacity_notification() {
    verify_capacity_wake(false).await;
}

async fn verify_capacity_wake(notify: bool) {
    const WATCHDOG: Duration = Duration::from_secs(60);
    let poll = if notify {
        WATCHDOG * 2
    } else {
        Duration::from_secs(10)
    };
    let mut fixture = capacity_worker_fixture(1, 1).await;
    let run = &fixture.runs[0];
    let claim = fixture
        .store
        .claim_next("park", 1, 60_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&claim.run, run);
    let (_stop, shutdown) = watch::channel(false);
    let yielded = fixture
        .handler
        .advance(
            claim.clone(),
            WorkerResources::new(NonZeroUsize::MIN, NonZeroUsize::MIN).unwrap(),
            shutdown,
        )
        .await
        .unwrap();
    fixture
        .store
        .handoff(&claim, &yielded.reason, yielded.ready_at, 1)
        .await
        .unwrap();
    assert_eq!(fixture.store.service_metrics(1).await.unwrap().delayed, 1);

    // Only the worker uses this control pool after setup. While the Run is
    // parked, each completed scan returns its sole connection here. LISTEN
    // has its own connection and requests one extra scan on subscription.
    let (scanned, mut scans) = mpsc::unbounded_channel();
    let control_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_release(move |_, _| {
            let _ = scanned.send(());
            Box::pin(async { Ok(true) })
        })
        .connect_with((*fixture.pool.connect_options()).clone())
        .await
        .unwrap();
    let control = PgStore::connect(
        control_pool.clone(),
        &fixture.schema,
        fixture.capacity.clone(),
    )
    .await
    .unwrap();
    // Clear releases from connection setup and schema verification.
    let connection = control_pool.acquire().await.unwrap();
    while scans.try_recv().is_ok() {}
    drop(connection);
    tokio::time::timeout(WATCHDOG, scans.recv())
        .await
        .unwrap()
        .unwrap();

    let started = tokio::time::Instant::now();
    let (stop, worker) = fixture.start_worker(control, poll);
    tokio::time::timeout_at(started + WATCHDOG, async {
        scans.recv().await.unwrap();
        scans.recv().await.unwrap();
    })
    .await
    .expect("initial and post-LISTEN scans must finish before the first periodic rescan");
    assert_eq!(
        fixture.handler.1.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    if notify {
        fixture.store.release_slot("blocker").await.unwrap();
    } else {
        // Simulate a committed release whose wake notification was lost.
        let mut tx = fixture.pool.begin().await.unwrap();
        sqlx::query(&format!(
            "DELETE FROM {}.slots WHERE key='blocker'",
            fixture.schema,
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(&format!(
            "UPDATE {}.capacity_slots SET holder=NULL WHERE holder='slot:blocker'",
            fixture.schema,
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let deadline = if notify {
        started + poll
    } else {
        tokio::time::Instant::now() + poll + WATCHDOG
    };
    let ready = tokio::time::timeout_at(deadline, fixture.observed.recv())
        .await
        .expect("capacity release must wake the worker by notification or rescan");
    assert_eq!(ready.as_ref(), Some(run));
    fixture.handler.0.model.gate.add_permits(1);
    tokio::time::timeout(WATCHDOG, async {
        while fixture.store.get(run).await.unwrap().state != RunState::Terminal(Terminal::Succeeded)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "64-run PostgreSQL worker load fixture"]
async fn slow_model_load_does_not_repeatedly_restore_capacity_waiters() {
    const RUNS: usize = 64;
    const QUOTA: usize = 4;
    let mut fixture = capacity_worker_fixture(RUNS, QUOTA).await;
    let (scanned, mut scans) = mpsc::channel(1);
    let control = PgStore::connect(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_release(move |_, _| {
                let _ = scanned.try_send(());
                Box::pin(async { Ok(true) })
            })
            .connect_with((*fixture.pool.connect_options()).clone())
            .await
            .unwrap(),
        &fixture.schema,
        fixture.capacity.clone(),
    )
    .await
    .unwrap();
    let (stop, worker) = fixture.start_worker(control, Duration::from_millis(25));
    let start = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(60), async {
        for batch in 0..RUNS.div_ceil(QUOTA) {
            fixture.clock.set((batch + 2) as u64);
            for _ in 0..QUOTA.min(RUNS - batch * QUOTA) {
                fixture.observed.recv().await.unwrap();
            }
            // Observe completed control transactions while all sends are held.
            while scans.try_recv().is_ok() {}
            for _ in 0..3 {
                scans.recv().await.unwrap();
            }
            fixture.handler.0.model.gate.add_permits(QUOTA);
        }
        for run in &fixture.runs {
            while fixture.store.get(run).await.unwrap().state
                != RunState::Terminal(Terminal::Succeeded)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let drives = fixture.handler.1.load(std::sync::atomic::Ordering::Relaxed);
    eprintln!(
        "worker load: {RUNS} completions, {drives} drives, {} re-drives, {:.2?} elapsed",
        drives.saturating_sub(RUNS),
        start.elapsed()
    );
    assert!(drives <= 2 * RUNS, "{drives} drives for {RUNS} runs");
}

#[tokio::test]
async fn existing_service_lanes_apply_lower_limits_and_drain_claims() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    for source_limit in [true, false] {
        let schema = format!("resize_service_{}", uuid::Uuid::new_v4().simple());
        let capacity = |limit| {
            let mut capacity = Capacity::default();
            if source_limit {
                capacity.service_source_runs = limit;
            } else {
                capacity.service_principal_runs = limit;
            }
            capacity
        };
        let store = PgStore::initialize(pool.clone(), &schema, capacity(3))
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let account = store
            .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        for index in 0..4 {
            let key = index.to_string();
            let (source, principal) = if source_limit {
                ("source", key.as_str())
            } else {
                (key.as_str(), "principal")
            };
            let mut spec = RunSpec::new("tenant", &key, account.clone(), "input");
            spec.principal = principal.into();
            store
                .start_service_in(&mut tx, spec, source, 1)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();

        let first = store.claim_next("one", 1, 100).await.unwrap().unwrap();
        let second = store.claim_next("two", 1, 100).await.unwrap().unwrap();
        let third = store.claim_next("three", 1, 100).await.unwrap().unwrap();
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(1))
            .await
            .unwrap();
        assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 3);
        for claim in [first, second, third] {
            assert!(store.claim_next("four", 2, 100).await.unwrap().is_none());
            store.handoff(&claim, "paused", 50, 2).await.unwrap();
        }
        assert!(store.claim_next("four", 2, 100).await.unwrap().is_some());
        assert!(store.claim_next("five", 50, 100).await.unwrap().is_none());
        drop(store);

        let store = PgStore::initialize(pool.clone(), &schema, capacity(3))
            .await
            .unwrap();
        assert!(store.claim_next("five", 50, 100).await.unwrap().is_some());
        assert!(store.claim_next("six", 50, 100).await.unwrap().is_some());
        assert!(store.claim_next("seven", 50, 100).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn parked_run_retries_after_quota_is_raised() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("resize_parked_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity::default();
    capacity.provider_quota.insert("shared".into(), 1);
    let store = PgStore::initialize(pool.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    store
        .acquire(SlotRequest {
            key: "blocker".into(),
            tenant: "another-tenant".into(),
            run: "another-run".into(),
            kind: OperationKind::Model,
            provider_quota_group: Some("shared".into()),
        })
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start_service_in(
            &mut tx,
            RunSpec::new("tenant", "waiting", account, "input"),
            "source",
            1,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let claim = store.claim_next("worker", 1, 100).await.unwrap().unwrap();
    let mut dispatch = DispatchRequest::new(
        "model",
        OperationKind::Model,
        "fake",
        serde_json::json!({}),
        Amount::new(1, 1),
    );
    dispatch.provider_quota_group = Some("shared".into());
    assert_eq!(
        store.begin(&claim, dispatch.clone(), 1).await.unwrap_err(),
        Error::Backpressure
    );
    store.wait(&claim, "capacity", 1).await.unwrap();
    store.handoff(&claim, "capacity", 50, 1).await.unwrap();
    assert!(store.claim_next("worker", 2, 100).await.unwrap().is_none());
    drop(store);

    capacity.provider_quota.insert("shared".into(), 2);
    let store = PgStore::initialize(pool, &schema, capacity).await.unwrap();
    let resumed = store.claim_next("worker", 2, 100).await.unwrap().unwrap();
    assert_eq!(resumed.run, run);
    store.begin(&resumed, dispatch, 2).await.unwrap();
    assert_eq!(store.slot_count(OperationKind::Model).await.unwrap(), 2);
}

#[cfg(target_os = "linux")]
#[path = "service_queue/benchmark.rs"]
mod benchmark;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_handler_poll_prevents_lease_renewal() {
    struct BlockingHandler {
        started: mpsc::UnboundedSender<Claim>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl RunHandler for BlockingHandler {
        async fn advance(
            &self,
            claim: Claim,
            _: WorkerResources,
            _: watch::Receiver<bool>,
        ) -> Result<WorkerYield> {
            self.started.send(claim).unwrap();
            let _ = self.release.lock().unwrap().recv();
            std::future::pending().await
        }
    }

    let watchdog = Duration::from_secs(60);
    let (control, _, observer) = worker_storage_fixture(watchdog).await;
    let clock = TestClock::default();
    clock.set(1);
    let (started, mut claims) = mpsc::unbounded_channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let (stop, shutdown) = watch::channel(false);
    let worker_clock = Arc::new(clock.clone());
    let worker = tokio::spawn(async move {
        run_worker(
            control,
            "blocked",
            WorkerLimits {
                runs: NonZeroUsize::MIN,
                memory_stages: NonZeroUsize::MIN,
                memory_budget_bytes: NonZeroUsize::MIN,
                poll: Duration::from_millis(20),
                lease_ms: 300,
                drain: Duration::from_secs(1),
            },
            worker_clock,
            Arc::new(BlockingHandler {
                started,
                release: std::sync::Mutex::new(blocked),
            }),
            &Notify::new(),
            shutdown,
        )
        .await
    });
    let claim = tokio::time::timeout(watchdog, claims.recv())
        .await
        .unwrap()
        .unwrap();
    // Start a responsive handler after the blocked handler has entered its
    // poll. A committed heartbeat for that later claim witnesses expiry of
    // the earlier heartbeat interval, regardless of executor load.
    let reference_clock = TestClock::default();
    reference_clock.set(1);
    let (reference_control, _, reference_store) = worker_storage_fixture(watchdog).await;
    let (reference, reference_stop, mut reference_claims) =
        worker_with_pending_handler(reference_control, reference_clock.clone());
    let (reference_claim, reference_dropped) =
        tokio::time::timeout(watchdog, reference_claims.recv())
            .await
            .unwrap()
            .unwrap();
    clock.set(150);
    reference_clock.set(150);
    let renewed = tokio::time::timeout(watchdog, async {
        loop {
            let owner = reference_store
                .get(&reference_claim.run)
                .await
                .unwrap()
                .owner
                .unwrap();
            if owner.lease_until > reference_claim.lease_until {
                break owner;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the responsive worker must commit a heartbeat");

    assert_eq!(
        observer.get(&claim.run).await.unwrap().owner,
        Some(claim.clone())
    );
    clock.set(claim.lease_until);
    let replacement = observer
        .claim_next("replacement", clock.now(), 300)
        .await
        .unwrap()
        .unwrap();
    assert!(replacement.generation > claim.generation);
    stop.send(true).unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(watchdog, worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    reference_stop.send(true).unwrap();
    // The reference worker kept a fixed time during the takeover, so any
    // subsequent heartbeat confirmed the same expiry.
    reference_clock.set(renewed.lease_until);
    assert!(
        tokio::time::timeout(watchdog, reference_dropped)
            .await
            .unwrap()
            .is_err()
    );
    tokio::time::timeout(watchdog, reference)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn unreadable_unstarted_service_run_releases_its_queue_place() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("invalid_service_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("tenant", "unreadable", account, "input");
    spec.transcript = TranscriptPolicy::PurgeOnFailure;
    let run = store
        .start_service_in(&mut tx, spec, "source", 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.queue_len().await.unwrap(), 1);
    sqlx::query(&format!(
        "UPDATE {schema}.runs SET request_spec=jsonb_set(request_spec, '{{input}}', 'false')
         WHERE (tenant,id)=($1,$2)"
    ))
    .bind(&run.tenant)
    .bind(&run.id)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {schema}.block_purge() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE check_violation; END $$;
         CREATE TRIGGER block_purge BEFORE UPDATE ON {schema}.runs
         FOR EACH ROW WHEN (NEW.transcript_purge IS NOT NULL)
         EXECUTE FUNCTION {schema}.block_purge();"
    ))
    .execute(&pool)
    .await
    .unwrap();
    for now in [2, 3, 4] {
        assert!(store.claim_next("worker", now, 10).await.unwrap().is_none());
        let (state, spec, request, purged): (serde_json::Value, String, String, bool) = sqlx::query_as(&format!(
            "SELECT state, spec->>'input', request_spec->>'input', transcript_purge IS NOT NULL FROM {schema}.runs WHERE (tenant,id)=($1,$2)"
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            state,
            serde_json::json!({"Terminal":{"Failed":"invalid_stored_specification"}})
        );
        assert_eq!(store.queue_len().await.unwrap(), 0);
        assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 0);
        if now == 2 {
            assert!(!purged);
            sqlx::query(&format!("DROP TRIGGER block_purge ON {schema}.runs"))
                .execute(&pool)
                .await
                .unwrap();
        } else {
            assert_eq!(spec, "");
            assert_eq!(request, "");
            assert!(purged);
        }
    }
}

#[tokio::test]
async fn unreadable_started_run_releases_capacity_only_with_settled_effects() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    for settled in [true, false] {
        let schema = format!("invalid_started_{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let account = store
            .create_account_in(&mut tx, "tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("tenant", "unreadable", account, "input");
        spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        let run = store
            .start_service_in(&mut tx, spec, "source", 1)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let claim = store.claim_next("first", 1, 100).await.unwrap().unwrap();
        let request = DispatchRequest::new(
            "effect",
            OperationKind::Tool,
            "fixture",
            serde_json::json!({}),
            Amount::new(10, 10),
        );
        let operation = store.begin(&claim, request, 2).await.unwrap();
        store.mark_sent(&claim, &operation.id, 3).await.unwrap();
        if settled {
            record_sent_operation(&store, &claim, &operation).await;
        }
        sqlx::query(&format!(
            "UPDATE {schema}.runs SET request_spec=jsonb_set(request_spec, '{{input}}', 'false')
             WHERE (tenant,id)=($1,$2)"
        ))
        .bind(&run.tenant)
        .bind(&run.id)
        .execute(&pool)
        .await
        .unwrap();
        for now in [claim.lease_until, claim.lease_until + 1] {
            assert!(store.claim_next("next", now, 10).await.unwrap().is_none());
            let terminal: bool = sqlx::query_scalar(&format!(
                "SELECT state ? 'Terminal' FROM {schema}.runs WHERE (tenant,id)=($1,$2)"
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(terminal, settled);
            assert_eq!(
                store.slot_count(OperationKind::Run).await.unwrap(),
                usize::from(!settled)
            );
            let (persisted, body): (bool, serde_json::Value) = sqlx::query_as(&format!(
                "SELECT settled, request->'input' FROM {schema}.attempts WHERE id=$1"
            ))
            .bind(&operation.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(persisted, settled);
            assert_eq!(body.is_null(), settled);
        }
    }
}
