// SPDX-License-Identifier: Apache-2.0
mod support;
#[test]
fn images_normal_loop_and_saved_result_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::image_contracts::workflow(
        std::sync::Arc::new(support::TestPg::default()),
        runtrell::data::DataStore::memory(runtrell::data::StoragePolicy::default()),
    ));
}
#[test]
fn images_paid_validation_failure_and_unknown_usage() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::image_contracts::billed_failures(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
macro_rules! suite {
    () => {
        mod runtime {
            include!("suite/runtime.rs");
        }
        mod fences {
            include!("suite/fences.rs");
        }
        mod recovery {
            include!("suite/recovery.rs");
        }
        mod retry {
            include!("suite/retry.rs");
        }
    };
}
mod memory {
    use super::support::block_on;
    use runtrell::memory::MemoryStore;
    use runtrell_testkit::runtime;
    suite!();
}
mod postgres {
    use super::support::{TestPg as MemoryStore, block_on};
    use runtrell::*;
    use runtrell_testkit::*;
    use std::sync::Arc;
    fn runtime(
        store: Arc<MemoryStore>,
        model: FakeModel,
        tools: Vec<BusinessTool>,
    ) -> Runtime<
        MemoryStore,
        FakeModel,
        BusinessTool,
        FakePolicy,
        TestClock,
        DecisionValidator,
        DecisionFinalizer,
    > {
        Runtime {
            store,
            model,
            tools,
            policy: FakePolicy::default(),
            clock: TestClock::default(),
            validator: std::sync::Arc::new(DecisionValidator::default()),
            finalizer: std::sync::Arc::new(DecisionFinalizer),
        }
    }
    suite!();
}

#[test]
fn selectable_account_policies() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::policies(
        &support::TestPg::default(),
    ));
}
#[test]
fn budget_settlement_finalization_and_billed_attempts() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::budget_contracts::settlement_and_finalization(&support::TestPg::default()),
    );
}
#[test]
fn run_reservation_policies() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::driver_policies(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
#[test]
fn host_priority_preserves_tenant_rotation() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::scheduling(
        &support::TestPg::default(),
    ));
}
#[test]
fn selectable_axes_and_ancestor_quantity_guarantees() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::axes(
        &support::TestPg::default(),
    ));
}
#[test]
fn tokenless_paid_tool_reserves_host_quantity() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::quantity_tool(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
#[test]
fn model_quote_race() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::model_quote_race(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
#[test]
fn preparation_and_physical_evidence() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::recovery_contracts::preparation_and_evidence(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}
#[test]
fn external_job_preparation() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::recovery_contracts::job_preparation(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}

#[test]
fn json_artifact_syntax_repairs_with_new_runtime() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::repair_contracts::json_artifact_repair_contract(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}

#[test]
fn validation_no_progress_survives_resume() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::repair_contracts::no_progress_contract(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
#[test]
fn disabled_no_progress_survives_resume() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::repair_contracts::no_progress_disabled_contract(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}
#[test]
fn artifact_content_defines_progress() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::repair_contracts::artifact_progress_contract(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}
#[test]
fn time_lease_and_deadline_boundaries() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::time_contracts::lease_and_deadline_boundaries(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}
#[test]
fn time_lease_overflow_is_refused() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::time_contracts::lease_overflow_is_refused(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}
#[test]
fn time_operation_deadline_is_now_plus_timeout_ms() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::time_contracts::operation_deadline_is_now_plus_timeout_ms(
            std::sync::Arc::new(support::TestPg::default()),
        ),
    );
}
#[test]
fn time_capacity_wait_default_is_sixty_seconds_in_ms() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::time_contracts::capacity_wait_default_is_sixty_seconds_in_ms(
            std::sync::Arc::new(support::TestPg::new(
                runtrell_testkit::time_contracts::one_model_slot(),
            )),
        ),
    );
}

#[test]
fn shared_budget_race() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::shared_budget_race(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}

#[test]
fn selected_account_shrink() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(runtrell_testkit::budget_contracts::selected_account_shrink(
        std::sync::Arc::new(support::TestPg::default()),
    ));
}

#[test]
fn slow_shared_account_selection() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::budget_contracts::slow_shared_account_selection(
            std::sync::Arc::new(support::TestPg::default()),
            10..u64::MAX,
        ),
    );
}

#[tokio::test]
async fn request_bound_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("request_bound_{}", uuid::Uuid::new_v4().simple());
    let pool = || async {
        runtrell_postgres::pool_options()
            .connect(&url)
            .await
            .unwrap()
    };
    let mut capacity = runtrell::Capacity::default();
    capacity.global.insert(runtrell::OperationKind::Model, 1);
    capacity.global.insert(runtrell::OperationKind::Tool, 1);
    capacity
        .global
        .insert(runtrell::OperationKind::Compaction, 1);
    let first = runtrell_postgres::PgStore::initialize(pool().await, &schema, capacity.clone())
        .await
        .unwrap();
    let successor = runtrell_postgres::PgStore::connect(pool().await, &schema, capacity)
        .await
        .unwrap();
    runtrell_testkit::budget_contracts::request_bound_recovery(
        std::sync::Arc::new(first),
        std::sync::Arc::new(successor),
        10..u64::MAX,
    )
    .await;
}

