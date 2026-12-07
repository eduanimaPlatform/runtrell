// SPDX-License-Identifier: Apache-2.0
use runtrell::*;
use runtrell_postgres::PgStore;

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

use runtrell_postgres::{RunHandler, WorkerLimits, WorkerResources, WorkerYield, run_worker};
use runtrell_testkit::TestClock;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tokio::sync::{Notify, mpsc, watch};

struct StopHandler {
    started: mpsc::UnboundedSender<RunHandle>,
    entered_memory_stage: mpsc::UnboundedSender<RunHandle>,
    release_memory_stage: Arc<Semaphore>,
}

impl RunHandler for StopHandler {
    async fn advance(
        &self,
        claim: Claim,
        resources: WorkerResources,
        mut stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        self.started.send(claim.run.clone()).unwrap();
        {
            let _permit = resources.memory_stage().await;
            self.entered_memory_stage.send(claim.run).unwrap();
            self.release_memory_stage.acquire().await.unwrap().forget();
        }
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
    let (entered_memory_stage, mut memory_stage) = mpsc::unbounded_channel();
    let release_memory_stage = Arc::new(Semaphore::new(0));
    let handler = Arc::new(StopHandler {
        started,
        entered_memory_stage,
        release_memory_stage: release_memory_stage.clone(),
    });
    let (stop, shutdown) = watch::channel(false);
    let clock = Arc::new(TestClock::default());
    clock.set(1);
    let control = store.clone();
    let worker = tokio::spawn(async move {
        run_worker(
            control,
            "worker",
            WorkerLimits {
                runs: NonZeroUsize::new(2).unwrap(),
                memory_stages: NonZeroUsize::new(1).unwrap(),
                poll: Duration::from_millis(10),
                lease_ms: 1_000,
                drain: Duration::from_secs(15),
            },
            clock,
            handler,
            &Notify::new(),
            shutdown,
        )
        .await
    });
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
    let first = tokio::time::timeout(Duration::from_secs(5), memory_stage.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), memory_stage.recv())
            .await
            .is_err()
    );
    release_memory_stage.add_permits(1);
    let second = tokio::time::timeout(Duration::from_secs(5), memory_stage.recv())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first, second);
    assert!(seen.contains(&first) && seen.contains(&second));
    release_memory_stage.add_permits(1);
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

#[tokio::test]
async fn cancellation_racing_dispatch_preserves_the_operation_for_settlement() {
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
    let run = store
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
        OperationKind::Tool,
        "fixture",
        serde_json::json!({}),
        Amount::new(10, 10),
    );
    let operation = store.begin(&claim, dispatch, 2).await.unwrap();
    let (sent, canceled) = tokio::join!(
        store.mark_sent(&claim, &operation.id, 3),
        store.cancel(&run, "requested"),
    );
    canceled.unwrap();
    let in_flight = store.service_metrics(3).await.unwrap();
    assert_eq!(in_flight.uncertain_operations, i64::from(sent.is_ok()));
    assert_eq!(in_flight.eligible, 0);
    let charged = match sent {
        Ok(()) => {
            let reconciled = ExternalResult::Applied {
                physical_evidence: None,
                output: serde_json::json!({"receipt": "fixture"}),
                usage: Usage::measured(1, 1, 2),
                external_id: Some("effect-1".into()),
            };
            for _ in 0..2 {
                store
                    .record(&claim, &operation.id, reconciled.clone(), 4)
                    .await
                    .unwrap();
            }
            Amount::new(2, 2)
        }
        Err(Error::Closed) => {
            store.abort_unsent(&claim, &operation.id, 4).await.unwrap();
            Amount::new(0, 0)
        }
        Err(error) => panic!("unexpected dispatch outcome: {error}"),
    };
    let settled = store.account(&account).await.unwrap();
    assert_eq!(settled.reserved, Amount::new(0, 0));
    assert_eq!(settled.used, charged);
    let metrics = store.service_metrics(4).await.unwrap();
    assert_eq!(metrics.uncertain_operations, 0);
    assert_eq!(metrics.pending_settlement, 0);
    store.cancel(&run, "repeat").await.unwrap();
    assert_eq!(
        store.get(&run).await.unwrap().state,
        RunState::Terminal(Terminal::Cancelled("requested".into()))
    );
    assert_eq!(
        store.mark_sent(&claim, &operation.id, 5).await,
        Err(Error::Closed)
    );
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
);

impl RunHandler for DriverHandler {
    async fn advance(
        &self,
        claim: Claim,
        _resources: WorkerResources,
        stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        let run = self
            .0
            .drive_claimed(&claim, &|| *stop.borrow())
            .await
            .expect("drive registered Run through the fake model");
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
    let handler = Arc::new(DriverHandler(Runtime {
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
    }));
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
        // The heartbeat's row lock must not suspend the future which will
        // release the very same lock.
        tokio::time::sleep(Duration::from_millis(250)).await;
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
    tokio::time::timeout(Duration::from_secs(4), handler.finished.notified())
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

async fn worker_storage_fixture() -> (PgStore, sqlx::PgPool, PgStore) {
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
        .acquire_timeout(Duration::from_millis(100))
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
    clock: TestClock,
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

#[tokio::test]
async fn worker_retries_transient_claim_and_renewal_until_confirmed_expiry() {
    let (control, pool, store) = worker_storage_fixture().await;
    let clock = TestClock::default();
    clock.set(1);
    let connection = pool.acquire().await.unwrap();
    let (worker, stop, mut claims) = worker_with_pending_handler(control, clock.clone());
    // Hold the only control connection past claim acquisition's timeout.
    tokio::time::sleep(Duration::from_millis(220)).await;
    drop(connection);
    let (claim, mut dropped) = tokio::time::timeout(Duration::from_secs(3), claims.recv())
        .await
        .unwrap()
        .unwrap();
    let connection = pool.acquire().await.unwrap();
    clock.set(150);
    // With the clock fixed, renewal can retry even after the first pool timeout.
    tokio::time::sleep(Duration::from_millis(260)).await;
    drop(connection);
    let renewed = tokio::time::timeout(Duration::from_secs(3), async {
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
    // Let the next heartbeat wait on the held connection. Crossing the old
    // expiry must leave the handler alive under its renewed lease.
    tokio::time::sleep(Duration::from_millis(130)).await;
    clock.set(claim.lease_until);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(matches!(
        dropped.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    clock.set(renewed.lease_until);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), dropped)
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
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn worker_stops_on_permanent_claim_and_renewal_errors() {
    for close_after_claim in [false, true] {
        let (control, pool, _store) = worker_storage_fixture().await;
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
