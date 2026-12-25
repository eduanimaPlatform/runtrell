// SPDX-License-Identifier: Apache-2.0
use runtrell::Capacity;
use runtrell_postgres::PgStore;
use runtrell_testkit::model_outcome_contracts::*;

use std::sync::Arc;

#[tokio::test]
async fn model_outcome_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("model_outcome_{}", uuid::Uuid::new_v4().simple());
    let connect = || async {
        let pool = runtrell_postgres::pool_options()
            .connect(&url)
            .await
            .unwrap();
        Arc::new(
            PgStore::initialize(pool, &schema, Capacity::default())
                .await
                .unwrap(),
        )
    };
    let first = connect().await;
    let second = connect().await;
    for case in [
        RecoveryCase::Disabled,
        RecoveryCase::Lookup,
        RecoveryCase::Replace,
        RecoveryCase::ReplaceWithSharedBudgetSwitch,
        RecoveryCase::ReplaceAndPurge,
        RecoveryCase::ReplaceAndPurgeWithSharedBudgetSwitch,
        RecoveryCase::ReplaceAndPurgeAfterOwnerSettlement,
        RecoveryCase::PurgeWithoutConsent,
        RecoveryCase::PurgeWithoutAncestorConsent,
        RecoveryCase::FailedReplacement,
        RecoveryCase::DelayedTakeover,
        RecoveryCase::UnqueryableReceipt,
        RecoveryCase::Budget,
        RecoveryCase::Deadline,
        RecoveryCase::Cancel,
        RecoveryCase::LostAgain,
    ] {
        recover_model_outcome(first.clone(), second.clone(), case).await;
    }
    superseded_reservation_accounting(first.as_ref(), || first.fail_next_write()).await;
    superseded_unknown_settlement(first.as_ref(), || first.fail_next_write()).await;
    tool_does_not_allow_outcome_replacement(first.as_ref()).await;
    runtrell_testkit::driver_contracts::stop_at_dispatch_body(first.clone(), second).await;
    model_http_rejection(first).await;
}

#[tokio::test]
async fn shared_budget_attempts() {
    let _outcomes = runtrell::test_outcomes::guard();
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("shared_budget_{}", uuid::Uuid::new_v4().simple());
    let connect = || async {
        let pool = runtrell_postgres::pool_options()
            .connect(&url)
            .await
            .unwrap();
        PgStore::initialize(pool, &schema, Capacity::default())
            .await
            .unwrap()
    };
    let first = connect().await;
    runtrell_testkit::budget_contracts::shared_budget_attempts(first, connect).await;
}
