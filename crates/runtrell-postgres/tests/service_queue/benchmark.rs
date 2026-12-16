// SPDX-License-Identifier: Apache-2.0
use super::*;
use sqlx::postgres::PgConnection;
use sqlx::{Connection, Row};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use tracing::field::{Field, Visit};
use tracing_subscriber::{Layer, layer::SubscriberExt};

#[derive(Clone, Default)]
struct Acquires {
    count: Arc<AtomicU64>,
    nanos: Arc<AtomicU64>,
}

impl<S: tracing::Subscriber> Layer<S> for Acquires {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::pool::acquire" {
            event.record(&mut AcquireVisitor(self));
        }
    }
}

struct AcquireVisitor<'a>(&'a Acquires);

impl Visit for AcquireVisitor<'_> {
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}

    fn record_f64(&mut self, field: &Field, value: f64) {
        // SQLx 0.8 spells this field with one 'c'.
        if field.name() == "aquired_after_secs" {
            self.0.count.fetch_add(1, Relaxed);
            self.0.nanos.fetch_add((value * 1e9) as u64, Relaxed);
        }
    }
}

#[derive(Clone, Copy)]
struct BenchClock(Instant);

impl Clock for BenchClock {
    fn now(&self) -> u64 {
        1 + self.0.elapsed().as_millis() as u64
    }

    async fn wait_until(&self, deadline: u64) {
        while self.now() < deadline {
            tokio::time::sleep(Duration::from_millis(deadline.saturating_sub(self.now()))).await;
        }
    }
}

#[derive(Clone)]
struct SlowModel(FakeModel);

impl ModelPort for SlowModel {
    fn limits(&self) -> ModelLimits {
        self.0.limits()
    }

    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
        self.0.input_upper_bound(request)
    }

    fn recovery(&self) -> Option<(String, u64)> {
        self.0.recovery()
    }

    async fn invoke(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> Result<ExternalResult> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.0.invoke(context, request).await
    }

    async fn lookup(&self, context: &ToolContext, request: PreparedModelRequest) -> Result<Lookup> {
        self.0.lookup(context, request).await
    }
}

struct BenchHandler {
    model: SlowModel,
    store: Arc<PgStore>,
    clock: BenchClock,
    completed: mpsc::UnboundedSender<RunHandle>,
}

impl RunHandler for BenchHandler {
    async fn advance(
        &self,
        claim: Claim,
        _: WorkerResources,
        stop: watch::Receiver<bool>,
    ) -> Result<WorkerYield> {
        let runtime = Runtime {
            store: self.store.clone(),
            model: self.model.clone(),
            tools: Vec::<BusinessTool>::new(),
            policy: WorkerQuotaPolicy,
            clock: self.clock,
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        let run = runtime.drive_claimed(&claim, &|| *stop.borrow()).await?;
        assert_eq!(run.state, RunState::Terminal(Terminal::Succeeded));
        self.completed.send(claim.run).unwrap();
        Ok(WorkerYield {
            reason: "complete".into(),
            ready_at: 1,
        })
    }
}

async fn counters(db: &mut PgConnection) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT coalesce(sum(calls),0)::bigint,
                coalesce(sum(calls) FILTER (WHERE query LIKE 'SELECT set_config(%' OR query LIKE 'SELECT current_setting(%'
                                          OR query LIKE 'DO %ROLLBACK%'),0)::bigint,
                pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'0/0')::bigint
         FROM pg_stat_statements
         WHERE dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
           AND query NOT LIKE '%pg_stat_statements%'",
    )
    .fetch_one(db)
    .await
    .expect("enable pg_stat_statements in the disposable database")
}

