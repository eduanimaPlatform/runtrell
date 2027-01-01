// SPDX-License-Identifier: Apache-2.0
use runtrell::test_outcomes::{OutcomeException, expect_operations};
use runtrell::*;
use runtrell_postgres::PgStore;
use runtrell_testkit::SendBody;
use serde_json::json;

async fn open() -> (sqlx::PgPool, String, PgStore) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("transaction_{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    sqlx::query(&format!(
        "CREATE TABLE {schema}.host_records(id text PRIMARY KEY, run_id text NOT NULL)"
    ))
    .execute(&pool)
    .await
    .unwrap();
    (pool, schema, store)
}

#[tokio::test]
async fn write_timeouts_use_defaults_and_allow_transaction_overrides() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, _, store) = open().await;
    let id = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();

    for (overrides, expected) in [
        ("", ("5s", "30s")),
        (
            "SET LOCAL runtrell.write_lock_timeout = '1min';              SET LOCAL runtrell.write_statement_timeout = '2min'",
            ("1min", "2min"),
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        if !overrides.is_empty() {
            sqlx::Executor::execute(&mut *tx, overrides).await.unwrap();
        }
        store.lock_account_in(&mut tx, "t", &id).await.unwrap();
        let timeouts: (String, String) = sqlx::query_as(
            "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!((timeouts.0.as_str(), timeouts.1.as_str()), expected);
        tx.rollback().await.unwrap();
    }
}

async fn wait_for_blocked_writer(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, pid: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&mut **tx)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn body_gate_deadline_can_expire_while_postgres_is_locked() {
    use runtrell_testkit::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    use std::{sync::Arc, time::Duration};

    let (pool, schema, store) = open().await;
    let store = Arc::new(store);
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "body-gate-lock", account.clone(), "input");
    spec.deadline = Some(10);
    let run = store.start(spec).await.unwrap();
    let claim = store.claim(&run, "worker", 1, 100).await.unwrap();
    let clock = TestClock::default();
    clock.set(1);
    let runtime = Runtime {
        store: store.clone(),
        clock: clock.clone(),
        model: FakeModel::scripted(vec![]),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let pricing = models::resolve("openai/gpt-6-luna", models::OperationKind::Completion)
        .unwrap()
        .pricing();
    let mut request = DispatchRequest::new(
        "effect",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(5, 5),
    );
    request.pricing = Some(Box::new(pricing.clone()));
    let (held, lock) = tokio::sync::oneshot::channel();
    let dispatch = runtime.dispatch(
        &claim,
        request,
        "test",
        |context| async move {
            let send = context.managed_send.as_ref().unwrap();
            send.authorize_tracked(&context, &pricing, Amount::default())?;
            let mut tx = pool.begin().await.unwrap();
            let pid: i32 = sqlx::query_scalar(&format!(
                "SELECT pg_backend_pid() FROM {schema}.attempts WHERE id=$1 FOR UPDATE"
            ))
            .bind(&context.operation)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert!(held.send((tx, pid)).is_ok(), "lock receiver dropped");
            send.begin_body().await?;
            panic!("the body must not be released after its deadline");
        },
        |_| async { panic!("an unsent attempt must not need lookup") },
    );
    tokio::pin!(dispatch);
    let (mut tx, pid) = tokio::select! {
        lock = lock => lock.unwrap(),
        result = &mut dispatch => panic!("dispatch ended before the gate: {result:?}"),
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(60), wait_for_blocked_writer(&mut tx, pid)) => result.expect("the gate must wait on the attempt lock"),
        result = &mut dispatch => panic!("dispatch ended before contending for the lock: {result:?}"),
    }
    clock.set(10);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(60), &mut dispatch)
            .await
            .unwrap(),
        Err(Error::Deadline)
    );
    tx.rollback().await.unwrap();
    store.settle_expired(&run, 10).await.unwrap();
    assert!(
        store
            .operation(&run, "effect")
            .await
            .unwrap()
            .unwrap()
            .settled
    );
    let account = store.account(&account).await.unwrap();
    assert_eq!(account.used, Amount::default());
    assert_eq!(account.reserved, Amount::default());
}

#[tokio::test]
async fn retry_window_can_expire_inside_reservation_admission() {
    use runtrell_testkit::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    use std::{sync::Arc, time::Duration};

    let (pool, schema, store) = open().await;
    let store = Arc::new(store);
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "retry-window-lock",
            account.clone(),
            "input",
        ))
        .await
        .unwrap();
    let model = FakeModel::scripted(vec![]);
    let deadline = model.retry_policy().max_elapsed;
    let claim = store.claim(&run, "worker", 0, 2 * deadline).await.unwrap();
    let mut request = DispatchRequest::new(
        "effect",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(5, 5),
    );
    let first = store.begin(&claim, request.clone(), 0).await.unwrap();
    store.mark_sent(&claim, &first.id, 1).await.unwrap();
    store
        .record(
            &claim,
            &first.id,
            ExternalResult::Failed {
                physical_evidence: None,
                code: "TEMPORARY".into(),
                usage: Usage::non_billable(NonBillableReason::NotSent),
                retry_after: Some(1),
                repair_hint: None,
                provider_diagnostic: None,
            },
            1,
        )
        .await
        .unwrap();
    request.attempt = 2;
    let clock = TestClock::default();
    clock.set(deadline - 1);
    let runtime = Runtime {
        store: store.clone(),
        clock: clock.clone(),
        model,
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(&format!(
        "SELECT pg_backend_pid() FROM {schema}.budget_accounts WHERE id=$1 FOR UPDATE"
    ))
    .bind(&account)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let dispatch = runtime.dispatch(
        &claim,
        request,
        "test",
        |_| async { panic!("the expired retry must not send") },
        |_| async { panic!("the expired retry must not look up") },
    );
    tokio::pin!(dispatch);
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(60), wait_for_blocked_writer(&mut tx, pid)) => result.expect("the reservation must wait on the account lock"),
        result = &mut dispatch => panic!("dispatch ended before the reservation lock: {result:?}"),
    }
    clock.set(deadline);
    tx.rollback().await.unwrap();
    assert_eq!(
        dispatch.await,
        Err(Error::Invalid("RETRY_EXHAUSTED: total elapsed".into()))
    );
    let attempts = store.list_operations(&run).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].id, first.id);
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::default()
    );
}

