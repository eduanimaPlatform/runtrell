// SPDX-License-Identifier: Apache-2.0
use runtrell::memory::MemoryStore;
use runtrell_testkit::{block_on, model_outcome_contracts::*};
use std::sync::Arc;

#[test]
fn model_outcome_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(async {
        let store = Arc::new(MemoryStore::default());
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
            recover_model_outcome(store.clone(), store.clone(), case).await;
        }
        superseded_reservation_accounting(store.as_ref(), || store.fail_next_write()).await;
        superseded_unknown_settlement(store.as_ref(), || store.fail_next_write()).await;
        tool_does_not_allow_outcome_replacement(store.as_ref()).await;
    });
}

#[test]
fn http_rejections_preserve_usage_and_retry_evidence() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(model_http_rejection(Arc::new(MemoryStore::default())));
}
