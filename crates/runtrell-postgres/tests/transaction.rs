// SPDX-License-Identifier: Apache-2.0
use runtrell::test_outcomes::{OutcomeException, expect_operations};
use runtrell::*;
use runtrell_postgres::PgStore;
use runtrell_testkit::SendBody;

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
    let mut second = pool.begin().await.unwrap();
    {
        let parent_read = store.lock_account_in(&mut second, "*", &parent);
        tokio::pin!(parent_read);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut parent_read)
                .await
                .is_err()
        );
        first.rollback().await.unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut parent_read)
                .await
                .unwrap()
                .unwrap()
                .id,
            parent
        );
    }
    // A second transaction waiting on the same account can proceed after commit.
    let mut first = pool.begin().await.unwrap();
    let mut third = pool.begin().await.unwrap();
    // Release the ancestor lock before acquiring the complete chain again.
    second.commit().await.unwrap();
    store.lock_account_in(&mut first, "t", &id).await.unwrap();
    let read = store.lock_account_in(&mut third, "t", &id);
    tokio::pin!(read);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut read)
            .await
            .is_err()
    );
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
        tokio::time::timeout(std::time::Duration::from_secs(2), &mut read)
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
    let checkpoint = terminal.checkpoint.unwrap();
    assert!(checkpoint.messages.is_empty());
    assert_eq!(checkpoint.cursor, 7);
    assert_eq!(checkpoint.payload["transcript_purge"]["at"], 13);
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
