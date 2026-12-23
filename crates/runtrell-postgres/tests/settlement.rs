// SPDX-License-Identifier: Apache-2.0
//! Owner settlement recovery on real PostgreSQL: a restarted store on an independent pool
//! sees the same operator-action wait and the single recorded settlement.
use runtrell_testkit::SendBody;
#[allow(dead_code)]
mod support;
use runtrell::*;
use runtrell_postgres::PgStore;
use runtrell_testkit::settlement_contracts;

use std::sync::Arc;

async fn two_stores() -> (Arc<PgStore>, Arc<PgStore>) {
    stores_with_capacity(Capacity::default()).await
}

async fn stores_with_capacity(capacity: Capacity) -> (Arc<PgStore>, Arc<PgStore>) {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
    let schema = format!("settlement_{}", uuid::Uuid::new_v4().simple());
    let first = runtrell_postgres::pool_options()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    let store = Arc::new(
        PgStore::initialize(first, &schema, capacity.clone())
            .await
            .unwrap(),
    );
    let second = runtrell_postgres::pool_options()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    let restarted = Arc::new(
        PgStore::initialize(second, &schema, capacity)
            .await
            .unwrap(),
    );
    (store, restarted)
}

#[test]
fn terminal_claim_backoff() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let (store, restarted) = two_stores().await;
        settlement_contracts::terminal_claim_backoff(store, restarted).await;
    });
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

#[test]
fn completed_sends_release_shared_capacity_before_budget_settlement() {
    let _outcomes = runtrell::test_outcomes::guard();
    support::block_on(async {
        let mut capacity = Capacity::default();
        capacity.provider_quota.insert("shared".into(), 1);
        let (first, second) = stores_with_capacity(capacity).await;
        let reserve = Amount::new(20, 30);
        let claim = |tenant: &'static str, case| {
            let store = first.clone();
            async move {
                let account = store.create_account(tenant, reserve, None).await.unwrap();
                let run = store
                    .start(RunSpec::new(
                        tenant,
                        &format!("request-{case}"),
                        account.clone(),
                        "answer",
                    ))
                    .await
                    .unwrap();
                let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
                (claim, account)
            }
        };
        let request = || {
            let mut req = DispatchRequest::new(
                "model:0",
                OperationKind::Model,
                "fake",
                serde_json::Value::Null,
                reserve,
            );
            req.provider_quota_group = Some("shared".into());
            req.scope = Some("fake-proof".into());
            req.recovery_until = Some(50);
            req
        };
        let diagnostic = |phase, send_certainty, http_status| ProviderDiagnostic {
            phase,
            send_certainty,
            http_status,
            provider_type: None,
            provider_code: None,
            provider_param: None,
            request_id: None,
        };
        let failure = |usage| ExternalResult::Failed {
            physical_evidence: None,
            code: "PROVIDER_HTTP_500".into(),
            usage,
            retry_after: None,
            repair_hint: None,
            provider_diagnostic: Some(diagnostic(
                ProviderFailurePhase::HttpError,
                ProviderSendCertainty::Sent,
                Some(500),
            )),
        };
        let applied = || ExternalResult::Applied {
            physical_evidence: None,
            output: serde_json::Value::Null,
            usage: Usage::measured(2, 1, 4),
            external_id: None,
        };
        for (case, outcome) in [
            failure(Usage::default()),
            ExternalResult::ambiguous(
                AmbiguityEvidence::Provider(diagnostic(
                    ProviderFailurePhase::Send,
                    ProviderSendCertainty::Unknown,
                    None,
                )),
                AmbiguityReason::TransportAfterPossibleWrite,
            ),
            ExternalResult::ambiguous(
                AmbiguityEvidence::InvocationStarted,
                AmbiguityReason::InvocationInterrupted,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (a, account) = claim("tenant-a", case).await;
            let (b, _) = claim("tenant-b", case).await;
            let op = first.begin(&a, request(), 1).await.unwrap();
            first.mark_sent(&a, &op.id, 2).await.unwrap();
            assert_eq!(
                second.begin(&b, request(), 2).await,
                Err(Error::Backpressure)
            );
            let is_failed = matches!(&outcome, ExternalResult::Failed { .. });
            assert_eq!(
                first.record(&a, &op.id, outcome.clone(), 3).await,
                if is_failed {
                    Err(Error::UsageUnknown)
                } else {
                    Ok(())
                }
            );
            let record = second.operation(&a.run, "model:0").await.unwrap().unwrap();
            assert!(record.unknown_usage && !record.settled);
            let budget = second.account(&account).await.unwrap();
            assert_eq!(budget.reserved, reserve);
            assert_eq!(budget.unknown, 1);
            assert_eq!(budget.used, Amount::new(0, 0));

            let next = second.begin(&b, request(), 3).await.unwrap();
            second.mark_sent(&b, &next.id, 4).await.unwrap();
            if is_failed {
                first
                    .record(&a, &op.id, failure(Usage::measured(2, 1, 4)), 5)
                    .await
                    .unwrap();
            } else {
                first
                    .proven_unsent(&a, &op.id, "fake-proof", 5)
                    .await
                    .unwrap();
                assert_eq!(
                    first.mark_sent(&a, &op.id, 5).await,
                    Err(Error::Backpressure)
                );
            }
            second
                .observe_result(&b, &next.id, applied(), 6)
                .await
                .unwrap();
            assert_eq!(second.slot_count(OperationKind::Model).await.unwrap(), 0);
            second.record(&b, &next.id, applied(), 6).await.unwrap();
            if !is_failed {
                first.mark_sent(&a, &op.id, 7).await.unwrap();
                assert_eq!(second.slot_count(OperationKind::Model).await.unwrap(), 1);
                // A new physical send can produce the same ambiguity as the original.
                first.record(&a, &op.id, outcome, 8).await.unwrap();
                assert_eq!(second.slot_count(OperationKind::Model).await.unwrap(), 0);
                assert_eq!(second.account(&account).await.unwrap().reserved, reserve);
                first.record(&a, &op.id, applied(), 9).await.unwrap();
            }
            assert_eq!(second.slot_count(OperationKind::Model).await.unwrap(), 0);
        }
    });
}