/// A settlement cut off by a row lock is left to the next claim.
#[tokio::test]
async fn cut_off_settlement_is_repeated_by_regular_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    use runtrell::{BudgetAuthority, OperationStore, RunStore};
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("cut_off_{}", uuid::Uuid::new_v4().simple());
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let mut capacity = runtrell::Capacity::default();
    capacity.global.insert(runtrell::OperationKind::Model, 1);
    let store = runtrell_postgres::PgStore::initialize(pool.clone(), &schema, capacity)
        .await
        .unwrap();
    let amount = runtrell::Amount::new(12, 100);
    let account = store.create_account("t", amount, None).await.unwrap();
    let request = runtrell::DispatchRequest::new(
        "send",
        runtrell::OperationKind::Model,
        "test",
        serde_json::json!({}),
        runtrell::Amount::new(12, 1),
    );
    let spec = |key| runtrell::RunSpec::new("t", key, account.clone(), "test");
    let run = store.start(spec("cut-off")).await.unwrap();
    let claim = store.claim(&run, "worker", 10, 50).await.unwrap();
    let attempt = store.begin(&claim, request.clone(), 10).await.unwrap();
    store
        .mark_pending_send(&claim, &attempt.id, None, 11, None)
        .await
        .unwrap();

    let mut lock = pool.begin().await.unwrap();
    sqlx::query(&format!("SELECT 1 FROM {schema}.runs FOR UPDATE"))
        .execute(&mut *lock)
        .await
        .unwrap();
    let cut = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        store.settle_expired(&run, 100),
    )
    .await;
    assert!(cut.is_err(), "the lock must hold the settlement back");
    lock.rollback().await.unwrap();
    assert_eq!(store.account(&account).await.unwrap().reserved.tokens, 12);

    store.claim(&run, "next", 100, 100).await.unwrap();
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        runtrell::Amount::default()
    );
    // The only Model permit is free again.
    let next = store.start(spec("after-cut-off")).await.unwrap();
    let claim = store.claim(&next, "worker", 100, 100).await.unwrap();
    let attempt = store.begin(&claim, request, 100).await.unwrap();
    store
        .mark_pending_send(&claim, &attempt.id, None, 100, None)
        .await
        .unwrap();
    store.abort_unsent(&claim, &attempt.id, 100).await.unwrap();
}

#[test]
fn rechecks_ancestor_after_validation_before_finalizer() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::budget_contracts::rechecks_ancestor_after_validation_before_finalizer(
            std::sync::Arc::new(support::TestPg::default()),
        ),
    );
}
#[test]
fn tool_lookup_preserves_the_observed_boundary() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(
        runtrell_testkit::recovery_contracts::tool_lookup_preserves_the_observed_boundary(
            std::sync::Arc::new(support::TestPg::default()),
        ),
    );
}

#[test]
fn evidence_stale_lookup_preserves_stronger_boundary() {
    support::block_on(
        runtrell_testkit::recovery_contracts::stale_lookup_preserves_stronger_boundary(
            std::sync::Arc::new(support::TestPg::default()),
        ),
    );
}

#[test]
fn evidence_observation_preserves_stronger_boundary() {
    support::block_on(
        runtrell_testkit::recovery_contracts::observation_preserves_stronger_boundary(
            std::sync::Arc::new(support::TestPg::default()),
        ),
    );
}

#[test]
fn evidence_observation_keeps_number_representation() {
    support::block_on(
        runtrell_testkit::recovery_contracts::observation_keeps_number_representation(
            &support::TestPg::default(),
        ),
    );
}

#[test]
fn evidence_accepted_tool_boundary() {
    support::block_on(
        runtrell_testkit::recovery_contracts::accepted_tool_boundary_evidence(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}

#[test]
fn evidence_failed_lookup_race() {
    support::block_on(
        runtrell_testkit::recovery_contracts::stale_lookup_preserves_failed(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}

#[test]
fn evidence_boundary_then_tool_acceptance() {
    support::block_on(
        runtrell_testkit::recovery_contracts::boundary_then_tool_acceptance(std::sync::Arc::new(
            support::TestPg::default(),
        )),
    );
}

#[tokio::test]
async fn budget_selection_uses_store_month() {
    let _outcomes = runtrell::test_outcomes::guard();
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let (start, end): (i64, i64) = sqlx::query_as(
        "SELECT (extract(epoch FROM month_start) * 1000)::bigint,
                (extract(epoch FROM month_start + interval '1 month') * 1000)::bigint
         FROM (SELECT date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') AS month_start) period",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let schema = format!("store_month_{}", uuid::Uuid::new_v4().simple());
    let store = runtrell_postgres::PgStore::initialize(pool, &schema, Default::default())
        .await
        .unwrap();
    runtrell_testkit::budget_contracts::budget_selection_uses_store_month(
        std::sync::Arc::new(store),
        u64::try_from(start).unwrap()..u64::try_from(end).unwrap(),
    )
    .await;
}
