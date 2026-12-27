// SPDX-License-Identifier: Apache-2.0
use runtrell_testkit::{block_on, budget_contracts};
#[test]
fn selectable_account_policies() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::policies(
        &runtrell::memory::MemoryStore::default(),
    ));
}
#[test]
fn image_price_and_unknown_measurements() {
    let _outcomes = runtrell::test_outcomes::guard();
    budget_contracts::image_price();
}
#[test]
fn settlement_finalization_and_billed_attempts() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::settlement_and_finalization(
        &runtrell::memory::MemoryStore::default(),
    ));
}
#[test]
fn run_reservation_policies() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::driver_policies(std::sync::Arc::new(
        runtrell::memory::MemoryStore::default(),
    )));
}
#[test]
fn host_priority_preserves_tenant_rotation() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::scheduling(
        &runtrell::memory::MemoryStore::default(),
    ));
}
#[test]
fn selectable_axes_and_ancestor_quantity_guarantees() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::axes(
        &runtrell::memory::MemoryStore::default(),
    ));
}
#[test]
fn tokenless_paid_tool_reserves_host_quantity() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::quantity_tool(std::sync::Arc::new(
        runtrell::memory::MemoryStore::default(),
    )));
}
#[test]
fn model_quote_race() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::model_quote_race(std::sync::Arc::new(
        runtrell::memory::MemoryStore::default(),
    )));
}
#[test]
fn preparation_and_physical_evidence() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(
        runtrell_testkit::recovery_contracts::preparation_and_evidence(std::sync::Arc::new(
            runtrell::memory::MemoryStore::default(),
        )),
    );
}
#[test]
fn external_job_preparation() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(runtrell_testkit::recovery_contracts::job_preparation(
        std::sync::Arc::new(runtrell::memory::MemoryStore::default()),
    ));
}

#[test]
fn shared_budget_race() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::shared_budget_race(std::sync::Arc::new(
        runtrell::memory::MemoryStore::default(),
    )));
}

#[test]
fn shared_budget_attempts() {
    let _outcomes = runtrell::test_outcomes::guard();
    let store = runtrell::memory::MemoryStore::default();
    block_on(budget_contracts::shared_budget_attempts(
        store.clone(),
        async move || store,
    ));
}

#[test]
fn selected_account_shrink() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::selected_account_shrink(
        std::sync::Arc::new(runtrell::memory::MemoryStore::default()),
    ));
}

#[test]
fn slow_shared_account_selection() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::slow_shared_account_selection(
        std::sync::Arc::new(runtrell::memory::MemoryStore::with_budget_clock(
            Default::default(),
            || Ok(10),
        )),
        10..20,
    ));
}

#[test]
fn request_bound_recovery() {
    let _outcomes = runtrell::test_outcomes::guard();
    let mut capacity = runtrell::Capacity::default();
    capacity.global.insert(runtrell::OperationKind::Model, 1);
    capacity.global.insert(runtrell::OperationKind::Tool, 1);
    capacity
        .global
        .insert(runtrell::OperationKind::Compaction, 1);
    let store = std::sync::Arc::new(runtrell::memory::MemoryStore::with_budget_clock(
        capacity,
        || Ok(10),
    ));
    block_on(budget_contracts::request_bound_recovery(
        store.clone(),
        store,
        10..20,
    ));
}

#[test]
fn budget_selection_uses_store_month() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(budget_contracts::budget_selection_uses_store_month(
        std::sync::Arc::new(runtrell::memory::MemoryStore::with_budget_clock(
            Default::default(),
            || Ok(946_684_800_000),
        )),
        946_684_800_000..949_363_200_000,
    ));
}
