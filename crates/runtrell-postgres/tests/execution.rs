// SPDX-License-Identifier: Apache-2.0
#[allow(dead_code)]
mod support;
use runtrell::{Capacity, Claim, Error, RunHandle, ToolContext, execution::*};
use runtrell_postgres::PgStore;
use runtrell_testkit::execution_contracts::LedgerHarness;
use sqlx::PgPool;
use support::block_on;
struct PgHarness {
    store: PgStore,
    pool: PgPool,
    schema: String,
}
impl LedgerHarness for PgHarness {
    type Store = PgStore;
    async fn open() -> Self {
        let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("test DB required");
        let pool = runtrell_postgres::pool_options()
            .max_connections(4)
            .connect(&url)
            .await
            .unwrap();
        let schema = format!("execution_{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap();
        Self {
            store,
            pool,
            schema,
        }
    }
    fn store(&self) -> &PgStore {
        &self.store
    }
    async fn reopen(&self) -> PgStore {
        PgStore::initialize(self.pool.clone(), &self.schema, Capacity::default())
            .await
            .unwrap()
    }
    async fn sandbox_slots(store: &Self::Store) -> usize {
        store
            .slot_count(runtrell::OperationKind::Sandbox)
            .await
            .unwrap()
    }
}
runtrell_testkit::execution_ledger_contract_tests!(PgHarness);

#[test]
fn execution_sql_failure_rolls_back_and_two_clients_cas_once() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(async {
        let h = PgHarness::open().await;
        let c = ToolContext {
            managed_send: None,
            recovery_proof: None,
            claim: Claim {
                run: RunHandle {
                    tenant: "t".into(),
                    id: "r".into(),
                },
                worker: "w".into(),
                generation: 1,
                lease_until: 1000,
            },
            principal: "host".into(),
            operation: "op".into(),
            attempt: 1,
            deadline: None,
            permission: "execute".into(),
            additional_permissions: vec![],
            account_binding: "host".into(),
        };
        let intent = ExecutionRecord::intent(&c, ExecutionRequest::process("test-only", vec![]));
        h.store.fail_next_write();
        assert_eq!(
            h.store.insert(intent.clone()).await.unwrap_err(),
            Error::Storage
        );
        assert_eq!(
            h.store.get(&c.claim.run, &c.operation).await.unwrap_err(),
            Error::NotFound
        );
        let mut r = h.store.insert(intent).await.unwrap();
        r.cancel_requested = true;
        h.store.fail_next_write();
        assert_eq!(h.store.cas(0, r.clone()).await.unwrap_err(), Error::Storage);
        assert!(
            !h.reopen()
                .await
                .get(&r.owner, &r.context_operation)
                .await
                .unwrap()
                .cancel_requested
        );
        let other = h.reopen().await;
        let (a, b) = tokio::join!(h.store.cas(0, r.clone()), other.cas(0, r));
        assert!(matches!(
            (a, b),
            (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
        ));
        assert_eq!(other.pending().await.unwrap()[0].revision, 1);
    });
}