fn cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires a disposable PostgreSQL with pg_stat_statements preloaded"]
async fn postgres_service_benchmark() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let n =
        std::env::var("RUNTRELL_BENCH_RUNS").map_or(64, |value| value.parse::<usize>().unwrap());
    let runs = NonZeroUsize::new(n).unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&mut db)
        .await
        .unwrap();
    let acquires = Acquires::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(acquires.clone()));
    let options = || runtrell_postgres::pool_options().acquire_time_level("info".parse().unwrap());
    let control_pool = options().max_connections(2).connect(&url).await.unwrap();
    let handler_pool = options().max_connections(8).connect(&url).await.unwrap();
    let schema = format!("service_bench_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity {
        queue: n,
        tenant_queue: n,
        service_principal_queue: n,
        service_source_runs: n,
        service_principal_runs: n,
        ..Capacity::default()
    };
    capacity.provider_quota.insert("shared".into(), n);
    for kind in [OperationKind::Run, OperationKind::Model] {
        capacity.global.insert(kind, n);
        capacity.tenant.insert(kind, n);
    }
    let store = PgStore::initialize(control_pool.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    let handler_store = PgStore::connect(handler_pool.clone(), &schema, capacity)
        .await
        .unwrap();
    let mut tx = control_pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "tenant", Amount::new(1_000_000, 1_000_000), None)
        .await
        .unwrap();
    for index in 0..n {
        store
            .start_service_in(
                &mut tx,
                RunSpec::new("tenant", &format!("run-{index}"), account.clone(), "input"),
                "source",
                1,
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    drop(control_pool.acquire().await.unwrap());
    while control_pool.num_idle() < control_pool.size() as usize {
        tokio::task::yield_now().await;
    }

    let fake = FakeModel::scripted(vec![
        FakeModel::decision(
            serde_json::json!({"decision":"keep"})
        );
        n
    ]);
    let (done, mut completed) = mpsc::unbounded_channel();
    let (stop, shutdown) = watch::channel(false);
    let clock = BenchClock(Instant::now());
    let handler = Arc::new(BenchHandler {
        model: SlowModel(fake.clone()),
        store: Arc::new(handler_store),
        clock,
        completed: done,
    });
    let before = counters(&mut db).await;
    acquires.count.store(0, Relaxed);
    acquires.nanos.store(0, Relaxed);
    let start = Instant::now();
    let cpu_start = cpu_ns();
    let worker = tokio::spawn(async move {
        run_worker(
            store,
            "bench-worker",
            WorkerLimits {
                runs,
                memory_stages: NonZeroUsize::MIN,
                memory_budget_bytes: NonZeroUsize::MIN,
                poll: Duration::from_millis(100),
                lease_ms: 3_000,
                drain: Duration::from_secs(15),
            },
            Arc::new(clock),
            handler,
            &Notify::new(),
            shutdown,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut finished = std::collections::BTreeSet::new();
        for _ in 0..n {
            let run = completed.recv().await.expect("worker completed a run");
            assert!(finished.insert(run.id), "a run completed more than once");
        }
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        while control_pool.num_idle() < control_pool.size() as usize
            || handler_pool.num_idle() < handler_pool.size() as usize
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("benchmark timed out");
    let cpu = cpu_ns() - cpu_start;
    let elapsed = start.elapsed();
    let after = counters(&mut db).await;
    assert_eq!(fake.requests.lock().unwrap().len(), n);
    let totals = sqlx::query(&format!(
        "SELECT count(*) FILTER (WHERE settled) AS settled FROM {schema}.attempts"
    ))
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(totals.get::<i64, _>("settled"), n as i64);
    let (terminal, state, checkpoint): (i64, i64, i64) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE state->>'Terminal'='Succeeded' AND owner IS NULL),
                coalesce(sum(pg_column_size(state)),0),coalesce(sum(pg_column_size(checkpoint)),0)
         FROM {schema}.runs"
    ))
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(terminal, n as i64);
    let calls = after.0 - before.0;
    let probes = after.1 - before.1;
    let count = acquires.count.load(Relaxed);
    assert!(count > 0);
    println!(
        "runs={n} settled_operations={n} wall_ms={:.2} worker_cpu_ms_per_operation={:.3}\n\
         sql_calls={calls} sql_calls_per_run_step={:.2} pool_release_probe_calls={probes}\n\
         wal_bytes={} final_state_bytes={state} final_checkpoint_bytes={checkpoint}\n\
         pool_acquires={count} pool_acquire_total_ms={:.2} pool_acquire_mean_us={:.2}",
        elapsed.as_secs_f64() * 1e3,
        cpu as f64 / n as f64 / 1e6,
        calls as f64 / n as f64,
        after.2 - before.2,
        acquires.nanos.load(Relaxed) as f64 / 1e6,
        acquires.nanos.load(Relaxed) as f64 / count as f64 / 1e3,
    );
    control_pool.close().await;
    handler_pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&mut db)
        .await
        .unwrap();
}
