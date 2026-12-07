// SPDX-License-Identifier: Apache-2.0
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use runtrell::{
    Amount, BudgetAuthority, Capacity, ObservationStream, Result, RunHandle, RunSpec, RunStore,
    Terminal, a2a,
};
use runtrell_postgres::PgStore;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Host(String);
impl a2a::Host for Host {
    async fn authenticate(&self, bearer: &str) -> Option<a2a::Identity> {
        matches!(bearer, "caller" | "other").then(|| a2a::Identity {
            tenant: "test".into(),
            principal: bearer.into(),
        })
    }

    fn configure(&self, identity: &a2a::Identity, _: &str, text: &str) -> Result<RunSpec> {
        let mut spec = RunSpec::new(&identity.tenant, "configured", self.0.clone(), text);
        spec.deadline = Some(4_000_000_000_000);
        Ok(spec)
    }
}

async fn call(router: &Router, principal: &str, method: &str, params: Value) -> Value {
    let req = Request::post("/a2a")
        .header("authorization", format!("Bearer {principal}"))
        .header("a2a-version", "1.0")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
        ))
        .unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    serde_json::from_slice(&to_bytes(response.into_body(), 16_384).await.unwrap()).unwrap()
}

#[tokio::test]
async fn task_survives_a_new_store_and_cancel_races_worker_terminal_commit() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("a2a_{}", uuid::Uuid::new_v4().simple());
    let store = Arc::new(
        PgStore::initialize(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap(),
    );
    let account = store
        .create_account("test", Amount::new(100, 100), None)
        .await
        .unwrap();
    let make_router = |store| {
        a2a::router(
            store,
            Host(account.clone()),
            Arc::new(ObservationStream::new(4)),
            "https://agent.example/a2a",
        )
    };
    let send = json!({"message":{"messageId":"job","role":"ROLE_USER","parts":[{"text":"hello"}]},
        "configuration":{"returnImmediately":true}});
    let router = make_router(store.clone());
    let (one, two) = tokio::join!(
        call(&router, "caller", "SendMessage", send.clone()),
        call(&router, "caller", "SendMessage", send)
    );
    let task = &one["result"]["task"];
    assert!(task.is_object());
    assert_eq!(two["result"]["task"], *task);
    drop(router);
    drop(store);
    pool.close().await;

    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let store = Arc::new(
        PgStore::connect(pool.clone(), &schema, Capacity::default())
            .await
            .unwrap(),
    );
    let router = make_router(store.clone());
    let id = task["id"].as_str().unwrap();
    let query = json!({"id":id});
    assert_eq!(
        call(&router, "caller", "GetTask", query.clone()).await["result"],
        *task
    );
    assert_eq!(
        call(&router, "other", "GetTask", query.clone()).await["error"]["code"],
        -32001
    );
    let run = RunHandle {
        tenant: "test".into(),
        id: id.into(),
    };
    let claim = store.claim(&run, "worker", 0, 1000).await.unwrap();
    let (cancel, terminal) = tokio::join!(
        call(&router, "caller", "CancelTask", query.clone()),
        store.terminate(&claim, Terminal::Failed("private failure".into()), 1)
    );
    let after = call(&router, "caller", "GetTask", query).await;
    terminal.unwrap();
    if after["result"]["status"]["state"] == "TASK_STATE_CANCELED" {
        assert_eq!(cancel["result"]["status"]["state"], "TASK_STATE_CANCELED");
        assert_eq!(after["result"], cancel["result"]);
    } else {
        assert_eq!(cancel["error"]["code"], -32002);
        assert_eq!(after["result"]["status"]["state"], "TASK_STATE_FAILED");
    }
    assert!(!after.to_string().contains("private failure"));
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
}
