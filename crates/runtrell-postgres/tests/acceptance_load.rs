// SPDX-License-Identifier: Apache-2.0
use runtrell::*;
use runtrell_postgres::{PgStore, WorkerResources};
use runtrell_testkit::SendBody;
use runtrell_testkit::*;
use serde_json::json;
use sqlx::PgPool;
use std::{
    future::Future,
    num::NonZeroUsize,
    pin::pin,
    sync::Arc,
    task::{Context, Waker},
};

async fn start(
    store: &PgStore,
    pool: &PgPool,
    actor: (&str, &str),
    source: &str,
    key: &str,
    now: u64,
    deadline: Option<u64>,
) -> Result<RunHandle> {
    let (tenant, principal) = actor;
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, tenant, Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new(tenant, key, account, "input");
    spec.principal = principal.into();
    spec.deadline = deadline;
    let run = store.start_service_in(&mut tx, spec, source, now).await;
    if run.is_ok() {
        tx.commit().await.unwrap();
    } else {
        tx.rollback().await.unwrap();
    }
    run
}

async fn pool() -> PgPool {
    runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required"))
        .await
        .unwrap()
}

async fn finish(store: &PgStore, claim: &Claim, now: u64) {
    store
        .terminate(claim, Terminal::Cancelled("fixture finished".into()), now)
        .await
        .unwrap();
    store.handoff(claim, "finished", now, now).await.unwrap();
}