#[tokio::test]
async fn host_transaction_commit_rollback_and_failure() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, schema, store) = open().await;
    for mode in ["commit", "rollback", "sql_failure", "store_failure"] {
        let mut tx = pool.begin().await.unwrap();
        let account = store
            .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let spec = RunSpec::new("t", mode, account.clone(), "input");
        let run = store.start_in(&mut tx, spec.clone()).await.unwrap();
        sqlx::query(&format!("INSERT INTO {schema}.host_records VALUES ($1,$2)"))
            .bind(mode)
            .bind(&run.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(store.start_in(&mut tx, spec.clone()).await.unwrap(), run);
        let mut different = spec;
        different.input = "changed".into();
        assert_eq!(
            store.start_in(&mut tx, different).await,
            Err(Error::Conflict)
        );
        match mode {
            "commit" => tx.commit().await.unwrap(),
            "sql_failure" => {
                assert!(sqlx::query("SELECT 1/0").execute(&mut *tx).await.is_err());
                tx.rollback().await.unwrap();
            }
            "store_failure" => {
                store.fail_next_write();
                assert_eq!(
                    store
                        .start_in(
                            &mut tx,
                            RunSpec::new("t", "fault", account.clone(), "input")
                        )
                        .await,
                    Err(Error::Storage)
                );
                tx.rollback().await.unwrap();
            }
            _ => tx.rollback().await.unwrap(),
        }
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {schema}.host_records WHERE id=$1"
        ))
        .bind(mode)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, i64::from(mode == "commit"));
        if mode == "commit" {
            assert_eq!(store.get(&run).await.unwrap().spec.account, account);
            assert!(store.list_operations(&run).await.unwrap().is_empty());
            assert_eq!(
                store.account(&account).await.unwrap().reserved,
                Amount::default()
            );
        } else {
            assert_eq!(store.get(&run).await, Err(Error::NotFound));
            assert_eq!(store.account(&account).await, Err(Error::NotFound));
        }
    }
    assert_eq!(store.queue_len().await.unwrap(), 1);
}

#[tokio::test]
async fn shared_account_child_and_terminal_boundary() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, schema, store) = open().await;
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_with_policy_in(
            &mut tx,
            "t",
            Amount::new(100, 100),
            None,
            AccountPolicy::default(),
        )
        .await
        .unwrap();
    let mut parent_spec = RunSpec::new("t", "parent", account.clone(), "input");
    parent_spec.deadline = Some(90);
    let parent = store.start_in(&mut tx, parent_spec).await.unwrap();
    let mut child_spec = RunSpec::new("t", "child", account.clone(), "fresh input");
    child_spec.parent = Some(parent.clone());
    let child = store.start_in(&mut tx, child_spec.clone()).await.unwrap();
    assert_eq!(
        store.start_in(&mut tx, child_spec.clone()).await.unwrap(),
        child
    );
    let mut changed_deadline = child_spec.clone();
    changed_deadline.deadline = Some(200);
    assert_eq!(
        store.start_in(&mut tx, changed_deadline).await,
        Err(Error::Conflict)
    );
    tx.commit().await.unwrap();
    assert_eq!(
        store.find_request(&child_spec).await.unwrap(),
        Some(child.clone())
    );
    assert_eq!(store.get(&child).await.unwrap().spec.deadline, Some(90));
    let claim = store.claim(&parent, "worker", 0, 100).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    store
        .terminate_in(&mut tx, &claim, Terminal::Failed("test".into()), 1)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(!matches!(
        store.get(&parent).await.unwrap().state,
        RunState::Terminal(_)
    ));
    let mut tx = pool.begin().await.unwrap();
    store
        .terminate_in(&mut tx, &claim, Terminal::Failed("test".into()), 1)
        .await
        .unwrap();
    let next = store
        .start_in(
            &mut tx,
            RunSpec::new("t", "next", account.clone(), "new conversation"),
        )
        .await
        .unwrap();
    sqlx::query(&format!(
        "INSERT INTO {schema}.host_records VALUES ('boundary',$1)"
    ))
    .bind(&next.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        store.get(&parent).await.unwrap().state,
        RunState::Terminal(_)
    ));
    assert_eq!(store.get(&child).await.unwrap().spec.account, account);
    assert_eq!(store.get(&next).await.unwrap().spec.account, account);
    // Run this same test binary in a distinct OS process, using only schema/identity.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "reopen_in_another_process", "--nocapture"])
        .env("RUNTRELL_REOPEN_SCHEMA", &schema)
        .env("RUNTRELL_REOPEN_RUN", &next.id)
        .env("RUNTRELL_REOPEN_ACCOUNT", &account)
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn reopen_in_another_process() {
    let _outcomes = runtrell::test_outcomes::guard();
    let Ok(schema) = std::env::var("RUNTRELL_REOPEN_SCHEMA") else {
        return;
    };
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").unwrap();
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let run = RunHandle {
        tenant: "t".into(),
        id: std::env::var("RUNTRELL_REOPEN_RUN").unwrap(),
    };
    assert_eq!(
        store.get(&run).await.unwrap().spec.account,
        std::env::var("RUNTRELL_REOPEN_ACCOUNT").unwrap()
    );
    let saved: String = sqlx::query_scalar(&format!(
        "SELECT run_id FROM {schema}.host_records WHERE id='boundary'"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(saved, run.id);
    assert_eq!(store.queue_len().await.unwrap(), 2);
}

#[tokio::test]
async fn successful_finalization_is_staged_fenced_and_validated() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, schema, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "finalize", account, "input"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let spec = store.get(&run).await.unwrap().spec;
    let output = serde_json::json!({"result":"complete"});
    let completion = Completion {
        id: "completion-1".into(),
        receipt: ValidationReceipt {
            repairable: false,
            hash: digest(&output),
            basis_revision: spec.basis_revision,
            config_version: spec.config_version,
            validator: spec.validator,
            validator_version: spec.validator_version,
            passed: true,
            diagnostics: vec![],
        },
        output,
    };
    let mut tx = pool.begin().await.unwrap();
    let mut invalid = completion.clone();
    invalid.receipt.hash = "wrong".into();
    assert_eq!(
        store.finalize_in(&mut tx, &claim, invalid, 1).await,
        Err(Error::Conflict)
    );
    assert!(matches!(
        store
            .terminate_in(&mut tx, &claim, Terminal::Succeeded, 1)
            .await,
        Err(Error::Invalid(_))
    ));
    store
        .finalize_in(&mut tx, &claim, completion.clone(), 1)
        .await
        .unwrap();
    sqlx::query(&format!(
        "INSERT INTO {schema}.host_records VALUES ('complete',$1)"
    ))
    .bind(&run.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(store.get(&run).await.unwrap().state, RunState::Running);
    let mut tx = pool.begin().await.unwrap();
    store
        .finalize_in(&mut tx, &claim, completion.clone(), 1)
        .await
        .unwrap();
    store
        .finalize_in(&mut tx, &claim, completion.clone(), 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        store.get(&run).await.unwrap().completion,
        Some(completion.id.clone())
    );
    store.claim(&run, "new-worker", 101, 100).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        store.finalize_in(&mut tx, &claim, completion, 101).await,
        Err(Error::OwnershipLost)
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn failed_call_releases_partial_permits_and_preserves_host_transaction() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, schema, store) = open().await;
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    store.fail_next_write();
    let failed = RunSpec::new("t", "failed", account.clone(), "input");
    assert_eq!(
        store.start_in(&mut tx, failed.clone()).await,
        Err(Error::Storage)
    );
    let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {schema}.runs"))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let held: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM {schema}.capacity_slots WHERE holder IS NOT NULL"
    ))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(held, 0);
    let run = store.start_in(&mut tx, failed).await.unwrap();
    sqlx::query(&format!(
        "INSERT INTO {schema}.host_records VALUES ('retry',$1)"
    ))
    .bind(&run.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.queue_len().await.unwrap(), 1);
    assert_eq!(store.get(&run).await.unwrap().spec.account, account);
}

