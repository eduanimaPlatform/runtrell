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
            RecoveryCase::UnqueryableReceipt,
            RecoveryCase::Budget,
            RecoveryCase::Deadline,
            RecoveryCase::Cancel,
            RecoveryCase::LostAgain,
        ] {
            recover_model_outcome(store.clone(), store.clone(), case).await;
        }
    });
}