#[tokio::test]
async fn mixed_service_load_preserves_fifo_child_progress_and_capacity_bounds() {
    let _outcomes = test_outcomes::guard();
    let mut capacity = Capacity {
        queue: 8,
        tenant_queue: 5,
        service_source_runs: 2,
        service_principal_runs: 1,
        ..Capacity::default()
    };
    capacity.global.insert(OperationKind::Run, 2);
    capacity.provider_quota.insert("shared".into(), 1);
    let primary = pool().await;
    let independent = pool().await;
    let schema = format!("load_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(primary.clone(), &schema, capacity.clone())
        .await
        .unwrap();
    let peer = PgStore::connect(independent.clone(), &schema, capacity)
        .await
        .unwrap();
    let memory = WorkerResources::new(NonZeroUsize::MIN, NonZeroUsize::new(128).unwrap()).unwrap();
    let clock = TestClock::default();
    let runtime = Runtime {
        store: Arc::new(peer.clone()),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let mut noise = std::collections::VecDeque::new();
    for i in 0..4 {
        noise.push_back(
            start(
                &store,
                &primary,
                ("a", "batch"),
                "batch",
                &format!("batch-{i}"),
                1,
                None,
            )
            .await
            .unwrap(),
        );
    }
    for round in 0..8 {
        let now = 1 + round * 10;
        clock.set(now);
        let batch = store.claim_next("batch", now, 100).await.unwrap().unwrap();
        assert_eq!(Some(batch.run.clone()), noise.pop_front());
        assert!(
            peer.claim_next("check-principal", now, 100)
                .await
                .unwrap()
                .is_none()
        );
        let parent = start(
            &peer,
            &independent,
            ("b", "interactive"),
            "interactive",
            &format!("parent-{round}"),
            now,
            Some(now + 5),
        )
        .await
        .unwrap();
        let parent_claim = peer
            .claim_next("interactive", now, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(parent_claim.run, parent);
        let account = peer.get(&parent).await.unwrap().spec.account;
        let child = peer
            .admit_child(
                &parent_claim,
                "delegate",
                RunSpec::new("b", "child", account, "child"),
                now,
            )
            .await
            .unwrap();
        let quiet = start(
            &peer,
            &independent,
            ("a", "interactive"),
            "web",
            &format!("quiet-{round}"),
            now,
            None,
        )
        .await
        .unwrap();
        let remote = start(
            &peer,
            &independent,
            ("c", "other"),
            "web",
            &format!("remote-{round}"),
            now,
            None,
        )
        .await
        .unwrap();
        assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 2);
        assert!(
            store
                .claim_next("global-full", now, 100)
                .await
                .unwrap()
                .is_none()
        );

        let slot = |key: &str, run: &RunHandle, kind| SlotRequest {
            key: key.to_owned(),
            tenant: run.tenant.clone(),
            run: run.id.clone(),
            kind,
            provider_quota_group: Some("shared".into()),
        };
        store
            .acquire(slot("model", &batch.run, OperationKind::Model))
            .await
            .unwrap();
        assert_eq!(
            peer.acquire(slot("tool", &parent, OperationKind::Tool))
                .await,
            Err(Error::Backpressure)
        );
        let held = memory
            .reserve_memory(NonZeroUsize::new(128).unwrap())
            .await
            .unwrap();
        let mut waiting = pin!(memory.reserve_memory(NonZeroUsize::MIN));
        assert!(
            waiting
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        assert!(memory.has_waiters());

        peer.handoff(&parent_claim, "children", now + 6, now)
            .await
            .unwrap();
        clock.set(now + 1);
        let remote_claim = peer
            .claim_next("remote", clock.now(), 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(remote_claim.run, remote);
        finish(&peer, &remote_claim, clock.now()).await;
        let quiet_claim = peer
            .claim_next("quiet", clock.now(), 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(quiet_claim.run, quiet);
        finish(&peer, &quiet_claim, clock.now()).await;
        let child_claim = peer
            .claim_next("child", clock.now(), 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(child_claim.run, child);
        store.release_slot("model").await.unwrap();
        peer.acquire(slot("tool", &child, OperationKind::Tool))
            .await
            .unwrap();
        drop(held);
        let child_memory = waiting.await.unwrap();
        assert_eq!(child_memory.weight_bytes(), 1);
        peer.release_slot("tool").await.unwrap();
        finish(&peer, &child_claim, clock.now()).await;

        clock.set(now + 6);
        let expired = peer
            .claim_next("deadline", clock.now(), 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expired.run, parent);
        assert_eq!(
            runtime
                .join_child(&expired, "delegate")
                .await
                .unwrap()
                .handle,
            child
        );
        assert_eq!(
            runtime
                .drive_claimed(&expired, &|| false)
                .await
                .unwrap()
                .state,
            RunState::Terminal(Terminal::DeadlineReached)
        );
        assert!(runtime.model.requests.lock().unwrap().is_empty());
        peer.handoff(&expired, "finished", clock.now(), clock.now())
            .await
            .unwrap();
        finish(&store, &batch, clock.now()).await;
        noise.push_back(
            start(
                &store,
                &primary,
                ("a", "batch"),
                "batch",
                &format!("refill-{round}"),
                clock.now(),
                None,
            )
            .await
            .unwrap(),
        );

        for db in [&store, &peer] {
            let metrics = db.service_metrics(clock.now()).await.unwrap();
            assert_eq!(metrics.run_slots, 0);
            assert_eq!(metrics.eligible, noise.len() as i64);
            assert_eq!(metrics.uncertain_operations, 0);
            assert!(metrics.pool_connections <= 2);
        }
    }
    for run in noise {
        let claim = store.claim_next("drain", 100, 100).await.unwrap().unwrap();
        assert_eq!(claim.run, run);
        finish(&store, &claim, 100).await;
    }
    assert!(peer.claim_next("empty", 100, 100).await.unwrap().is_none());
}

#[tokio::test]
async fn busy_principal_cannot_exclude_another_principal_from_shared_tenant_queue() {
    let pool = pool().await;
    let schema = format!("principal_load_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(
        pool.clone(),
        &schema,
        Capacity {
            queue: 8,
            tenant_queue: 4,
            service_principal_queue: 3,
            service_principal_runs: 1,
            ..Capacity::default()
        },
    )
    .await
    .unwrap();
    for round in 1..=8 {
        let mut admitted = std::collections::VecDeque::new();
        for source in ["batch-a", "batch-b", "batch-c", "batch-d"] {
            let key = format!("{source}-{round}");
            match start(
                &store,
                &pool,
                ("shared", "batch"),
                source,
                &key,
                round,
                None,
            )
            .await
            {
                Ok(run) => admitted.push_back(run),
                Err(Error::Backpressure) => {}
                Err(error) => panic!("unexpected admission outcome: {error}"),
            }
        }
        let quiet = start(
            &store,
            &pool,
            ("shared", "interactive"),
            "interactive",
            &format!("quiet-{round}"),
            round,
            None,
        )
        .await
        .expect("one principal left no queue capacity for a peer in the same tenant");
        let remote = start(
            &store,
            &pool,
            ("remote", "remote"),
            "remote",
            &format!("remote-{round}"),
            round,
            None,
        )
        .await
        .unwrap();
        assert_eq!(admitted.len(), 3);
        let mut active = Vec::new();
        while let Some(claim) = store.claim_next("scheduler", round, 100).await.unwrap() {
            active.push(claim);
        }
        assert_eq!(active.len(), 3);
        assert!(active.iter().any(|c| c.run == quiet));
        assert!(active.iter().any(|c| c.run == remote));
        for claim in active {
            admitted.retain(|run| *run != claim.run);
            finish(&store, &claim, round).await;
        }
        while let Some(claim) = store.claim_next("drain", round, 100).await.unwrap() {
            assert!(admitted.contains(&claim.run));
            admitted.retain(|run| *run != claim.run);
            finish(&store, &claim, round).await;
        }
        assert!(admitted.is_empty());
    }
}

#[tokio::test]
async fn service_child_occupancy_counts_against_later_root_admission() {
    let pool = pool().await;
    let schema = format!("child_occupancy_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(
        pool.clone(),
        &schema,
        Capacity {
            queue: 8,
            tenant_queue: 4,
            service_principal_queue: 3,
            ..Capacity::default()
        },
    )
    .await
    .unwrap();
    let now = 1;
    let submit =
        |principal, key| start(&store, &pool, ("shared", principal), "web", key, now, None);
    let parent = submit("batch", "parent").await.unwrap();
    let parent_claim = store.claim_next("parent", now, 100).await.unwrap().unwrap();
    assert_eq!(parent_claim.run, parent);
    let mut child_spec = RunSpec::new(
        "shared",
        "child",
        store.get(&parent).await.unwrap().spec.account,
        "child",
    );
    child_spec.principal = "batch".into();

    submit("batch", "second").await.unwrap();
    let child = store
        .admit_child(&parent_claim, "delegate", child_spec.clone(), now)
        .await
        .unwrap();
    assert_eq!(
        submit("batch", "third").await,
        Err(Error::Backpressure),
        "the admitted child must count toward its principal's occupancy"
    );
    submit("peer", "peer").await.unwrap();
    assert_eq!(
        submit("other", "other").await,
        Err(Error::Backpressure),
        "the admitted child must also count toward tenant occupancy"
    );
    assert_eq!(
        store
            .admit_child(&parent_claim, "delegate", child_spec.clone(), now)
            .await
            .unwrap(),
        child
    );
    let second_child = store
        .admit_child(&parent_claim, "delegate-again", child_spec, now)
        .await
        .expect("child admission uses its own permits even at the service root limit");
    assert_ne!(second_child, child);
}

#[tokio::test]
async fn runnable_children_share_a_run_slot_with_other_sources_and_tenants() {
    let pool = pool().await;
    let schema = format!("child_load_{}", uuid::Uuid::new_v4().simple());
    let mut capacity = Capacity {
        tenant_queue: 5,
        service_principal_queue: 3,
        service_principal_runs: 1,
        ..Capacity::default()
    };
    capacity.global.insert(OperationKind::Run, 1);
    capacity.tenant.insert(OperationKind::ChildRun, 2);
    let store = Arc::new(
        PgStore::initialize(pool.clone(), &schema, capacity)
            .await
            .unwrap(),
    );
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let parent = start(
        &store,
        &pool,
        ("shared", "batch"),
        "batch",
        "parent",
        1,
        None,
    )
    .await
    .unwrap();
    let mut claim = store.claim_next("parent", 1, 100).await.unwrap().unwrap();
    assert_eq!(claim.run, parent);
    let account = store.get(&parent).await.unwrap().spec.account;

    for round in 1..=8 {
        runtime.clock.set(round);
        let mut children = Vec::new();
        for index in 0..3 {
            let key = format!("child-{round}-{index}");
            let mut spec = RunSpec::new("shared", &key, account.clone(), "child");
            spec.principal = "batch".into();
            let child = store.admit_child(&claim, &key, spec, round).await;
            if index < 2 {
                children.push((key, child.unwrap()));
            } else {
                assert_eq!(child, Err(Error::Backpressure));
            }
        }
        assert_eq!(
            start(
                &store,
                &pool,
                ("shared", "batch"),
                "other-source",
                "excess",
                round,
                None
            )
            .await,
            Err(Error::Backpressure)
        );
        let peer = start(
            &store,
            &pool,
            ("shared", "peer"),
            "interactive",
            &format!("peer-{round}"),
            round,
            None,
        )
        .await
        .unwrap();
        let next_peer = start(
            &store,
            &pool,
            ("shared", "peer"),
            "interactive",
            &format!("next-peer-{round}"),
            round,
            None,
        )
        .await
        .unwrap();
        let remote = start(
            &store,
            &pool,
            ("remote", "batch"),
            "batch",
            &format!("remote-{round}"),
            round,
            None,
        )
        .await
        .unwrap();

        // Release the parent so both children can compete for the global Run slot.
        store
            .handoff(&claim, "children", round + 1, round)
            .await
            .unwrap();
        let ready = store.service_metrics(round).await.unwrap();
        assert_eq!(ready.eligible, 5);
        assert_eq!(ready.run_slots, 0);
        assert_eq!(ready.run_slot_limit, 1);
        // Keep a peer ready while the first child runs, and a child ready while
        // both peers in the other source get their turn.
        let expected = [&remote, &peer, &children[0].1, &next_peer, &children[1].1];
        for (waiting, expected) in (0..5).rev().zip(expected) {
            let contender = store
                .claim_next("scheduler", round, 100)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&contender.run, expected);
            let busy = store.service_metrics(round).await.unwrap();
            assert_eq!(busy.eligible, waiting);
            assert_eq!(busy.run_slots, 1);
            assert!(
                store
                    .claim_next("contending-worker", round, 100)
                    .await
                    .unwrap()
                    .is_none()
            );
            finish(&store, &contender, round).await;
        }
        claim = store
            .claim_next("parent", round + 1, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.run, parent);
        runtime.clock.set(round + 1);
        for (key, child) in children {
            assert_eq!(
                runtime.join_child(&claim, &key).await.unwrap().handle,
                child
            );
        }
    }
    finish(&store, &claim, 9).await;
}

struct StoppableJob {
    fixture: BusinessTool,
    stopped: std::sync::atomic::AtomicBool,
    collected: std::sync::atomic::AtomicBool,
}

impl Tool for StoppableJob {
    fn descriptor(&self) -> ToolDescriptor {
        let mut descriptor = self.fixture.descriptor();
        descriptor.reserve = Amount::new(0, 10);
        descriptor
    }

    async fn invoke(
        &self,
        context: &ToolContext,
        input: serde_json::Value,
    ) -> Result<ExternalResult> {
        self.fixture.invoke(context, input).await
    }

    async fn cancel(&self, _: &ToolContext, _: serde_json::Value) -> Result<Progress> {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(Progress::Confirmed)
    }

    async fn lookup(&self, _: &ToolContext, _: serde_json::Value) -> Result<Lookup> {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.collected.load(SeqCst) {
            return Ok(Lookup::Pending);
        }
        assert!(self.stopped.load(SeqCst));
        Ok(Lookup::Found(ExternalResult::Applied {
            physical_evidence: None,
            output: json!({"collected": true}),
            usage: Usage::measured(0, 0, 3),
            external_id: Some("job-1".into()),
        }))
    }
}

#[tokio::test]
async fn racing_takeover_dispatch_and_finalization_preserves_cancelled_job_settlement() {
    use std::sync::atomic::Ordering::SeqCst;

    let _outcomes = test_outcomes::guard();
    let pool = pool().await;
    let schema = format!("cancel_load_{}", uuid::Uuid::new_v4().simple());
    let store = Arc::new(
        PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap(),
    );
    let run = start(
        &store,
        &pool,
        ("tenant", "principal"),
        "source",
        "run",
        1,
        None,
    )
    .await
    .unwrap();
    let original = store.claim_next("original", 1, 10).await.unwrap().unwrap();
    let account = store.get(&run).await.unwrap().spec.account;
    let clock = TestClock::default();
    clock.set(1);
    let fixture = BusinessTool::new("remote-job");
    fixture.accepted.store(true, SeqCst);
    let rt = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: vec![StoppableJob {
            fixture,
            stopped: Default::default(),
            collected: Default::default(),
        }],
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let tool = &rt.tools[0];
    let descriptor = tool.descriptor();
    let mut request = DispatchRequest::new(
        "job",
        OperationKind::Tool,
        &descriptor.name,
        json!({"effect_key": "job-1"}),
        descriptor.reserve,
    );
    request.account_binding = descriptor.account.clone();
    request.scope = Some(runtrell::file_tools::catalog_digest(&descriptor));
    assert_eq!(
        rt.dispatch(
            &original,
            request,
            &descriptor.permission,
            |context| async move { tool.invoke(&context, json!({"effect_key": "job-1"})).await },
            |context| async move { tool.lookup(&context, json!({"effect_key": "job-1"})).await },
        )
        .await
        .unwrap(),
        ExternalResult::Accepted {
            external_id: "job-1".into()
        }
    );

    let pending = store.operation(&run, "job").await.unwrap().unwrap();
    let intent = store
        .begin(
            &original,
            DispatchRequest::new(
                "next",
                OperationKind::Model,
                "model",
                json!({}),
                Amount::new(0, 7),
            ),
            2,
        )
        .await
        .unwrap();
    let record = store.get(&run).await.unwrap();
    let output = json!({"decision": "keep"});
    let receipt = DecisionValidator::default()
        .validate(&record, &output)
        .unwrap();
    let completion = DecisionFinalizer
        .finalize(&record, output, receipt)
        .unwrap();
    let now = original.lease_until;
    let (claimed, sent, finalized, cancelled) = tokio::join!(
        store.claim_next("replacement", now, 100),
        store.mark_sent(&original, &intent.id, 2),
        store.finalize(&original, completion, 2),
        store.cancel(&run, "requested"),
    );
    cancelled.unwrap();
    assert!(matches!(
        finalized,
        Err(Error::OwnershipLost | Error::Closed | Error::UsageUnknown)
    ));
    let winner = match claimed.unwrap() {
        Some(claim) => claim,
        None => store
            .claim_next("recovery", now, 100)
            .await
            .unwrap()
            .unwrap(),
    };
    assert_eq!(winner.run, run);
    assert!(winner.generation > original.generation);
    let model_charge = match sent {
        Ok(()) => {
            // This dispatched model attempt is independently settled by its late receipt.
            store
                .record(
                    &winner,
                    &intent.id,
                    ExternalResult::Applied {
                        physical_evidence: None,
                        output: json!({}),
                        usage: Usage::measured(0, 0, 2),
                        external_id: None,
                    },
                    now,
                )
                .await
                .unwrap();
            2
        }
        Err(Error::Closed | Error::OwnershipLost) => {
            let saved = store
                .operation(&run, &intent.request.key)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.id, intent.id);
            assert!(saved.settled);
            0
        }
        Err(error) => panic!("unexpected dispatch outcome: {error}"),
    };
    assert_eq!(
        store.account(&account).await.unwrap().used,
        Amount::new(0, model_charge)
    );
    clock.set(now);
    for reason in ["repeat", "repeat again"] {
        let stopped = rt.cancel(&winner, reason).await.unwrap();
        assert_eq!(
            stopped.state,
            RunState::Terminal(Terminal::Cancelled("requested".into()))
        );
        assert_eq!(
            stopped.cancellation_status(),
            Some(CancellationStatus::StopConfirmed)
        );
        assert!(stopped.completion.is_none());
        assert_eq!(stopped.settlement, Progress::Pending);
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            descriptor.reserve
        );
    }
    tool.collected.store(true, SeqCst);
    for _ in 0..2 {
        rt.reconcile(&winner).await.unwrap();
    }
    let settled = store.operation(&run, "job").await.unwrap().unwrap();
    assert_eq!(settled.id, pending.id);
    assert!(settled.settled);
    assert_eq!(settled.send_count, 1);
    assert_eq!(tool.fixture.calls.load(SeqCst), 1);
    assert!(
        matches!(settled.result, Some(ExternalResult::Applied { output, .. }) if output == json!({"collected": true}))
    );
    let budget = store.account(&account).await.unwrap();
    assert_eq!(budget.used, Amount::new(0, model_charge + 3));
    assert_eq!(budget.reserved, Amount::default());
    assert_eq!(
        store.get(&run).await.unwrap().settlement,
        Progress::Confirmed
    );
}
