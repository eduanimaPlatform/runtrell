// SPDX-License-Identifier: Apache-2.0
//! Owner settlement recovery on real PostgreSQL: a restarted store on an independent pool
//! sees the same operator-action wait and the single recorded settlement.
#[allow(dead_code)]
mod support;
use runtrell::*;
use runtrell_postgres::PgStore;
use runtrell_testkit::settlement_contracts;

use std::sync::Arc;

async fn two_stores() -> (Arc<PgStore>, Arc<PgStore>) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("settlement_{}", uuid::Uuid::new_v4().simple());
    let first = runtrell_postgres::pool_options()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    let store = Arc::new(
        PgStore::initialize(first, &schema, Capacity::default())
            .await
            .unwrap(),
    );
    let second = runtrell_postgres::pool_options()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    let restarted = Arc::new(
        PgStore::initialize(second, &schema, Capacity::default())
            .await
            .unwrap(),
    );
    (store, restarted)
}

#[test]
fn image_usage_operator_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, restarted) = two_stores().await;
        settlement_contracts::image_usage_operator_recovery(store, restarted).await;
    });
}
#[test]
fn partial_price_evidence_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, restarted) = two_stores().await;
        settlement_contracts::partial_price_evidence_recovery(store, restarted).await;
    });
}
#[test]
fn wait_follows_the_lookup_window() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, _) = two_stores().await;
        settlement_contracts::wait_follows_the_lookup_window(store).await;
    });
}

#[test]
fn initialize_adds_the_audit_column_to_an_existing_runtime_and_connect_requires_it() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
        let (store, _) = two_stores().await;
        let _ = store;
        let pool = runtrell_postgres::pool_options()
            .max_connections(2)
            .connect(&url)
            .await
            .unwrap();
        let schema = format!("settlement_{}", uuid::Uuid::new_v4().simple());
        PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        // A runtime created before the column existed.
        sqlx::query(&format!(
            "ALTER TABLE \"{schema}\".attempts DROP COLUMN recovery"
        ))
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            PgStore::connect(pool.clone(), &schema, Capacity::default())
                .await
                .err(),
            Some(Error::NotFound)
        );
        PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        PgStore::connect(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        // Re-running initialization is a no-op for the existing column.
        PgStore::initialize(pool, &schema, Capacity::default())
            .await
            .unwrap();
    });
}

#[test]
fn lost_reply_keeps_lookup_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, restarted) = two_stores().await;
        settlement_contracts::lost_reply_keeps_lookup_recovery(store, restarted).await;
    });
}

#[test]
fn settle_never_resumes() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, restarted) = two_stores().await;
        settlement_contracts::settle_never_resumes(store, restarted).await;
    });
}

#[test]
fn shared_allowance_consumption_is_durable_and_atomic() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (first, second) = two_stores().await;
        settlement_contracts::shared_allowance(first.as_ref(), second.as_ref()).await;
        use models::{AllowanceDebit, AllowanceLedger};
        let debit = AllowanceDebit {
            allowance: "fixture-money-quota".into(),
            scope: "account".into(),
            period: "2026-11".into(),
            receipt: "attempt".into(),
            quantity: u64::MAX,
            limit: u64::MAX,
        };
        first.fail_next_write();
        assert_eq!(first.consume_allowance(&debit).await, Err(Error::Storage));
        let mut next = AllowanceDebit {
            receipt: "successor".into(),
            ..debit.clone()
        };
        assert_eq!(second.consume_allowance(&next).await, Ok(u64::MAX));
        assert_eq!(first.consume_allowance(&debit).await, Ok(0));
        next.quantity = 1;
        assert_eq!(first.consume_allowance(&next).await, Err(Error::Conflict));
    });
}

#[test]
fn managed_allowance_settles_atomically_across_pools() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (first, second) = two_stores().await;
        settlement_contracts::managed_allowance_settlement(first.as_ref(), second.as_ref(), || {
            first.fail_next_write()
        })
        .await;
    });
}

#[test]
fn dependent_resource_extension_across_pools() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (first, second) = two_stores().await;
        settlement_contracts::dependent_resource_extension(first, second).await;
    });
}