#[tokio::test]
async fn typed_account_lock_reads_uncommitted_policy_and_rolls_back() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, _, store) = open().await;
    let mut tx = pool.begin().await.unwrap();
    let policy = AccountPolicy {
        tokens: false,
        warning_percentages: vec![25, 90],
        continue_with_unknown: true,
        quantity_limits: [("items".into(), 7)].into(),
        ..AccountPolicy::default()
    };
    let limit = Amount::new(123, 456);
    let id = store
        .create_account_with_policy_in(&mut tx, "t", limit, None, policy.clone())
        .await
        .unwrap();
    let account = store.lock_account_in(&mut tx, "t", &id).await.unwrap();
    assert_eq!(account.id, id);
    assert_eq!(account.tenant, "t");
    assert_eq!(account.limit, limit);
    assert_eq!(account.policy, policy);
    assert_eq!(
        store.lock_account_in(&mut tx, "other", &id).await,
        Err(Error::PermissionDenied)
    );
    assert_eq!(
        store.lock_account_in(&mut tx, "t", "absent").await,
        Err(Error::NotFound)
    );
    // Failed reads roll back their savepoint without poisoning the outer transaction.
    let run = store
        .start_in(&mut tx, RunSpec::new("t", "locked", account.id, "input"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(store.account(&id).await, Err(Error::NotFound));
    assert_eq!(store.get(&run).await, Err(Error::NotFound));
    assert_eq!(store.queue_len().await.unwrap(), 0);
}

#[tokio::test]
async fn typed_account_lock_waits_for_outer_transaction_and_keeps_ancestor_order() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, _, store) = open().await;
    let parent = store
        .create_account("*", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let id = store
        .create_account("t", Amount::new(100, 100), Some(parent.clone()))
        .await
        .unwrap();
    let mut first = pool.begin().await.unwrap();
    let expected = store.lock_account_in(&mut first, "t", &id).await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *first)
        .await
        .unwrap();
    let mut second = pool.begin().await.unwrap();
    {
        let parent_read = store.lock_account_in(&mut second, "*", &parent);
        tokio::pin!(parent_read);
        tokio::select! {
            result = &mut parent_read => panic!("ancestor lock returned before rollback: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(60), wait_for_blocked_writer(&mut first, blocker)) => {
                result.expect("ancestor lookup must wait on the first transaction");
            }
        }
        first.rollback().await.unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(60), &mut parent_read)
                .await
                .unwrap()
                .unwrap()
                .id,
            parent
        );
    }
    // Release the ancestor lock before acquiring the complete chain again.
    second.commit().await.unwrap();
    let mut first = pool.begin().await.unwrap();
    store.lock_account_in(&mut first, "t", &id).await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *first)
        .await
        .unwrap();
    let mut third = pool.begin().await.unwrap();
    let read = store.lock_account_in(&mut third, "t", &id);
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => panic!("account lock returned before commit: {result:?}"),
        result = tokio::time::timeout(std::time::Duration::from_secs(60), wait_for_blocked_writer(&mut first, blocker)) => {
            result.expect("account lookup must wait on the first transaction");
        }
    }
    let run = store
        .start_in(
            &mut first,
            RunSpec::new("t", "after-lock", id.clone(), "input"),
        )
        .await
        .unwrap();
    first.commit().await.unwrap();
    assert_eq!(store.get(&run).await.unwrap().spec.account, id);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(60), &mut read)
            .await
            .unwrap()
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn atomic_child_admission_participates_in_host_transaction() {
    let _outcomes = runtrell::test_outcomes::guard();
    let (pool, _, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let parent = store
        .start(RunSpec::new("t", "parent", account.clone(), "parent"))
        .await
        .unwrap();
    let claim = store.claim(&parent, "worker", 0, 100).await.unwrap();
    let spec = RunSpec::new("t", "child", account, "child");
    let mut tx = pool.begin().await.unwrap();
    store.fail_next_write();
    assert_eq!(
        store
            .admit_child_in(&mut tx, &claim, "child-op", spec.clone(), 0)
            .await,
        Err(Error::Storage)
    );
    let child = store
        .admit_child_in(&mut tx, &claim, "child-op", spec.clone(), 0)
        .await
        .unwrap();
    assert_eq!(
        store
            .admit_child_in(&mut tx, &claim, "child-op", spec.clone(), 0)
            .await
            .unwrap(),
        child
    );
    assert_eq!(store.get(&child).await, Err(Error::NotFound));
    tx.rollback().await.unwrap();
    assert!(
        store
            .operation(&parent, "child-op")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.queue_len().await.unwrap(), 0);
    assert_eq!(store.slot_count(OperationKind::ChildRun).await.unwrap(), 0);
    let mut tx = pool.begin().await.unwrap();
    let child = store
        .admit_child_in(&mut tx, &claim, "child-op", spec.clone(), 0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        store
            .admit_child(&claim, "child-op", spec, 0)
            .await
            .unwrap(),
        child
    );
    assert_eq!(
        store.get(&child).await.unwrap().spec.parent,
        Some(parent.clone())
    );
    expect_operations(
        &parent,
        [OutcomeException::unsettled(
            "child-op",
            OperationKind::ChildRun,
            OperationState::Accepted,
        )],
    );
}

#[tokio::test]
async fn transcript_purge_commits_with_completion_after_the_reservation_settles() {
    let _outcomes = runtrell::test_outcomes::guard();
    use serde_json::{Value, json};
    let (pool, schema, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "purge", account.clone(), "private prompt");
    spec.transcript = TranscriptPolicy::PurgeOnSuccess;
    let run = store.start(spec.clone()).await.unwrap();
    let first = store.claim(&run, "first", 0, 10).await.unwrap();
    let active = store.get(&run).await.unwrap();
    store
        .checkpoint(
            &first,
            active.revision,
            Checkpoint {
                schema: 1,
                revision: active.revision,
                cursor: 7,
                messages: vec![Message::text("user", "private message")],
                payload: json!({"context":{"summary":"private summary"}}),
            },
            1,
        )
        .await
        .unwrap();
    let dispatch = DispatchRequest::new(
        "tool:0",
        OperationKind::Tool,
        "tool",
        json!({"args":"private arguments"}),
        Amount::new(10, 5),
    );
    let op = store.begin(&first, dispatch, 2).await.unwrap();
    store.mark_sent(&first, &op.id, 2).await.unwrap();
    store
        .record(&first, &op.id, runtrell_testkit::ambiguous_fixture(), 3)
        .await
        .unwrap();
    let completion = Completion {
        id: "accepted".into(),
        output: json!({"value":"private submission"}),
        receipt: ValidationReceipt {
            hash: digest(&json!({"value":"private submission"})),
            basis_revision: 0,
            config_version: spec.config_version.clone(),
            validator: spec.validator.clone(),
            validator_version: spec.validator_version.clone(),
            passed: true,
            repairable: false,
            diagnostics: vec![],
        },
    };
    assert_eq!(
        store.finalize(&first, completion.clone(), 4).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::new(10, 5)
    );
    let reopened = PgStore::connect(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let claim = reopened.claim(&run, "successor", 10, 100).await.unwrap();
    let body = ExternalResult::Applied {
        physical_evidence: None,
        output: json!({"output":"private tool output"}),
        usage: Usage::measured(2, 3, 1),
        external_id: None,
    };
    assert_eq!(
        reopened.record(&first, &op.id, body.clone(), 11).await,
        Err(Error::OwnershipLost)
    );
    assert_eq!(
        reopened.late_results(&claim, 11).await.unwrap()[0].result,
        body
    );
    reopened
        .record(&claim, &op.id, body.clone(), 11)
        .await
        .unwrap();
    let before = reopened.account(&account).await.unwrap();
    assert_eq!(before.reserved, Amount::default());
    let mut tx = pool.begin().await.unwrap();
    reopened
        .finalize_in(&mut tx, &claim, completion.clone(), 12)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        reopened
            .get(&run)
            .await
            .unwrap()
            .checkpoint
            .unwrap()
            .payload
            .to_string()
            .contains("private summary")
    );
    reopened
        .finalize(&claim, completion.clone(), 13)
        .await
        .unwrap();
    reopened.finalize(&claim, completion, 13).await.unwrap();
    assert_eq!(
        reopened.find_request(&spec).await.unwrap(),
        Some(run.clone())
    );
    let mut changed = spec;
    changed.input = String::new();
    assert_eq!(reopened.start(changed).await, Err(Error::Conflict));
    let terminal = reopened.get(&run).await.unwrap();
    assert_eq!(terminal.state, RunState::Terminal(Terminal::Succeeded));
    assert!(terminal.transcript_purged());
    assert!(terminal.checkpoint.is_none());
    assert_eq!(terminal.transcript_purge.unwrap().at, Some(13));
    let raw: Value = sqlx::query_scalar(&format!(
        "SELECT to_jsonb(r) FROM {schema}.runs r WHERE id=$1"
    ))
    .bind(&run.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!raw.to_string().contains("private"));
    let attempts = reopened.list_operations(&run).await.unwrap();
    assert_eq!(attempts[0].finished_at, Some(11));
    assert!(
        matches!(&attempts[0].result, Some(ExternalResult::Applied { usage, output:Value::Null, .. }) if usage.input == Some(2) && usage.output == Some(3))
    );
    let late = reopened.late_results(&claim, 13).await.unwrap();
    assert_eq!(late.len(), 1);
    assert_eq!(late[0].observed_at, 11);
    assert!(matches!(
        &late[0].result,
        ExternalResult::Applied {
            output: Value::Null,
            ..
        }
    ));
    assert_eq!(
        reopened.record(&first, &op.id, body, 14).await,
        Err(Error::Closed)
    );
    assert!(
        !serde_json::to_string(&attempts)
            .unwrap()
            .contains("private")
    );
    assert_eq!(reopened.account(&account).await.unwrap(), before);
}

#[tokio::test]
async fn unsuccessful_terminal_transcript_contract() {
    let (_, _, store) = open().await;
    runtrell_testkit::transcript_contracts::unsuccessful_transcript_purge(
        &store,
        TranscriptPolicy::PurgeOnTerminal,
    )
    .await;
    runtrell_testkit::transcript_contracts::pending_work_retains_transcript(
        &store,
        TranscriptPolicy::PurgeOnTerminal,
    )
    .await;
    let store = std::sync::Arc::new(store);
    runtrell_testkit::transcript_contracts::body_storage_limits_end_run(store.clone()).await;
    runtrell_testkit::settlement_contracts::image_storage_limit(store).await;
}

#[tokio::test]
async fn failure_only_transcript_contract() {
    use runtrell::data::{DataStore, StoragePolicy};

    let (pool, schema, store) = open().await;
    let child =
        runtrell_testkit::transcript_contracts::failure_only_transcript_policy(&store).await;
    store
        .erase_run(&child, &DataStore::memory(StoragePolicy::default()), 101)
        .await
        .unwrap();
    assert!(matches!(store.get(&child).await, Err(Error::Closed)));
    let output_removed: bool = sqlx::query_scalar(&format!(
        "SELECT output IS NULL FROM {schema}.runs WHERE tenant=$1 AND id=$2"
    ))
    .bind(&child.tenant)
    .bind(&child.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(output_removed);
}

#[tokio::test]
async fn storage_byte_limit_rolls_back_the_body_and_ends_the_run() {
    for path in [
        "admission",
        "checkpoint",
        "result",
        "output",
        "unsent",
        "proven-unsent",
    ] {
        let (pool, schema, store) = open().await;
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION {schema}.reject_body() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'body full' USING ERRCODE='53400'; END $$;
             CREATE FUNCTION {schema}.reject_body_columns_at_close() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'terminal write targeted body columns'; END $$;
             CREATE TRIGGER reject_body_columns_at_close
             BEFORE UPDATE OF checkpoint,spec,request_spec,phase,output,receipt ON {schema}.runs
             FOR EACH ROW WHEN (
                 NEW.state->>'Terminal' = 'StorageByteLimit' AND OLD.state IS DISTINCT FROM NEW.state
             ) EXECUTE FUNCTION {schema}.reject_body_columns_at_close();"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let sql = match path {
            "checkpoint" => format!(
                "CREATE TRIGGER reject_body BEFORE UPDATE OF checkpoint ON {schema}.runs FOR EACH ROW
                 WHEN (OLD.checkpoint IS NOT NULL AND NEW.checkpoint IS DISTINCT FROM OLD.checkpoint)
                 EXECUTE FUNCTION {schema}.reject_body()"
            ),
            "unsent" | "proven-unsent" => format!(
                "CREATE TRIGGER reject_body BEFORE UPDATE OF checkpoint ON {schema}.runs FOR EACH ROW
                 WHEN (NEW.checkpoint IS NOT NULL) EXECUTE FUNCTION {schema}.reject_body()"
            ),
            "output" => format!(
                "CREATE TRIGGER reject_body BEFORE UPDATE OF output ON {schema}.runs FOR EACH ROW
                 WHEN (NEW.output IS NOT NULL) EXECUTE FUNCTION {schema}.reject_body()"
            ),
            "admission" => format!(
                "CREATE TRIGGER reject_body BEFORE INSERT ON {schema}.attempts FOR EACH ROW
                 EXECUTE FUNCTION {schema}.reject_body()"
            ),
            _ => format!(
                "CREATE TRIGGER reject_body BEFORE UPDATE OF result ON {schema}.attempts FOR EACH ROW
                 WHEN (NEW.result IS NOT NULL) EXECUTE FUNCTION {schema}.reject_body()"
            ),
        };
        sqlx::raw_sql(&sql).execute(&pool).await.unwrap();
        let account = store
            .create_account("t", Amount::new(1000, 1000), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", "quota", account.clone(), "run body");
        if path != "output" {
            spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        }
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
        let clock = runtrell_testkit::TestClock::default();
        let unsent = matches!(path, "unsent" | "proven-unsent");
        if unsent {
            let mut request = DispatchRequest::new(
                "unsent",
                OperationKind::Tool,
                "tool",
                json!("saved attempt input"),
                Amount::new(10, 0),
            );
            request.scope = Some("scope".into());
            request.recovery_until = Some(90);
            let op = store.begin(&claim, request, 0).await.unwrap();
            if path == "proven-unsent" {
                store.mark_sent(&claim, &op.id, 0).await.unwrap();
                store
                    .record(
                        &claim,
                        &op.id,
                        ExternalResult::operation_unknown(
                            op.id.clone(),
                            op.request.attempt,
                            OperationBoundary::DispatchInterrupted,
                        ),
                        0,
                    )
                    .await
                    .unwrap();
                store
                    .proven_unsent(&claim, &op.id, "scope", 0)
                    .await
                    .unwrap();
                assert!(
                    store.list_operations(&run).await.unwrap()[0]
                        .result
                        .is_some()
                );
            }
            sqlx::raw_sql(&format!(
                "CREATE TRIGGER reject_attempt_result
                 BEFORE UPDATE OF result,unsettled_result,usage_observations ON {schema}.attempts
                 FOR EACH ROW EXECUTE FUNCTION {schema}.reject_body()"
            ))
            .execute(&pool)
            .await
            .unwrap();
        }
        let model =
            runtrell_testkit::FakeModel::scripted(vec![runtrell_testkit::FakeModel::decision(
                json!({"decision":"keep"}),
            )]);
        let runtime = Runtime {
            store: std::sync::Arc::new(store.clone()),
            model: model.clone(),
            tools: Vec::<runtrell_testkit::BusinessTool>::new(),
            policy: runtrell_testkit::FakePolicy::default(),
            clock,
            validator: std::sync::Arc::new(runtrell_testkit::DecisionValidator::default()),
            finalizer: std::sync::Arc::new(runtrell_testkit::DecisionFinalizer),
        };
        let record = runtime.drive(&claim).await.unwrap();
        assert_eq!(record.state, RunState::Terminal(Terminal::StorageByteLimit));
        assert!(!record.transcript_purged());
        assert_eq!(record.checkpoint.is_some(), !unsent);
        let attempts = store.list_operations(&run).await.unwrap();
        assert!(attempts.len() <= 1);
        if path == "admission" {
            assert!(attempts.is_empty());
            assert!(model.requests.lock().unwrap().is_empty());
        }
        if path == "result" {
            assert_eq!(model.requests.lock().unwrap().len(), 1);
            assert_eq!(attempts.len(), 1);
            assert!(attempts[0].result.is_none());
            assert!(!attempts[0].settled);
        }
        if path == "output" {
            assert!(record.output.is_none());
            assert_eq!(record.settlement, Progress::Confirmed);
            assert!(attempts.iter().all(|op| op.settled));
        }
        if unsent {
            assert!(model.requests.lock().unwrap().is_empty());
            assert_eq!(attempts.len(), 1);
            assert!(attempts[0].settled);
            assert!(attempts[0].result_metadata_only);
            assert_eq!(
                store.account(&account).await.unwrap().reserved,
                Amount::default()
            );
        }
        assert_eq!(store.check(&claim, 1, true).await, Err(Error::Closed));
        if path == "proven-unsent" {
            use runtrell::data::{DataStore, StoragePolicy};
            let query = format!(
                "SELECT jsonb_build_array(result, control_result, unsettled_result, usage_observations)
                 FROM {schema}.attempts WHERE tenant=$1 AND run_id=$2"
            );
            let copies = || {
                sqlx::query_scalar::<_, serde_json::Value>(&query)
                    .bind(&run.tenant)
                    .bind(&run.id)
                    .fetch_one(&pool)
            };
            let before = copies().await.unwrap();
            assert!(before[0].get("Ambiguous").is_some());
            let mut accounting = before[1].clone();
            assert!(accounting["Failed"]["code"].is_string());
            accounting["Failed"]["code"] = json!("erased");
            let budget_before = store.account(&account).await.unwrap();
            sqlx::query(&format!(
                "DROP TRIGGER reject_attempt_result ON {schema}.attempts"
            ))
            .execute(&pool)
            .await
            .unwrap();
            store
                .erase_run(
                    &run,
                    &DataStore::memory(StoragePolicy::default()),
                    claim.lease_until,
                )
                .await
                .unwrap();
            assert_eq!(copies().await.unwrap(), json!([accounting, null, null, []]));
            assert_eq!(store.account(&account).await.unwrap(), budget_before);
        }
    }
}

#[tokio::test]
async fn storage_sqlstates_distinguish_byte_limits_and_transient_locks() {
    let (pool, _, _) = open().await;
    for (code, expected) in [
        ("53400", Error::StorageByteLimit),
        ("55P03", Error::TransientStorage),
    ] {
        let error = sqlx::query(&format!(
            "DO $$ BEGIN RAISE EXCEPTION 'test error' USING ERRCODE='{code}'; END $$"
        ))
        .execute(&pool)
        .await
        .unwrap_err();
        assert_eq!(
            runtrell_postgres::storage_error("test adapter write", error),
            expected
        );
    }
}

#[tokio::test]
async fn unsuccessful_purge_and_host_writes_share_the_terminal_transaction() {
    let (pool, schema, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "host-close", account, "private input");
    spec.transcript = TranscriptPolicy::PurgeOnTerminal;
    let run = store.start(spec).await.unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let terminal = Terminal::Failed("host failure".into());
    for commit in [false, true] {
        let mut tx = pool.begin().await.unwrap();
        store
            .terminate_in(&mut tx, &claim, terminal.clone(), 1)
            .await
            .unwrap();
        let (state, input, original_input): (serde_json::Value, String, String) = sqlx::query_as(&format!(
            "SELECT state, spec->>'input', request_spec->>'input' FROM {schema}.runs WHERE id=$1"
        ))
        .bind(&run.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(state, json!(RunState::Terminal(terminal.clone())));
        assert!(input.is_empty() && original_input.is_empty());
        sqlx::query(&format!(
            "INSERT INTO {schema}.host_records VALUES ('closed',$1)"
        ))
        .bind(&run.id)
        .execute(&mut *tx)
        .await
        .unwrap();
        if commit {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let saved = store.get(&run).await.unwrap();
        assert_eq!(saved.transcript_purged(), commit);
        if !commit {
            assert_eq!(saved.spec.input, "private input");
            assert_eq!(saved.state, RunState::Running);
        }
    }
}

#[tokio::test]
async fn unreclaimed_execution_blocks_purge_without_blocking_termination() {
    use runtrell::execution::{ExecutionLedger, ExecutionRecord, ExecutionRequest};

    let (_, _, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "execution", account, "run body");
    spec.transcript = TranscriptPolicy::PurgeOnTerminal;
    let run = store.start(spec).await.unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let context = ToolContext {
        claim: claim.clone(),
        operation: "execution".into(),
        principal: "host".into(),
        attempt: 1,
        deadline: None,
        permission: "execute".into(),
        additional_permissions: vec![],
        account_binding: "host".into(),
        managed_send: None,
        recovery_proof: None,
    };
    let intent = ExecutionRecord::intent(&context, ExecutionRequest::process("test-only", vec![]));
    let saved = ExecutionLedger::insert(&store, intent).await.unwrap();
    store
        .terminate(&claim, Terminal::DeadlineReached, 1)
        .await
        .unwrap();
    let terminal = RunStore::get(&store, &run).await.unwrap();
    assert_eq!(
        terminal.state,
        RunState::Terminal(Terminal::DeadlineReached)
    );
    assert!(!terminal.transcript_purged());
    assert_eq!(terminal.spec.input, "run body");
    assert_eq!(
        store.terminate_at_reservation(&claim, 100).await,
        Err(Error::Pending("execution not reclaimed".into()))
    );
    assert_eq!(RunStore::get(&store, &run).await.unwrap(), terminal);
    assert_eq!(
        ExecutionLedger::get(&store, &run, &context.operation)
            .await
            .unwrap(),
        saved
    );
}

#[tokio::test]
async fn full_body_store_allows_cancellation_handoff_takeover_and_erasure() {
    use runtrell::data::{DataStore, StoragePolicy};

    let (pool, schema, store) = open().await;
    for path in ["handoff", "takeover", "cancel"] {
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", path, account.clone(), "body");
        spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        let mut tx = pool.begin().await.unwrap();
        let run = store
            .start_service_in(&mut tx, spec, "test", 0)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let claim = store.claim_next("first", 0, 10).await.unwrap().unwrap();
        assert_eq!(claim.run, run);
        if path != "cancel" {
            store
                .begin(
                    &claim,
                    DispatchRequest::new(
                        "unsent",
                        OperationKind::Tool,
                        "test",
                        json!("attempt body"),
                        Amount::new(5, 5),
                    ),
                    1,
                )
                .await
                .unwrap();
        }
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION {schema}.reject_growth() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'body full' USING ERRCODE='53400'; END $$;
             CREATE TRIGGER reject_checkpoint BEFORE UPDATE OF checkpoint ON {schema}.runs
             FOR EACH ROW WHEN (NEW.checkpoint IS NOT NULL)
             EXECUTE FUNCTION {schema}.reject_growth();
             CREATE TRIGGER reject_result BEFORE UPDATE OF result ON {schema}.attempts
             FOR EACH ROW WHEN (
                 NEW.result IS NOT DISTINCT FROM OLD.result
                 OR coalesce(pg_column_size(NEW.result), 0) + coalesce(pg_column_size(NEW.control_result), 0)
                 > coalesce(pg_column_size(OLD.result), 0) + coalesce(pg_column_size(OLD.control_result), 0)
             ) EXECUTE FUNCTION {schema}.reject_growth();"
        ))
        .execute(&pool)
        .await
        .unwrap();
        if path != "cancel" {
            let growth = sqlx::query(&format!(
                "UPDATE {schema}.attempts SET result=jsonb_build_object('body', repeat('x', 4096))
                 WHERE tenant=$1 AND run_id=$2"
            ))
            .bind(&run.tenant)
            .bind(&run.id)
            .execute(&pool)
            .await
            .unwrap_err();
            assert_eq!(
                growth.as_database_error().unwrap().code().as_deref(),
                Some("53400")
            );
        }
        if path == "cancel" {
            store.cancel_claim(&claim, "stop", 2).await.unwrap();
            let record = store.get(&run).await.unwrap();
            assert_eq!(
                record.state,
                RunState::Terminal(Terminal::Cancelled("stop".into()))
            );
            assert!(record.transcript_purged() && record.checkpoint.is_none());
            store.handoff(&claim, "cancelled", 2, 2).await.unwrap();
        } else {
            // A sent outstanding attempt makes this terminal Run eligible for
            // reconciliation after lease expiry.
            let sent = if path == "takeover" {
                let sent = store
                    .begin(
                        &claim,
                        DispatchRequest::new(
                            "sent",
                            OperationKind::Tool,
                            "test",
                            json!("request"),
                            Amount::new(5, 5),
                        ),
                        1,
                    )
                    .await
                    .unwrap();
                store.mark_sent(&claim, &sent.id, 1).await.unwrap();
                Some(sent)
            } else {
                None
            };
            store
                .terminate(&claim, Terminal::StorageByteLimit, 2)
                .await
                .unwrap();
            if let Some(sent) = sent {
                let replacement = store.claim_next("second", 10, 20).await.unwrap().unwrap();
                assert_eq!(replacement.run, run);
                assert!(replacement.generation > claim.generation);
                assert_eq!(
                    store.account(&account).await.unwrap().reserved,
                    Amount::new(5, 5)
                );
                let usage = Usage::measured(1, 2, 3);
                store
                    .observe_usage_receipt(&replacement, &sent.id, usage, 11)
                    .await
                    .unwrap();
                store
                    .settle_storage_limit(&replacement, &sent.id, 11)
                    .await
                    .unwrap();
                store
                    .cleanup(&replacement, Progress::Confirmed, Progress::Confirmed, 11)
                    .await
                    .unwrap();
                store
                    .handoff(&replacement, "settled", 11, 11)
                    .await
                    .unwrap();
            } else {
                store.handoff(&claim, "limited", 2, 2).await.unwrap();
            }
            assert_eq!(
                store.get(&run).await.unwrap().state,
                RunState::Terminal(Terminal::StorageByteLimit)
            );
        }
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::default()
        );
        store
            .erase_run(&run, &DataStore::memory(StoragePolicy::default()), 32)
            .await
            .unwrap();
        assert_eq!(
            store.erasure_status(&run).await.unwrap(),
            Some(runtrell_postgres::RunErasureState::Done)
        );
        assert_eq!(store.service_metrics(32).await.unwrap().run_slots, 0);
        sqlx::raw_sql(&format!(
            "DROP TRIGGER reject_checkpoint ON {schema}.runs;
             DROP TRIGGER reject_result ON {schema}.attempts;
             DROP FUNCTION {schema}.reject_growth();"
        ))
        .execute(&pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn full_attempt_store_allows_cancellation_and_readmission_after_release() {
    let mut outcomes = Vec::new();
    for cancel in [true, false] {
        let (pool, schema, store) = open().await;
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", "released", account.clone(), "body");
        spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        let mut tx = pool.begin().await.unwrap();
        let run = store
            .start_service_in(&mut tx, spec, "test", 0)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let claim = store.claim_next("worker", 0, 10).await.unwrap().unwrap();
        let request = DispatchRequest::new(
            "unsent",
            OperationKind::Tool,
            "test",
            json!("input"),
            Amount::new(5, 5),
        );
        let attempt = store.begin(&claim, request.clone(), 1).await.unwrap();
        store
            .abort_unsent_at_limit(&claim, &attempt.id, 2, CloseReason::WorkerStopped)
            .await
            .unwrap();
        assert!(store.list_operations(&run).await.unwrap()[0].released_by_worker());
        reject_attempt_body_writes(&pool, &schema, false).await;

        let outcome = if cancel {
            async {
                store.cancel_claim(&claim, "stop", 3).await?;
                let record = store.get(&run).await?;
                assert_eq!(
                    record.state,
                    RunState::Terminal(Terminal::Cancelled("stop".into()))
                );
                assert!(record.transcript_purged());
                assert_eq!(store.account(&account).await?.reserved, Amount::default());
                Ok(())
            }
            .await
        } else {
            async {
                let readmitted = store.begin(&claim, request, 3).await?;
                assert_eq!(readmitted.id, attempt.id);
                assert_eq!(readmitted.state, OperationState::Intent);
                assert!(readmitted.result.is_none() && !readmitted.settled);
                assert_eq!(store.account(&account).await?.reserved, Amount::new(5, 5));
                Ok(())
            }
            .await
        };
        outcomes.push(outcome);
    }
    assert_eq!(
        outcomes,
        [Ok::<(), Error>(()), Ok(())],
        "cancellation, readmission"
    );
}

async fn reject_attempt_body_writes(pool: &sqlx::PgPool, schema: &str, unchanged_only: bool) {
    sqlx::query(&format!(
        "CREATE FUNCTION {schema}.reject_attempt_body() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'attempt body full' USING ERRCODE='53400'; END $$"
    ))
    .execute(pool)
    .await
    .unwrap();
    for column in ["result", "unsettled_result", "usage_observations"] {
        let condition = if unchanged_only {
            format!("WHEN (NEW.{column} IS NOT DISTINCT FROM OLD.{column})")
        } else {
            String::new()
        };
        sqlx::query(&format!(
            "CREATE TRIGGER reject_unchanged_{column}
             BEFORE UPDATE OF {column} ON {schema}.attempts
             FOR EACH ROW {condition} EXECUTE FUNCTION {schema}.reject_attempt_body()"
        ))
        .execute(pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn attempt_transitions_update_only_changed_body_columns() {
    use runtrell::data::{DataStore, StoragePolicy};

    for path in [
        "settlement",
        "terminal",
        "release",
        "reproof",
        "cancel",
        "readmission",
        "erasure",
    ] {
        for has_body in [false, true] {
            let (pool, schema, store) = open().await;
            let account = store
                .create_account("t", Amount::new(100, 100), None)
                .await
                .unwrap();
            let mut spec = RunSpec::new("t", path, account.clone(), "body");
            if path == "cancel" {
                spec.transcript = TranscriptPolicy::PurgeOnTerminal;
            }
            let mut tx = pool.begin().await.unwrap();
            let run = store
                .start_service_in(&mut tx, spec, "test", 0)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let claim = store.claim_next("worker", 0, 20).await.unwrap().unwrap();
            let mut request = DispatchRequest::new(
                "attempt",
                OperationKind::Tool,
                "test",
                json!("input"),
                Amount::new(5, 5),
            );
            request.scope = Some("scope".into());
            request.recovery_until = Some(90);
            let op = store.begin(&claim, request.clone(), 1).await.unwrap();
            if has_body || matches!(path, "settlement" | "reproof") {
                store.mark_sent(&claim, &op.id, 2).await.unwrap();
            }
            if has_body {
                store
                    .record(
                        &claim,
                        &op.id,
                        ExternalResult::operation_unknown(
                            op.id.clone(),
                            op.request.attempt,
                            OperationBoundary::DispatchInterrupted,
                        ),
                        3,
                    )
                    .await
                    .unwrap();
                if !matches!(path, "settlement" | "reproof") {
                    store
                        .proven_unsent(&claim, &op.id, "scope", 4)
                        .await
                        .unwrap();
                }
            }
            match path {
                "settlement" => {
                    let usage = Usage::measured(1, 2, 3);
                    if has_body {
                        store
                            .observe_result(
                                &claim,
                                &op.id,
                                ExternalResult::Applied {
                                    physical_evidence: None,
                                    output: json!("saved response"),
                                    usage: usage.clone(),
                                    external_id: None,
                                },
                                4,
                            )
                            .await
                            .unwrap();
                    }
                    store
                        .observe_usage_receipt(&claim, &op.id, usage, 5)
                        .await
                        .unwrap();
                }
                "cancel" | "readmission" | "erasure" => {
                    store
                        .abort_unsent_at_limit(&claim, &op.id, 5, CloseReason::WorkerStopped)
                        .await
                        .unwrap();
                }
                _ => {}
            }
            if path == "erasure" {
                store
                    .terminate(&claim, Terminal::StorageByteLimit, 6)
                    .await
                    .unwrap();
            }
            let body_query = format!(
                "SELECT jsonb_build_array(result,unsettled_result,usage_observations)
                 FROM {schema}.attempts WHERE id=$1"
            );
            let bodies = || {
                sqlx::query_scalar::<_, serde_json::Value>(&body_query)
                    .bind(&op.id)
                    .fetch_one(&pool)
            };
            let empty = json!([null, null, []]);
            let before = bodies().await.unwrap();
            assert_eq!(before != empty, has_body, "{path}");
            let control_query = format!("SELECT control_result FROM {schema}.attempts WHERE id=$1");
            let control_result = || {
                sqlx::query_scalar::<_, Option<serde_json::Value>>(&control_query)
                    .bind(&op.id)
                    .fetch_one(&pool)
            };
            let accounting_before = if path == "erasure" {
                Some((
                    store.account(&account).await.unwrap(),
                    control_result().await.unwrap().unwrap(),
                ))
            } else {
                None
            };
            reject_attempt_body_writes(&pool, &schema, true).await;

            let result = match path {
                "settlement" => store.settle_storage_limit(&claim, &op.id, 7).await,
                "terminal" => store.terminate(&claim, Terminal::StorageByteLimit, 7).await,
                "release" => store
                    .abort_unsent_at_limit(&claim, &op.id, 7, CloseReason::WorkerStopped)
                    .await
                    .map(|_| ()),
                "reproof" => store.proven_unsent(&claim, &op.id, "scope", 7).await,
                "cancel" => store.cancel_claim(&claim, "stop", 7).await,
                "readmission" => store.begin(&claim, request, 7).await.map(|readmitted| {
                    assert_eq!(readmitted.id, op.id);
                }),
                "erasure" => {
                    store
                        .erase_run(
                            &run,
                            &DataStore::memory(StoragePolicy::default()),
                            claim.lease_until,
                        )
                        .await
                }
                _ => unreachable!(),
            };
            assert_eq!(result, Ok(()), "{path}, stored body: {has_body}");
            let after = bodies().await.unwrap();
            if let Some((budget_before, mut accounting)) = accounting_before {
                assert_eq!(accounting["Failed"]["code"], "WORKER_STOPPED_BEFORE_SEND");
                accounting["Failed"]["code"] = json!("erased");
                assert_eq!(after, json!([accounting, null, []]));
                assert_eq!(control_result().await.unwrap(), None);
                assert_eq!(store.account(&account).await.unwrap(), budget_before);
            } else if matches!(path, "cancel" | "readmission") {
                assert_eq!(after, empty, "{path}");
            } else {
                assert_eq!(after, before, "{path}");
            }

            match path {
                "settlement" => {
                    let account = store.account(&account).await.unwrap();
                    assert_eq!(account.reserved, Amount::default());
                    assert_eq!(account.used, Amount::new(3, 3));
                    assert_eq!(
                        store.list_operations(&run).await.unwrap()[0].state,
                        OperationState::StorageByteLimit
                    );
                }
                "terminal" => {
                    assert_eq!(
                        store.get(&run).await.unwrap().state,
                        RunState::Terminal(Terminal::StorageByteLimit)
                    );
                    assert_eq!(
                        store.account(&account).await.unwrap().reserved,
                        Amount::default()
                    );
                }
                "release" => {
                    assert!(store.list_operations(&run).await.unwrap()[0].released_by_worker());
                    assert_eq!(
                        store.account(&account).await.unwrap().reserved,
                        Amount::default()
                    );
                }
                "reproof" => {
                    let attempts = store.list_operations(&run).await.unwrap();
                    assert_eq!(attempts[0].replay_proof_generation, Some(claim.generation));
                    assert_eq!(
                        store.account(&account).await.unwrap().reserved,
                        Amount::new(5, 5)
                    );
                }
                "cancel" => {
                    let record = store.get(&run).await.unwrap();
                    assert_eq!(
                        record.state,
                        RunState::Terminal(Terminal::Cancelled("stop".into()))
                    );
                    assert!(record.transcript_purged());
                }
                "readmission" => {
                    assert_eq!(
                        store.list_operations(&run).await.unwrap()[0].state,
                        OperationState::Intent
                    );
                    assert_eq!(
                        store.account(&account).await.unwrap().reserved,
                        Amount::new(5, 5)
                    );
                }
                "erasure" => {
                    assert_eq!(
                        store.erasure_status(&run).await.unwrap(),
                        Some(runtrell_postgres::RunErasureState::Done)
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}

#[tokio::test]
async fn reinitialization_preserves_purged_transcript_and_request_index() {
    let (pool, schema, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "purged", account, "input");
    spec.transcript = TranscriptPolicy::PurgeOnTerminal;
    let run = store.start(spec.clone()).await.unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    store.cancel_claim(&claim, "stop", 1).await.unwrap();

    for _ in 0..2 {
        let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        let record = store.get(&run).await.unwrap();
        assert!(record.transcript_purged());
        assert!(record.checkpoint.is_none());
        assert_eq!(store.find_request(&spec).await.unwrap(), Some(run.clone()));
    }
}

#[tokio::test]
async fn image_response_after_lease_expiry() {
    for has_body in [false, true] {
        let (pool, schema, store) = open().await;
        reject_attempt_body_writes(&pool, &schema, true).await;
        runtrell_testkit::settlement_contracts::image_response_after_lease_expiry_with_prior_result(
            std::sync::Arc::new(store),
            has_body,
        )
        .await;
    }
}

#[tokio::test]
async fn image_storage_limit_terminal_retry() {
    let (pool, schema, store) = open().await;
    sqlx::raw_sql(&format!(
        "CREATE SEQUENCE {schema}.terminal_writes;
         CREATE FUNCTION {schema}.fail_first_terminal_write() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN
             IF nextval('{schema}.terminal_writes') = 1 THEN
                 RAISE EXCEPTION 'terminal write interrupted' USING ERRCODE='55P03';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER fail_first_terminal_write BEFORE UPDATE OF state ON {schema}.runs
         FOR EACH ROW WHEN (NEW.state->>'Terminal' = 'StorageByteLimit')
         EXECUTE FUNCTION {schema}.fail_first_terminal_write();"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let store = std::sync::Arc::new(store);
    runtrell_testkit::settlement_contracts::image_storage_limit_terminal_retry_with(
        store.clone(),
        store,
    )
    .await;
}

#[tokio::test]
async fn image_storage_fault_matrix() {
    let (_, _, store) = open().await;
    runtrell_testkit::settlement_contracts::image_storage_fault_matrix(std::sync::Arc::new(store))
        .await;
}

#[tokio::test]
async fn storage_limit_preserves_adapter_usage_validation() {
    let (_, _, store) = open().await;
    runtrell_testkit::settlement_contracts::storage_limit_preserves_adapter_usage_validation(
        &store,
    )
    .await;
}

#[tokio::test]
async fn initialization_does_not_exclude_attempt_readers() {
    let (pool, schema, _store) = open().await;
    let mut reader = pool.begin().await.unwrap();
    sqlx::query(&format!(
        "LOCK TABLE {schema}.attempts IN ACCESS SHARE MODE"
    ))
    .execute(&mut *reader)
    .await
    .unwrap();
    PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    reader.rollback().await.unwrap();
}

#[tokio::test]
async fn initialization_does_not_exclude_attempt_writers() {
    let (pool, schema, store) = open().await;
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "initialize", account, "input"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let attempt = store
        .begin(
            &claim,
            DispatchRequest::new(
                "attempt",
                OperationKind::Tool,
                "test",
                json!({}),
                Amount::new(5, 5),
            ),
            1,
        )
        .await
        .unwrap();
    // Hold the attempt writer's table and row locks across initialization.
    let mut writer = pool.begin().await.unwrap();
    let updated = sqlx::query(&format!(
        "UPDATE {schema}.attempts SET send_worker = send_worker WHERE id = $1"
    ))
    .bind(&attempt.id)
    .execute(&mut *writer)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1);

    PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    writer.rollback().await.unwrap();
}
