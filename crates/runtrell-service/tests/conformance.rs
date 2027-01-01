// SPDX-License-Identifier: Apache-2.0
use runtrell_service::wire::{Phase, RunEvent, RunStatus, WatchRequest};
use std::sync::Arc;

#[test]
fn specification_proto_json_round_trip() {
    let request: SubmitRequest = serde_json::from_str(
        r#"{"idempotencyKey":"key","specification":{"mediaType":"application/octet-stream","body":"AP8="},"specificationDigest":"fixture"}"#,
    )
    .unwrap();
    assert_eq!(request.specification.as_ref().unwrap().body, [0, 255]);
    assert_eq!(
        specification_digest(request.specification.as_ref().unwrap()),
        "1b488d6655aee37d57bd610bc2eb4d6a92f8412ca9cc3578c79f3f7c851236b5",
    );
    assert_eq!(
        serde_json::to_value(&request).unwrap()["specification"]["body"],
        "AP8="
    );
    assert!(
        serde_json::from_str::<SubmitRequest>(
            r#"{"idempotencyKey":"key","specificationRef":"old","specificationDigest":"fixture"}"#
        )
        .is_err()
    );
}

#[test]
fn canonical_proto_json() {
    let message = RunEvent {
        sequence: 9_007_199_254_740_993,
        status: Some(RunStatus {
            run_id: "test-run".into(),
            phase: Phase::Queued as i32,
            ..Default::default()
        }),
    };
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json["sequence"], "9007199254740993");
    assert_eq!(json["status"]["runId"], "test-run");
    assert_eq!(json["status"]["phase"], "QUEUED");
    assert!(json["status"].get("completionId").is_none());

    // Protobuf field 11, wire type 2.
    let status = RunStatus::decode(&b"\x5a\x04done"[..]).unwrap();
    assert_eq!(
        serde_json::to_value(status).unwrap()["completionId"],
        "done"
    );
    assert_eq!(serde_json::from_value::<RunEvent>(json).unwrap(), message);
    let request: WatchRequest =
        serde_json::from_str(r#"{"run_id":"test-run","after_sequence":"99"}"#).unwrap();
    assert_eq!(request.after_sequence, 99);
}

#[test]
fn retry_duration_uses_protobuf_binary_and_canonical_json() {
    use runtrell_service::wire::RetryDuration;

    let detail = ErrorDetail {
        reason: String::new(),
        retry_after: Some(RetryDuration {
            seconds: 1,
            nanos: 0,
        }),
    };
    assert_eq!(detail.encode_to_vec(), [0x12, 2, 8, 1]);
    assert_eq!(
        serde_json::to_string(&detail).unwrap(),
        r#"{"retryAfter":"1s"}"#
    );
    for (json, seconds, nanos, canonical) in [
        (r#""0s""#, 0, 0, r#""0s""#),
        (r#""1.25s""#, 1, 250_000_000, r#""1.250s""#),
        (r#""-0.5s""#, 0, -500_000_000, r#""-0.500s""#),
        (r#""-2.000001s""#, -2, -1_000, r#""-2.000001s""#),
        (r#""1.000000001s""#, 1, 1, r#""1.000000001s""#),
    ] {
        let duration: RetryDuration = serde_json::from_str(json).unwrap();
        assert_eq!((duration.seconds, duration.nanos), (seconds, nanos));
        assert_eq!(serde_json::to_string(&duration).unwrap(), canonical);
    }
    for invalid in [
        r#""1.0000000001s""#,
        r#""315576000001s""#,
        r#""1.s""#,
        r#""1""#,
    ] {
        assert!(
            serde_json::from_str::<RetryDuration>(invalid).is_err(),
            "{invalid}"
        );
    }
}

use axum::{
    Router,
    body::{Body, to_bytes},
    response::Response,
};
use futures_util::StreamExt;
use http::{Method, StatusCode};
use prost::Message;
use runtrell::{Amount, BudgetAuthority, Capacity, OperationStore, RunHandle, RunSpec, RunStore};
use runtrell_postgres::PgStore;
use runtrell_service::{
    Action, Caller, Failure, Kind, MAX_SPECIFICATION_BYTES, Policy, Resolved, Service, Store,
    specification_digest,
    wire::{
        ArtifactRef, ErrorDetail, RunRef, RunResult, Specification, SubmitRequest,
        execution_service_client::ExecutionServiceClient,
    },
};
use runtrell_testkit::SendBody;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{Duration, timeout},
};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{
    Code, Request,
    transport::{Channel, Server},
};
use tower::ServiceExt;

#[derive(Clone)]
struct FixturePolicy {
    account: String,
    result_store: Option<sqlx::PgPool>,
    result_gate: Option<Arc<ResultGate>>,
}

struct ResultGate {
    resolving: tokio::sync::Barrier,
    resolved: tokio::sync::Barrier,
}

impl FixturePolicy {
    fn new(account: String) -> Self {
        Self {
            account,
            result_store: None,
            result_gate: None,
        }
    }
}

impl Policy for FixturePolicy {
    async fn authenticate(&self, headers: &http::HeaderMap) -> Result<Caller, Failure> {
        let (tenant, principal, request_source) = match headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
        {
            Some("Bearer primary") => ("tenant", "principal", "source"),
            Some("Bearer other-source") => ("tenant", "principal", "other"),
            Some("Bearer other-principal") => ("tenant", "other", "source"),
            Some("Bearer other-tenant") => ("other", "principal", "source"),
            Some("Bearer denied") => ("tenant", "denied", "source"),
            _ => return Err(Kind::Unauthenticated.into()),
        };
        Ok(Caller {
            tenant: tenant.into(),
            principal: principal.into(),
            request_source: request_source.into(),
        })
    }

    async fn resolve(
        &self,
        caller: &Caller,
        specification: &Specification,
        idempotency_key: &str,
    ) -> Result<Resolved, Failure> {
        if idempotency_key == "disallowed-wire-key" {
            return Err(Kind::Denied.into());
        }
        if !matches!(
            specification.media_type.as_str(),
            "text/plain" | "application/octet-stream"
        ) {
            return Err(Kind::Denied.into());
        }
        let reference = std::str::from_utf8(&specification.body)
            .map_err(|_| Kind::Invalid)?
            .trim_end_matches('\0');
        if caller.tenant != "tenant" || !matches!(reference, "first" | "changed" | "a2a-prefixed") {
            return Err(Kind::Denied.into());
        }
        let request_key = if reference == "a2a-prefixed" {
            "a2a:1.0:business-key"
        } else {
            "business-key"
        };
        let mut spec = RunSpec::new(&caller.tenant, request_key, self.account.clone(), reference);
        spec.principal.clone_from(&caller.principal);
        Ok(Resolved {
            input_revision: "input-r1".into(),
            spec,
        })
    }

    async fn authorize(&self, caller: &Caller, _: Action, _: &str) -> Result<(), Failure> {
        if caller.principal == "denied" {
            return Err(Kind::Denied.into());
        }
        Ok(())
    }

    async fn artifacts(
        &self,
        caller: &Caller,
        status: &RunStatus,
    ) -> Result<Vec<ArtifactRef>, Failure> {
        if status.phase != Phase::Succeeded as i32 {
            return Ok(Vec::new());
        }
        if let Some(pool) = &self.result_store {
            // This fixture's trusted host resolves its artifact from the saved output.
            let available: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM execution_service_worker.runs
                 WHERE (tenant,id,completion)=($1,$2,$3) AND output IS NOT NULL)",
            )
            .bind(&caller.tenant)
            .bind(&status.run_id)
            .bind(&status.completion_id)
            .fetch_one(pool)
            .await
            .unwrap();
            if !available {
                return Err(Kind::NotFound.into());
            }
        }
        if let Some(gate) = &self.result_gate {
            gate.resolving.wait().await;
            gate.resolved.wait().await;
        }
        Ok(vec![ArtifactRef {
            artifact_id: "fixture".into(),
            revision: "r1".into(),
            digest: "content".into(),
        }])
    }
}

impl runtrell::a2a::Host for FixturePolicy {
    async fn authenticate(&self, bearer: &str) -> Option<runtrell::a2a::Identity> {
        (bearer == "primary").then(|| runtrell::a2a::Identity {
            tenant: "tenant".into(),
            principal: "principal".into(),
        })
    }

    fn configure(
        &self,
        _: &runtrell::a2a::Identity,
        _: &str,
        _: &str,
    ) -> runtrell::Result<RunSpec> {
        Err(runtrell::Error::PermissionDenied)
    }
}

async fn a2a_lookup(app: &Router, run_id: &str) -> serde_json::Value {
    let request = http::Request::builder()
        .method(Method::POST)
        .uri("/a2a")
        .header("authorization", "Bearer primary")
        .header("a2a-version", "1.0")
        .body(Body::from(
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "GetTask",
                "params": {"id": run_id}
            })
            .to_string(),
        ))
        .unwrap();
    json(app.clone().oneshot(request).await.unwrap()).await
}

fn submission(key: &str, body: &str) -> SubmitRequest {
    let specification = Specification {
        media_type: "text/plain".into(),
        body: body.as_bytes().to_vec(),
    };
    SubmitRequest {
        idempotency_key: key.into(),
        specification_digest: specification_digest(&specification),
        specification: Some(specification),
    }
}

fn completion(spec: &RunSpec) -> runtrell::Completion {
    let output = serde_json::json!({"artifact": "fixture"});
    runtrell::Completion {
        id: "completed".into(),
        receipt: runtrell::ValidationReceipt {
            hash: runtrell::digest(&output),
            basis_revision: spec.basis_revision,
            config_version: spec.config_version.clone(),
            validator: spec.validator.clone(),
            validator_version: spec.validator_version.clone(),
            passed: true,
            repairable: false,
            diagnostics: vec![],
        },
        output,
    }
}

fn grpc<T>(value: T, token: &str) -> Request<T> {
    let mut request = Request::new(value);
    if !token.is_empty() {
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
    }
    request
}

async fn http_request(
    app: &Router,
    method: Method,
    path: &str,
    token: &str,
    cursor: Option<u64>,
    body: Body,
) -> Response {
    let mut request = http::Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(cursor) = cursor {
        request = request.header("last-event-id", cursor);
    }
    app.clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn http_submit(app: &Router, request: &SubmitRequest) -> Response {
    http_request(
        app,
        Method::POST,
        "/v1/runs",
        "primary",
        None,
        Body::from(serde_json::to_vec(request).unwrap()),
    )
    .await
}

async fn json<T: serde::de::DeserializeOwned>(response: Response) -> T {
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

async fn start_grpc<P: Policy>(
    service: Service<P>,
) -> (ExecutionServiceClient<Channel>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        Server::builder()
            .add_service(service.grpc())
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .unwrap();
    });
    let client = ExecutionServiceClient::connect(format!("http://{address}"))
        .await
        .unwrap();
    (client, server)
}

async fn assert_error(
    grpc: tonic::Status,
    http: Response,
    code: Code,
    status: StatusCode,
    reason: &str,
) {
    assert_eq!(grpc.code(), code);
    assert_eq!(http.status(), status);
    let retry = http.headers().get("retry-after").cloned();
    let detail = ErrorDetail::decode(
        grpc.metadata()
            .get_bin("runtrell-error-bin")
            .unwrap()
            .to_bytes()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail, json::<ErrorDetail>(http).await);
    assert_eq!(detail.reason, reason);
    assert_eq!(retry.is_some(), detail.retry_after.is_some());
}

async fn admission_pool(owner: &sqlx::PgPool, role: &str) -> sqlx::PgPool {
    let authorization = format!("SET SESSION AUTHORIZATION {role}");
    runtrell_postgres::pool_options()
        .after_connect(move |conn, _| {
            let authorization = authorization.clone();
            Box::pin(async move {
                sqlx::query(&authorization).execute(conn).await?;
                Ok(())
            })
        })
        .connect_with((*owner.connect_options()).clone())
        .await
        .unwrap()
}

async fn connect_as_login(owner: &sqlx::PgPool, role: &str) -> sqlx::PgPool {
    let password: String = sqlx::query_scalar("SELECT replace(gen_random_uuid()::text, '-', '')")
        .fetch_one(owner)
        .await
        .unwrap();
    // The roles are fixed test identifiers, and the password is generated as hex.
    sqlx::query(&format!("ALTER ROLE {role} PASSWORD '{password}'"))
        .execute(owner)
        .await
        .expect("set fixture login password");
    let pool = runtrell_postgres::pool_options()
        .connect_with(
            (*owner.connect_options())
                .clone()
                .username(role)
                .password(&password),
        )
        .await
        .expect("connect with fixture login");
    let identity: (String, String) =
        sqlx::query_as("SELECT session_user::text, current_user::text")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(identity, (role.to_owned(), role.to_owned()));
    pool
}

const POSTGRES_DESIGN: &str = include_str!("../../../docs/design/postgres.md");

async fn grant_documented_role(
    pool: &sqlx::PgPool,
    schema: &str,
    role: &str,
    heading: &str,
    example: &str,
) {
    let (_, grants) = POSTGRES_DESIGN.split_once(heading).unwrap();
    let (_, grants) = grants.split_once("```sql\n").unwrap();
    let (grants, _) = grants.split_once("```").unwrap();
    let grants = grants
        .replace("runtime.", &format!("{schema}."))
        .replace("SCHEMA runtime ", &format!("SCHEMA {schema} "))
        .replace(example, role);
    sqlx::raw_sql(&grants).execute(pool).await.unwrap();
}

async fn grant_admission(pool: &sqlx::PgPool, schema: &str, role: &str) {
    grant_documented_role(pool, schema, role, "#### Admission grants", "runtime_api").await;
}

async fn grant_payload_cleanup(pool: &sqlx::PgPool, schema: &str, role: &str) {
    grant_documented_role(
        pool,
        schema,
        role,
        "#### Payload executor grants",
        "runtime_eraser",
    )
    .await;
}

fn privilege_matrix(
    heading: &str,
    role_column: usize,
) -> std::collections::BTreeMap<&'static str, &'static str> {
    let (_, section) = POSTGRES_DESIGN.split_once(heading).unwrap();
    section
        .lines()
        .skip_while(|line| !line.starts_with('|'))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let mut cells = line.trim_matches('|').split('|').map(str::trim);
            (cells.next().unwrap(), cells.nth(role_column).unwrap())
        })
        .collect()
}

async fn check_documented_privileges(pool: &sqlx::PgPool, schema: &str, role_column: usize) {
    let mut expected = privilege_matrix("#### Table, view and sequence privileges", role_column);
    type RelationPrivileges = (
        String,
        String,
        Vec<String>,
        Vec<String>,
        Vec<String>,
        Vec<String>,
    );
    let objects: Vec<RelationPrivileges> = sqlx::query_as(
        "SELECT c.relname::text, c.relkind::text,
            CASE WHEN c.relkind = 'S' THEN ARRAY(
                SELECT mode FROM unnest(ARRAY['USAGE','SELECT','UPDATE']) mode
                WHERE has_sequence_privilege(c.oid, mode)
            ) ELSE ARRAY(
                SELECT short FROM (VALUES ('SELECT','S'),('INSERT','I'),('UPDATE','U'),
                       ('DELETE','D'),('TRUNCATE','T'),('REFERENCES','R'),('TRIGGER','G')) modes(mode, short)
                WHERE has_table_privilege(c.oid, mode)
            ) END,
            ARRAY(SELECT a.attname::text FROM pg_attribute a
                WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped AND c.relkind <> 'S'
                AND has_column_privilege(c.oid, a.attnum, 'SELECT') ORDER BY a.attname),
            ARRAY(SELECT a.attname::text FROM pg_attribute a
                WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped AND c.relkind <> 'S'
                AND has_column_privilege(c.oid, a.attnum, 'INSERT') ORDER BY a.attname),
            ARRAY(SELECT a.attname::text FROM pg_attribute a
                WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped AND c.relkind <> 'S'
                AND has_column_privilege(c.oid, a.attnum, 'UPDATE') ORDER BY a.attname)
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname=$1 AND c.relkind IN ('r','v','S')",
    ).bind(schema).fetch_all(pool).await.unwrap();
    for (name, kind, actual, selects, inserts, updates) in objects {
        let grants = expected
            .remove(name.as_str())
            .expect("object missing from privilege matrix");
        let entries: Vec<_> = grants.split(',').filter(|entry| *entry != "-").collect();
        let table: Vec<_> = entries
            .iter()
            .filter(|entry| !entry.contains('('))
            .copied()
            .collect();
        assert_eq!(table, actual, "{name}");
        if kind == "S" {
            continue;
        }
        for (mode, columns) in [("S", selects), ("I", inserts), ("U", updates)] {
            if table.contains(&mode) {
                continue;
            }
            let mut allowed: Vec<_> = entries
                .iter()
                .find_map(|entry| {
                    entry
                        .strip_prefix(mode)?
                        .strip_prefix('(')?
                        .strip_suffix(')')
                })
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            allowed.sort_unstable();
            assert_eq!(allowed, columns, "{name} {mode}");
        }
    }
    assert!(expected.is_empty(), "{expected:?}");

    let mut expected = privilege_matrix("#### Function execute privileges", role_column);
    let routines: Vec<(String, bool)> = sqlx::query_as(
        "SELECT p.proname::text, has_function_privilege(p.oid, 'EXECUTE')
         FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace WHERE n.nspname=$1",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap();
    for (name, allowed) in routines {
        let grant = expected
            .remove(name.as_str())
            .expect("routine missing from privilege matrix");
        assert_eq!(grant == "yes", allowed, "{name}");
    }
    assert!(expected.is_empty(), "{expected:?}");
}

async fn create_admission_fixture(pool: &sqlx::PgPool, schema: &str, capacity: Capacity) -> Store {
    let role = format!("{schema}_login");
    sqlx::query(&format!("CREATE ROLE {role} LOGIN"))
        .execute(pool)
        .await
        .unwrap();
    grant_admission(pool, schema, &role).await;
    Store::connect(admission_pool(pool, &role).await, schema, capacity)
        .await
        .unwrap()
}

async fn drop_admission_fixture(pool: &sqlx::PgPool, schema: &str) {
    let role = format!("{schema}_login");
    sqlx::raw_sql(&format!("DROP OWNED BY {role}; DROP ROLE {role}"))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "subprocess fixture launched by durable_dual_transport_conformance"]
async fn admission_response_loss_child() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").unwrap();
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let capacity = Capacity {
        queue: 1,
        tenant_queue: 1,
        ..Capacity::default()
    };
    let store = Store::connect(
        admission_pool(&pool, "service_replay_login").await,
        "execution_service_conformance",
        capacity,
    )
    .await
    .unwrap();
    let policy = FixturePolicy::new(std::env::var("RUNTRELL_TEST_ADMISSION_ACCOUNT").unwrap());
    let app = Service::new(store, policy).http();
    let response = http_submit(&app, &submission("key", "first")).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    std::process::exit(23);
}

#[tokio::test]
async fn result_rechecks_run_after_artifact_resolution() {
    let pool = runtrell_postgres::pool_options()
        .connect(
            &std::env::var("RUNTRELL_TEST_DATABASE_URL")
                .expect("use the disposable PostgreSQL test runner"),
        )
        .await
        .unwrap();
    let schema = "execution_service_result_recheck";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let store = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let runtime = PgStore::connect(pool.clone(), schema, capacity)
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let gate = Arc::new(ResultGate {
        resolving: tokio::sync::Barrier::new(3),
        resolved: tokio::sync::Barrier::new(3),
    });
    let mut policy = FixturePolicy::new(account);
    policy.result_gate = Some(gate.clone());
    let service = Service::new(store, policy);
    let app = service.clone().http();
    let (mut client, server) = start_grpc(service).await;
    for (key, change, failure) in [
        (
            "delete",
            "DELETE FROM execution_service_result_recheck.runs WHERE tenant='tenant' AND id=$1",
            Some((Code::NotFound, StatusCode::NOT_FOUND, "run_not_found")),
        ),
        (
            "erase",
            "SELECT execution_service_result_recheck.request_run_erasure('tenant', $1)",
            Some((
                Code::FailedPrecondition,
                StatusCode::CONFLICT,
                "result_pending",
            )),
        ),
        (
            "replace-completion",
            "UPDATE execution_service_result_recheck.runs SET completion='replacement'
             WHERE tenant='tenant' AND id=$1",
            Some((
                Code::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_failure",
            )),
        ),
        (
            "cleanup",
            r#"UPDATE execution_service_result_recheck.runs SET cleanup='"Confirmed"'
             WHERE tenant='tenant' AND id=$1"#,
            None,
        ),
    ] {
        let run: RunRef = json(http_submit(&app, &submission(key, "first")).await).await;
        sqlx::query(
            "UPDATE execution_service_result_recheck.runs SET state=$2, completion='original'
             WHERE tenant='tenant' AND id=$1",
        )
        .bind(&run.run_id)
        .bind(serde_json::json!({"Terminal":"Succeeded"}))
        .execute(&pool)
        .await
        .unwrap();
        let before = client
            .get_status(grpc(run.clone(), "primary"))
            .await
            .unwrap()
            .into_inner();
        let result_path = format!("/v1/runs/{}/result", run.run_id);
        let grpc_result = client.get_result(grpc(run.clone(), "primary"));
        let http_result = http_request(
            &app,
            Method::GET,
            &result_path,
            "primary",
            None,
            Body::empty(),
        );
        let change_run = async {
            gate.resolving.wait().await;
            let result = sqlx::query(change).bind(&run.run_id).execute(&pool).await;
            assert_eq!(result.unwrap().rows_affected(), 1);
            if key == "erase" {
                let handle = RunHandle {
                    tenant: "tenant".into(),
                    id: run.run_id.clone(),
                };
                runtime.stage_erasure(&handle, 0).await.unwrap();
                let data =
                    runtrell::data::DataStore::memory(runtrell::data::StoragePolicy::default());
                runtime.erase_staged_payloads(&handle, &data).await.unwrap();
            }
            gate.resolved.wait().await;
        };
        let (grpc_result, http_result, ()) = timeout(Duration::from_secs(10), async {
            tokio::join!(grpc_result, http_result, change_run)
        })
        .await
        .expect("both requests must reach artifact resolution before the Run changes");
        if let Some((code, status, reason)) = failure {
            assert_error(grpc_result.unwrap_err(), http_result, code, status, reason).await;
        } else {
            assert_eq!(http_result.status(), StatusCode::OK);
            let result = grpc_result.unwrap().into_inner();
            assert_eq!(result, json::<RunResult>(http_result).await);
            assert_eq!(result.completion_id, "original");
            assert_eq!(result.artifacts[0].artifact_id, "fixture");
            let latest = client
                .get_status(grpc(run, "primary"))
                .await
                .unwrap()
                .into_inner();
            assert!(latest.latest_sequence > before.latest_sequence);
            assert_eq!(result.terminal_status, Some(latest));
        }
    }
    server.abort();
    let _ = server.await;
    drop(app);
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn durable_dual_transport_conformance() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = "execution_service_conformance";
    let capacity = Capacity {
        queue: 1,
        tenant_queue: 1,
        ..Capacity::default()
    };
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let runtime = PgStore::connect(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let policy = FixturePolicy::new(
        runtime
            .create_account(
                "tenant",
                Amount {
                    tokens: 100,
                    micro_usd: 100,
                },
                None,
            )
            .await
            .unwrap(),
    );
    sqlx::query("CREATE ROLE service_replay_login LOGIN")
        .execute(&pool)
        .await
        .unwrap();
    grant_admission(&pool, schema, "service_replay_login").await;
    let request = submission("key", "first");

    // The child exits after committing and before exposing the response body.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "admission_response_loss_child"])
        .env("RUNTRELL_TEST_ADMISSION_ACCOUNT", &policy.account)
        .status()
        .unwrap();
    assert_eq!(child.code(), Some(23));
    let reopened = Store::connect(
        admission_pool(&pool, "service_replay_login").await,
        schema,
        capacity,
    )
    .await
    .unwrap();
    let service = Service::new(reopened, policy);
    let app = service.clone().http();
    let (mut client, server) = start_grpc(service).await;
    let run = client
        .submit(grpc(request.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(json::<RunRef>(http_submit(&app, &request).await).await, run);
    let committed: String =
        sqlx::query_scalar("SELECT run_id FROM execution_service_conformance.service_admissions")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(committed, run.run_id);
    let stored_digest: String = sqlx::query_scalar(
        "SELECT specification_digest FROM execution_service_conformance.service_admissions",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_digest, request.specification_digest);
    assert_eq!(runtime.queue_len().await.unwrap(), 1);

    let mut wrong_digest = request.clone();
    wrong_digest.specification.as_mut().unwrap().body = b"changed".to_vec();
    let mut missing = request.clone();
    missing.specification = None;
    let mut invalid_media_type = request.clone();
    invalid_media_type
        .specification
        .as_mut()
        .unwrap()
        .media_type = "Text/Plain".into();
    invalid_media_type.specification_digest =
        specification_digest(invalid_media_type.specification.as_ref().unwrap());
    let oversized = submission("key", &"x".repeat(MAX_SPECIFICATION_BYTES + 1));
    for invalid in [
        wrong_digest,
        missing,
        invalid_media_type,
        oversized,
        submission("key", ""),
    ] {
        assert_error(
            client
                .submit(grpc(invalid.clone(), "primary"))
                .await
                .unwrap_err(),
            http_submit(&app, &invalid).await,
            Code::InvalidArgument,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }

    let mut changed_media_type = request.clone();
    changed_media_type
        .specification
        .as_mut()
        .unwrap()
        .media_type = "application/octet-stream".into();
    changed_media_type.specification_digest =
        specification_digest(changed_media_type.specification.as_ref().unwrap());
    assert_error(
        client
            .submit(grpc(changed_media_type.clone(), "primary"))
            .await
            .unwrap_err(),
        http_submit(&app, &changed_media_type).await,
        Code::AlreadyExists,
        StatusCode::CONFLICT,
        "specification_conflict",
    )
    .await;

    let boundary = submission(
        "new-key",
        &format!("first{}", "\0".repeat(MAX_SPECIFICATION_BYTES - 5)),
    );
    assert_error(
        client
            .submit(grpc(boundary.clone(), "primary"))
            .await
            .unwrap_err(),
        http_submit(&app, &boundary).await,
        Code::ResourceExhausted,
        StatusCode::TOO_MANY_REQUESTS,
        "queue_full",
    )
    .await;

    let denied = submission("disallowed-wire-key", "first");
    assert_error(
        client
            .submit(grpc(denied.clone(), "primary"))
            .await
            .unwrap_err(),
        http_submit(&app, &denied).await,
        Code::PermissionDenied,
        StatusCode::FORBIDDEN,
        "access_denied",
    )
    .await;

    let conflict = submission("key", "changed");
    assert_error(
        client
            .submit(grpc(conflict.clone(), "primary"))
            .await
            .unwrap_err(),
        http_submit(&app, &conflict).await,
        Code::AlreadyExists,
        StatusCode::CONFLICT,
        "specification_conflict",
    )
    .await;

    let full = submission("new-key", "first");
    assert_error(
        client
            .submit(grpc(full.clone(), "primary"))
            .await
            .unwrap_err(),
        http_submit(&app, &full).await,
        Code::ResourceExhausted,
        StatusCode::TOO_MANY_REQUESTS,
        "queue_full",
    )
    .await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM execution_service_conformance.runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(runtime.queue_len().await.unwrap(), 1);

    let path = format!("/v1/runs/{}", run.run_id);
    for (token, code, status, reason) in [
        (
            "",
            Code::Unauthenticated,
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        ),
        (
            "denied",
            Code::PermissionDenied,
            StatusCode::FORBIDDEN,
            "access_denied",
        ),
        (
            "other-source",
            Code::NotFound,
            StatusCode::NOT_FOUND,
            "run_not_found",
        ),
        (
            "other-principal",
            Code::NotFound,
            StatusCode::NOT_FOUND,
            "run_not_found",
        ),
        (
            "other-tenant",
            Code::NotFound,
            StatusCode::NOT_FOUND,
            "run_not_found",
        ),
    ] {
        assert_error(
            client
                .get_status(grpc(run.clone(), token))
                .await
                .unwrap_err(),
            http_request(&app, Method::GET, &path, token, None, Body::empty()).await,
            code,
            status,
            reason,
        )
        .await;
        for (call, method, target) in [
            (
                client
                    .get_result(grpc(run.clone(), token))
                    .await
                    .unwrap_err(),
                Method::GET,
                format!("{path}/result"),
            ),
            (
                client
                    .watch(grpc(
                        WatchRequest {
                            run_id: run.run_id.clone(),
                            after_sequence: 0,
                        },
                        token,
                    ))
                    .await
                    .unwrap_err(),
                Method::GET,
                format!("{path}/events"),
            ),
            (
                client.cancel(grpc(run.clone(), token)).await.unwrap_err(),
                Method::POST,
                format!("{path}:cancel"),
            ),
        ] {
            assert_error(
                call,
                http_request(&app, method, &target, token, None, Body::empty()).await,
                code,
                status,
                reason,
            )
            .await;
        }
    }
    let status = client
        .get_status(grpc(run.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(status.phase, Phase::Queued as i32);
    assert_eq!(
        status,
        json::<RunStatus>(
            http_request(&app, Method::GET, &path, "primary", None, Body::empty()).await
        )
        .await
    );

    let result_path = format!("{path}/result");
    assert_error(
        client
            .get_result(grpc(run.clone(), "primary"))
            .await
            .unwrap_err(),
        http_request(
            &app,
            Method::GET,
            &result_path,
            "primary",
            None,
            Body::empty(),
        )
        .await,
        Code::FailedPrecondition,
        StatusCode::CONFLICT,
        "result_pending",
    )
    .await;

    let handle = RunHandle {
        tenant: "tenant".into(),
        id: run.run_id.clone(),
    };
    assert_eq!(
        runtime.get(&handle).await.unwrap().spec.request_key,
        "business-key"
    );
    let claim = runtime
        .claim(&handle, "fixture-worker", 1, 10_000)
        .await
        .unwrap();
    let events_path = format!("{path}/events");
    let mut stream = client
        .watch(grpc(
            WatchRequest {
                run_id: run.run_id.clone(),
                after_sequence: 1,
            },
            "primary",
        ))
        .await
        .unwrap()
        .into_inner();
    let response = http_request(
        &app,
        Method::GET,
        &events_path,
        "primary",
        Some(1),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut sse = response.into_body().into_data_stream();
    let event = timeout(Duration::from_secs(5), stream.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = timeout(Duration::from_secs(5), sse.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = std::str::from_utf8(&frame).unwrap();
    assert!(
        frame
            .lines()
            .any(|line| line == format!("id: {}", event.sequence))
    );
    let payload = frame
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    assert_eq!(serde_json::from_str::<RunEvent>(payload).unwrap(), event);
    assert_eq!(event.status.unwrap().phase, Phase::Running as i32);
    let disconnected_at = event.sequence;
    drop(sse);
    drop(stream);
    assert!(runtime.check(&claim, 2, true).await.is_ok());

    let expired = WatchRequest {
        run_id: run.run_id.clone(),
        after_sequence: 999,
    };
    let grpc_error = client.watch(grpc(expired, "primary")).await.unwrap_err();
    assert_error(
        grpc_error,
        http_request(
            &app,
            Method::GET,
            &events_path,
            "primary",
            Some(999),
            Body::empty(),
        )
        .await,
        Code::FailedPrecondition,
        StatusCode::CONFLICT,
        "cursor_out_of_range",
    )
    .await;

    let cancel_path = format!("{path}:cancel");
    let canceled: RunStatus = json(
        http_request(
            &app,
            Method::POST,
            &cancel_path,
            "primary",
            None,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(canceled.phase, Phase::Canceled as i32);
    assert!(canceled.cancellation_requested);
    assert_eq!(
        canceled,
        client
            .cancel(grpc(run.clone(), "primary"))
            .await
            .unwrap()
            .into_inner()
    );
    assert!(runtime.check(&claim, 2, true).await.is_err());
    // Reconnect after the terminal transition, using the last event received
    // before the disconnect. Both transports must replay the same suffix.
    let mut resumed = client
        .watch(grpc(
            WatchRequest {
                run_id: run.run_id.clone(),
                after_sequence: disconnected_at,
            },
            "primary",
        ))
        .await
        .unwrap()
        .into_inner();
    let response = http_request(
        &app,
        Method::GET,
        &events_path,
        "primary",
        Some(disconnected_at),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut resumed_sse = response.into_body().into_data_stream();
    timeout(Duration::from_secs(5), async {
        for sequence in disconnected_at + 1..=canceled.latest_sequence {
            let event = resumed.message().await.unwrap().unwrap();
            let frame = resumed_sse.next().await.unwrap().unwrap();
            let frame = std::str::from_utf8(&frame).unwrap();
            assert_eq!(event.sequence, sequence);
            assert!(frame.lines().any(|line| line == format!("id: {sequence}")));
            let data = frame
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            assert_eq!(serde_json::from_str::<RunEvent>(data).unwrap(), event);
            if sequence == canceled.latest_sequence {
                assert_eq!(event.status.unwrap(), canceled);
            }
        }
    })
    .await
    .expect("both transports should replay the committed cancellation");
    assert!(disconnected_at < canceled.latest_sequence);
    drop(resumed);
    drop(resumed_sse);
    let result = client
        .get_result(grpc(run.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        result,
        json::<RunResult>(
            http_request(
                &app,
                Method::GET,
                &result_path,
                "primary",
                None,
                Body::empty()
            )
            .await
        )
        .await
    );
    assert_eq!(result.specification_digest, request.specification_digest);
    assert!(result.artifacts.is_empty());
    assert_eq!(json::<RunRef>(http_submit(&app, &request).await).await, run);
    let competing = submission("competing-key", "first");
    let (http_admission, grpc_admission) = tokio::join!(
        http_submit(&app, &full),
        client.submit(grpc(competing, "primary")),
    );
    let next = match grpc_admission {
        Ok(response) => {
            assert_eq!(http_admission.status(), StatusCode::TOO_MANY_REQUESTS);
            response.into_inner()
        }
        Err(status) => {
            assert_eq!(status.code(), Code::ResourceExhausted);
            assert_eq!(http_admission.status(), StatusCode::ACCEPTED);
            json::<RunRef>(http_admission).await
        }
    };
    assert_eq!(runtime.queue_len().await.unwrap(), 1);
    let next_handle = RunHandle {
        tenant: "tenant".into(),
        id: next.run_id.clone(),
    };
    assert_ne!(next_handle, handle);
    assert_eq!(
        runtime.get(&next_handle).await.unwrap().spec.request_key,
        "business-key"
    );
    let claim = runtime
        .claim(&next_handle, "fixture-worker", 3, 10_000)
        .await
        .unwrap();
    let record = runtime.get(&next_handle).await.unwrap();
    let successful_completion = completion(&record.spec);
    runtime
        .finalize(&claim, successful_completion, 4)
        .await
        .unwrap();
    let successful = client
        .cancel(grpc(next.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(successful.phase, Phase::Succeeded as i32);
    let completed = client
        .get_result(grpc(next.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(completed.completion_id, "completed");
    assert_eq!(completed.input_revision, "input-r1");
    assert_eq!(completed.artifacts[0].revision, "r1");
    assert_eq!(
        completed,
        json::<RunResult>(
            http_request(
                &app,
                Method::GET,
                &format!("/v1/runs/{}/result", next.run_id),
                "primary",
                None,
                Body::empty()
            )
            .await
        )
        .await
    );

    let watch = WatchRequest {
        run_id: next.run_id,
        after_sequence: successful.latest_sequence - 1,
    };
    let data = runtrell::data::DataStore::memory(runtrell::data::StoragePolicy::default());
    runtime
        .erase_run(&next_handle, &data, 10_003)
        .await
        .unwrap();
    let mut replay = client
        .watch(grpc(watch, "primary"))
        .await
        .unwrap()
        .into_inner();
    let status = replay.message().await.unwrap().unwrap().status.unwrap();
    assert_eq!(status.phase, Phase::Canceled as i32);
    assert!(status.completion_id.is_empty());
    drop(replay);

    let racing = client
        .submit(grpc(submission("racing", "first"), "primary"))
        .await
        .unwrap()
        .into_inner();
    let racing_handle = RunHandle {
        tenant: "tenant".into(),
        id: racing.run_id.clone(),
    };
    let racing_claim = runtime
        .claim(&racing_handle, "fixture-worker", 5, 10_000)
        .await
        .unwrap();
    let racing_record = runtime.get(&racing_handle).await.unwrap();
    let (finalized, canceled_race) = tokio::join!(
        runtime.finalize(&racing_claim, completion(&racing_record.spec), 6),
        client.cancel(grpc(racing.clone(), "primary")),
    );
    let canceled_race = canceled_race.unwrap().into_inner();
    let winning_phase = match finalized {
        Ok(()) => Phase::Succeeded,
        Err(runtrell::Error::Closed) => Phase::Canceled,
        Err(error) => panic!("unexpected finalization result: {error}"),
    };
    assert_eq!(canceled_race.phase, winning_phase as i32);
    assert_eq!(
        canceled_race,
        client
            .cancel(grpc(racing, "primary"))
            .await
            .unwrap()
            .into_inner()
    );

    // Exercise retention using the same trigger as runtime writes, with more
    // changes than a usable Run can ordinarily make to cleanup state.
    let mut transaction = pool.begin().await.unwrap();
    for change in 0..256 {
        let cleanup = if change % 2 == 0 {
            "Confirmed"
        } else {
            "Pending"
        };
        sqlx::query("UPDATE execution_service_conformance.runs SET cleanup=$1 WHERE id=$2")
            .bind(serde_json::json!(cleanup))
            .bind(&run.run_id)
            .execute(&mut *transaction)
            .await
            .unwrap();
    }
    transaction.commit().await.unwrap();
    let expired = WatchRequest {
        run_id: run.run_id.clone(),
        after_sequence: 1,
    };
    assert_error(
        client.watch(grpc(expired, "primary")).await.unwrap_err(),
        http_request(
            &app,
            Method::GET,
            &events_path,
            "primary",
            Some(1),
            Body::empty(),
        )
        .await,
        Code::FailedPrecondition,
        StatusCode::CONFLICT,
        "cursor_out_of_range",
    )
    .await;
    let current = client
        .get_status(grpc(run.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(current.latest_sequence, canceled.latest_sequence + 256);
    let resumed = client
        .watch(grpc(
            WatchRequest {
                run_id: run.run_id,
                after_sequence: current.latest_sequence,
            },
            "primary",
        ))
        .await
        .unwrap();
    drop(resumed);
    server.abort();
    sqlx::raw_sql("DROP OWNED BY service_replay_login; DROP ROLE service_replay_login")
        .execute(&pool)
        .await
        .unwrap();
}

type FixtureRuntime = runtrell::Runtime<
    PgStore,
    runtrell_testkit::FakeModel,
    runtrell_testkit::BusinessTool,
    runtrell_testkit::FakePolicy,
    runtrell_testkit::TestClock,
    runtrell_testkit::DecisionValidator,
    runtrell_testkit::DecisionFinalizer,
>;

struct FixtureWorker(FixtureRuntime);

impl runtrell_postgres::RunHandler for FixtureWorker {
    async fn advance(
        &self,
        claim: runtrell::Claim,
        _resources: runtrell_postgres::WorkerResources,
        stop: tokio::sync::watch::Receiver<bool>,
    ) -> runtrell::Result<runtrell_postgres::WorkerYield> {
        assert_eq!(
            self.0.store.get(&claim.run).await?.spec.request_key,
            "business-key"
        );
        self.0.drive_claimed(&claim, &|| *stop.borrow()).await?;
        let operations = self.0.store.list_operations(&claim.run).await?;
        let mut publications = operations
            .iter()
            .filter(|op| op.request.target == "publish");
        let publication = publications.next().unwrap();
        assert!(publications.next().is_none());
        assert_eq!(publication.send_count, 1);
        assert!(publication.settled);
        let terminal = self.0.store.get(&claim.run).await?;
        self.0
            .store
            .finalize(
                &claim,
                runtrell::Completion {
                    id: terminal.completion.unwrap(),
                    output: terminal.output.unwrap(),
                    receipt: terminal.receipt.unwrap(),
                },
                runtrell::Clock::now(&self.0.clock),
            )
            .await?;
        Ok(runtrell_postgres::WorkerYield {
            reason: "completed".into(),
            ready_at: runtrell::Clock::now(&self.0.clock),
        })
    }
}

#[tokio::test]
async fn admitted_run_is_executed_and_visible_over_both_transports() {
    use runtrell_postgres::{WorkerLimits, run_worker};
    use runtrell_testkit::{
        DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    use std::{num::NonZeroUsize, sync::Arc, time::SystemTime};
    use tokio::sync::{Notify, watch};

    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .max_connections(4)
        .connect(&url)
        .await
        .unwrap();
    let control_pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let handler_pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let schema = "execution_service_worker";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let store = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let runtime = PgStore::connect(handler_pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let control = PgStore::connect(control_pool, schema, capacity)
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let service = Service::new(
        store,
        FixturePolicy {
            account,
            result_store: Some(handler_pool.clone()),
            result_gate: None,
        },
    );
    let app = service.clone().http();
    let (mut client, server) = start_grpc(service).await;
    let request = submission("worker", "first");
    let run: RunRef = json(http_submit(&app, &request).await).await;
    assert_eq!(
        client
            .submit(grpc(request.clone(), "primary"))
            .await
            .unwrap()
            .into_inner(),
        run
    );
    let path = format!("/v1/runs/{}", run.run_id);

    let mut events = client
        .watch(grpc(
            WatchRequest {
                run_id: run.run_id.clone(),
                after_sequence: 1,
            },
            "primary",
        ))
        .await
        .unwrap()
        .into_inner();
    let response = http_request(
        &app,
        Method::GET,
        &format!("{path}/events"),
        "primary",
        Some(1),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut sse = response.into_body().into_data_stream();

    let clock = TestClock::default();
    clock.set(
        u64::try_from(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap(),
    );
    let business = runtrell_testkit::BusinessTool::new("publish");
    let handler = FixtureWorker(runtrell::Runtime {
        store: Arc::new(runtime),
        model: FakeModel::scripted(vec![
            FakeModel::calls(vec![runtrell::ToolCall {
                id: "publication".into(),
                name: "publish".into(),
                arguments: serde_json::json!({"effect_key": run.run_id}),
            }]),
            FakeModel::decision(serde_json::json!({"decision": "keep"})),
        ]),
        tools: vec![business.clone()],
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    });
    // The dispatch pool must be able to acquire ownership even while the
    // handler has no SQL connections available.
    let mut saturated_handler = Some((
        handler_pool.acquire().await.unwrap(),
        handler_pool.acquire().await.unwrap(),
    ));
    assert!(handler_pool.try_acquire().is_none());
    let (stop, shutdown) = watch::channel(false);
    let worker = tokio::spawn(async move {
        run_worker(
            control,
            "fixture-worker",
            WorkerLimits {
                runs: NonZeroUsize::MIN,
                memory_stages: NonZeroUsize::MIN,
                memory_budget_bytes: NonZeroUsize::MIN,
                poll: Duration::from_millis(10),
                lease_ms: 10_000,
                drain: Duration::from_secs(5),
            },
            Arc::new(clock),
            Arc::new(handler),
            &Notify::new(),
            shutdown,
        )
        .await
    });

    let (cursor, terminal) = timeout(Duration::from_secs(15), async {
        let running = events.message().await.unwrap().unwrap();
        assert_eq!(
            running.status.as_ref().unwrap().phase,
            Phase::Running as i32
        );
        let frame = sse.next().await.unwrap().unwrap();
        let data = std::str::from_utf8(&frame)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        assert_eq!(serde_json::from_str::<RunEvent>(data).unwrap(), running);
        let cursor = running.sequence;
        drop(saturated_handler.take());

        // Leave the HTTP body unread while the worker publishes and commits.
        let mut previous = cursor;
        let terminal = loop {
            let event = events.message().await.unwrap().unwrap();
            assert_eq!(event.sequence, previous + 1);
            previous = event.sequence;
            if event.status.as_ref().unwrap().phase == Phase::Succeeded as i32 {
                break event;
            }
        };
        (cursor, terminal)
    })
    .await
    .expect("worker should complete while the SSE subscriber is paused");
    drop(sse);
    drop(events);
    let response = http_request(
        &app,
        Method::GET,
        &format!("{path}/events"),
        "primary",
        Some(cursor),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut resumed = response.into_body().into_data_stream();
    timeout(Duration::from_secs(5), async {
        for sequence in cursor + 1..=terminal.sequence {
            let frame = resumed.next().await.unwrap().unwrap();
            let data = std::str::from_utf8(&frame)
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            let event = serde_json::from_str::<RunEvent>(data).unwrap();
            assert_eq!(event.sequence, sequence);
            if sequence == terminal.sequence {
                assert_eq!(event, terminal);
            }
        }
    })
    .await
    .unwrap();
    drop(resumed);
    stop.send(true).unwrap();
    timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let status = client
        .get_status(grpc(run.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(status.phase, Phase::Succeeded as i32);
    assert_eq!(status.latest_sequence, terminal.sequence);
    assert_eq!(
        status,
        json::<RunStatus>(
            http_request(&app, Method::GET, &path, "primary", None, Body::empty()).await
        )
        .await
    );
    let result = client
        .get_result(grpc(run.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(result.completion_id, format!("completion:{}", run.run_id));
    assert_eq!(result.artifacts.len(), 1);
    let completion_id = serde_json::json!(result.completion_id);
    assert_eq!(
        serde_json::to_value(&status).unwrap()["completionId"],
        completion_id
    );
    assert_eq!(
        serde_json::to_value(&terminal).unwrap()["status"]["completionId"],
        completion_id
    );
    assert_eq!(result.terminal_status.as_ref(), Some(&status));
    assert_eq!(json::<RunRef>(http_submit(&app, &request).await).await, run);
    assert_eq!(
        client
            .get_result(grpc(run.clone(), "primary"))
            .await
            .unwrap()
            .into_inner(),
        result
    );
    assert_eq!(business.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(business.effects.lock().unwrap().len(), 1);
    assert_eq!(
        result,
        json::<RunResult>(
            http_request(
                &app,
                Method::GET,
                &format!("{path}/result"),
                "primary",
                None,
                Body::empty()
            )
            .await
        )
        .await
    );
    sqlx::query("UPDATE execution_service_worker.runs SET output=NULL WHERE id=$1")
        .bind(&run.run_id)
        .execute(&handler_pool)
        .await
        .unwrap();
    assert_error(
        client
            .get_result(grpc(run.clone(), "primary"))
            .await
            .unwrap_err(),
        http_request(
            &app,
            Method::GET,
            &format!("{path}/result"),
            "primary",
            None,
            Body::empty(),
        )
        .await,
        Code::NotFound,
        StatusCode::NOT_FOUND,
        "run_not_found",
    )
    .await;
    assert_eq!(
        client
            .get_status(grpc(run, "primary"))
            .await
            .unwrap()
            .into_inner(),
        status
    );
    assert_eq!(
        json::<serde_json::Value>(
            http_request(&app, Method::GET, &path, "primary", None, Body::empty()).await
        )
        .await["completionId"],
        completion_id
    );
    server.abort();
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn business_key_is_independent_of_service_receipts_and_embedded_admission() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = "execution_service_business_key";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let store = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let runtime = PgStore::connect(pool.clone(), schema, capacity)
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::default(), None)
        .await
        .unwrap();
    let policy = FixturePolicy::new(account);
    let (mut client, server) = start_grpc(Service::new(store, policy.clone())).await;
    let submission = submission("scoped-receipt", "a2a-prefixed");
    let first = client
        .submit(grpc(submission.clone(), "primary"))
        .await
        .unwrap()
        .into_inner();
    let handle = RunHandle {
        tenant: "tenant".into(),
        id: first.run_id.clone(),
    };
    let spec = runtime.get(&handle).await.unwrap().spec;
    assert_eq!(spec.request_key, "a2a:1.0:business-key");
    assert_eq!(runtime.find_request(&spec).await.unwrap(), None);

    let embedded_spec = RunSpec::new(
        "tenant",
        "a2a:1.0:business-key",
        policy.account.clone(),
        "a2a-prefixed",
    );
    let embedded_spec = RunSpec {
        principal: "principal".into(),
        ..embedded_spec
    };
    let embedded = runtime.start(embedded_spec.clone()).await.unwrap();
    assert_ne!(embedded, handle);
    assert_eq!(
        runtime.start(embedded_spec.clone()).await.unwrap(),
        embedded
    );
    assert_eq!(
        runtime.find_request(&embedded_spec).await.unwrap(),
        Some(embedded.clone())
    );

    let other_source = client
        .submit(grpc(submission.clone(), "other-source"))
        .await
        .unwrap()
        .into_inner();
    let other_handle = RunHandle {
        tenant: "tenant".into(),
        id: other_source.run_id.clone(),
    };
    assert_ne!(other_handle, handle);
    assert_ne!(other_handle, embedded);
    assert_eq!(
        runtime.get(&other_handle).await.unwrap().spec.request_key,
        "a2a:1.0:business-key"
    );
    assert_eq!(
        client
            .submit(grpc(submission, "primary"))
            .await
            .unwrap()
            .into_inner(),
        first
    );

    let a2a = runtrell::a2a::router(
        std::sync::Arc::new(runtime.clone()),
        policy,
        std::sync::Arc::new(runtrell::ObservationStream::new(8)),
        "https://example.com/a2a",
    );
    assert_eq!(a2a_lookup(&a2a, &handle.id).await["error"]["code"], -32001);
    assert_eq!(
        a2a_lookup(&a2a, &embedded.id).await["result"]["id"],
        embedded.id
    );

    // Updating a service root also has to remain independent of the embedded key.
    runtime.cancel(&handle, "fixture").await.unwrap();
    assert_eq!(
        runtime.find_request(&embedded_spec).await.unwrap(),
        Some(embedded)
    );
    server.abort();
    drop_admission_fixture(&pool, schema).await;
}

#[path = "conformance/acceptance_boundary.rs"]
mod acceptance_boundary;
#[path = "conformance/host_schema.rs"]
mod host_schema;
#[path = "conformance/run_spec.rs"]
mod run_spec;

#[tokio::test]
async fn storage_byte_limit_is_visible_as_terminal_failure() {
    let pool = runtrell_postgres::pool_options()
        .connect(
            &std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("disposable PostgreSQL required"),
        )
        .await
        .unwrap();
    let schema = "execution_service_storage_byte_limit";
    Store::initialize(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    let store = create_admission_fixture(&pool, schema, Capacity::default()).await;
    let runtime = PgStore::connect(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let app = Service::new(store, FixturePolicy::new(account)).http();
    let response = http_submit(&app, &submission("byte-limit", "first")).await;
    let reference: RunRef = json(response).await;
    let handle = RunHandle {
        tenant: "tenant".into(),
        id: reference.run_id,
    };
    let claim = runtime.claim(&handle, "worker", 0, 100).await.unwrap();
    runtime
        .terminate(&claim, runtrell::Terminal::StorageByteLimit, 1)
        .await
        .unwrap();
    let response = http_request(
        &app,
        Method::GET,
        &format!("/v1/runs/{}", handle.id),
        "primary",
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let status: RunStatus = json(response).await;
    assert_eq!(status.phase, Phase::Failed as i32);
    assert_eq!(status.reason, "storage_byte_limit");
    assert!(
        serde_json::to_value(&status)
            .unwrap()
            .get("completionId")
            .is_none()
    );
    assert!(
        Failure::from(runtrell::Error::StorageByteLimit)
            .detail()
            .retry_after
            .is_none()
    );
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn failed_service_ddl_rolls_back_runtime_initialization() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_admission_ddl() RETURNS event_trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             IF EXISTS (SELECT FROM pg_event_trigger_ddl_commands()
                        WHERE classid = 'pg_class'::regclass
                          AND objid = to_regclass('atomic_initialization.service_admissions')) THEN
                 RAISE EXCEPTION 'injected admission DDL failure';
             END IF;
         END $$;
         CREATE EVENT TRIGGER reject_admission_ddl ON ddl_command_end
         WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION public.reject_admission_ddl()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let schema = "atomic_initialization";
    let result = Store::initialize(pool.clone(), schema, Capacity::default()).await;
    sqlx::raw_sql(
        "DROP EVENT TRIGGER reject_admission_ddl; DROP FUNCTION public.reject_admission_ddl()",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(result.is_err());
    let exists: bool = sqlx::query_scalar("SELECT to_regnamespace($1) IS NOT NULL")
        .bind(schema)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !exists,
        "runtime schema survived failed service initialization"
    );
    Store::initialize(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    PgStore::initialize(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    create_admission_fixture(&pool, schema, Capacity::default()).await;
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn installed_functions_pin_the_search_path() {
    let pool = runtrell_postgres::pool_options()
        .connect(
            &std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("disposable PostgreSQL required"),
        )
        .await
        .unwrap();
    let schema = "runtime_function_paths";
    Store::initialize(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    let functions: Vec<(String, Option<Vec<String>>)> = sqlx::query_as(
        "SELECT p.oid::regprocedure::text, p.proconfig
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = $1
         ORDER BY 1",
    )
    .bind(schema)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!functions.is_empty());
    for (name, settings) in functions {
        // Initialization enables quote_all_identifiers, which can quote both names.
        assert!(
            settings.iter().flatten().any(|setting| matches!(
                setting.as_str(),
                "search_path=pg_catalog, pg_temp" | r#"search_path="pg_catalog", "pg_temp""#
            )),
            "{name} must have the fixed search path: {settings:?}"
        );
    }
}

#[tokio::test]
async fn service_event_sequence_uses_postgresql_addition() {
    let pool = runtrell_postgres::pool_options()
        .connect(
            &std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("disposable PostgreSQL required"),
        )
        .await
        .unwrap();
    let schema = "runtime_event_sequence";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let store = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let runtime = PgStore::connect(pool.clone(), schema, capacity)
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::default(), None)
        .await
        .unwrap();
    let app = Service::new(store, FixturePolicy::new(account)).http();
    let response = http_submit(&app, &submission("event-sequence", "first")).await;
    let reference: RunRef = json(response).await;

    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(
        "CREATE SCHEMA fixture_arithmetic;
         CREATE FUNCTION fixture_arithmetic.add(bigint, integer) RETURNS bigint
         LANGUAGE sql IMMUTABLE AS 'SELECT 42::bigint';
         CREATE OPERATOR fixture_arithmetic.+ (
             FUNCTION = fixture_arithmetic.add, LEFTARG = bigint, RIGHTARG = integer
         );
         SET LOCAL search_path = fixture_arithmetic, pg_catalog;",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let caller_addition: i64 = sqlx::query_scalar("SELECT 1::bigint + 1")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(caller_addition, 42);
    sqlx::query("UPDATE runtime_event_sequence.runs SET cancel = 'test' WHERE id = $1")
        .bind(&reference.run_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let sequences: Vec<i64> = sqlx::query_scalar(
        "SELECT sequence FROM runtime_event_sequence.service_events WHERE run_id = $1 ORDER BY sequence",
    )
    .bind(&reference.run_id)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(sequences, [1, 2]);
    tx.rollback().await.unwrap();
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn service_connect_requires_an_installed_service_definition() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = "runtime_only";
    PgStore::initialize(pool.clone(), schema, Capacity::default())
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE runtime_only.service_admissions (unrelated int);
         CREATE TABLE runtime_only.service_events (unrelated int)",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert!(
        Store::connect(pool, schema, Capacity::default())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn admission_login_can_submit_cancel_and_erase_without_writing_execution_outcomes() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = "admission_login_contract";
    let capacity = Capacity {
        service_principal_queue: 1,
        ..Capacity::default()
    };
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let runtime = PgStore::connect(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let account = runtime
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE ROLE direct_reception LOGIN;
         CREATE ROLE inherited_reception LOGIN;
         CREATE ROLE reception_rights NOLOGIN;
         CREATE ROLE extra_rights NOLOGIN;
         CREATE ROLE trusted_dispatch LOGIN;
         CREATE ROLE payload_cleanup LOGIN;
         GRANT reception_rights TO inherited_reception;
         GRANT extra_rights TO inherited_reception WITH INHERIT FALSE, SET TRUE;
         GRANT USAGE ON SCHEMA admission_login_contract TO extra_rights;",
    )
    .execute(&pool)
    .await
    .unwrap();
    grant_admission(&pool, schema, "direct_reception").await;
    grant_admission(&pool, schema, "reception_rights").await;
    let direct = connect_as_login(&pool, "direct_reception").await;
    let api_pool = connect_as_login(&pool, "inherited_reception").await;
    for column in ["spec", "request_spec", "checkpoint", "output"] {
        let readable: bool = sqlx::query_scalar(
            "SELECT has_column_privilege('admission_login_contract.runs',$1,'SELECT')",
        )
        .bind(column)
        .fetch_one(&api_pool)
        .await
        .unwrap();
        assert!(!readable, "admission can read Run {column}");
    }
    let error = sqlx::query("SELECT admission_login_contract.run_has_retained_effects($1,$2)")
        .bind("tenant")
        .bind("unavailable")
        .execute(&api_pool)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    check_documented_privileges(&direct, schema, 0).await;
    check_documented_privileges(&api_pool, schema, 0).await;
    for (heading, predicate) in [
        ("#### Table, view and sequence privileges", "all"),
        ("#### Function execute privileges", "yes"),
    ] {
        assert!(
            privilege_matrix(heading, 3)
                .values()
                .all(|grant| *grant == predicate)
        );
    }
    let owned: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (
            SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname=$1 AND c.relowner<>current_user::regrole
         ) AND NOT EXISTS (
            SELECT FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
            WHERE n.nspname=$1 AND p.proowner<>current_user::regrole
         )",
    )
    .bind(schema)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(owned);

    for (privilege, object, grantee, login) in [
        ("INSERT, UPDATE", "runs", "direct_reception", &direct),
        ("INSERT (state)", "runs", "direct_reception", &direct),
        ("UPDATE (state)", "runs", "reception_rights", &api_pool),
        ("UPDATE (completion)", "runs", "reception_rights", &api_pool),
        ("SELECT (spec)", "runs", "direct_reception", &direct),
        ("SELECT", "service_admissions", "extra_rights", &api_pool),
        ("SELECT", "service_events", "extra_rights", &api_pool),
        (
            "INSERT (snapshot)",
            "service_events",
            "reception_rights",
            &api_pool,
        ),
        ("DELETE", "service_events", "extra_rights", &api_pool),
        ("UPDATE (id)", "runs", "direct_reception", &direct),
        (
            "INSERT",
            "service_admissions",
            "reception_rights",
            &api_pool,
        ),
        (
            "UPDATE (settled)",
            "attempts",
            "reception_rights",
            &api_pool,
        ),
        (
            "UPDATE (used)",
            "budget_accounts",
            "extra_rights",
            &api_pool,
        ),
    ] {
        let object = format!("{schema}.{object}");
        sqlx::raw_sql(&format!("GRANT {privilege} ON {object} TO {grantee}"))
            .execute(&pool)
            .await
            .unwrap();
        let result = Store::connect(login.clone(), schema, capacity.clone()).await;
        assert!(
            matches!(result, Err(Failure { kind: Kind::Denied })),
            "{privilege} on {object} for {grantee}: {:?}",
            result.err()
        );
        sqlx::raw_sql(&format!("REVOKE {privilege} ON {object} FROM {grantee}"))
            .execute(&pool)
            .await
            .unwrap();
    }
    for verb in ["GRANT", "REVOKE"] {
        let preposition = if verb == "GRANT" { "TO" } else { "FROM" };
        sqlx::query(&format!(
            "{verb} EXECUTE ON FUNCTION {schema}.finish_run_erasure(text,text,jsonb) {preposition} extra_rights"
        )).execute(&pool).await.unwrap();
        if verb == "GRANT" {
            assert!(matches!(
                Store::connect(api_pool.clone(), schema, capacity.clone()).await,
                Err(Failure { kind: Kind::Denied })
            ));
        }
    }
    assert!(matches!(
        Store::connect(pool.clone(), schema, capacity.clone()).await,
        Err(Failure { kind: Kind::Denied })
    ));

    let direct_store = Store::connect(direct.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let direct_app = Service::new(direct_store, FixturePolicy::new(account.clone())).http();
    // These no-op statements still require write privileges on the named columns.
    for statement in [
        "INSERT INTO admission_login_contract.service_admissions SELECT tenant, principal, request_source, idempotency_key, specification_digest, input_revision, run_id FROM admission_login_contract.service_admissions WHERE false",
        "UPDATE admission_login_contract.service_admissions SET principal=principal WHERE false",
        "UPDATE admission_login_contract.runs SET id=DEFAULT WHERE false",
        "UPDATE admission_login_contract.attempts SET settled=settled WHERE false",
        "UPDATE admission_login_contract.budget_accounts SET used=used WHERE false",
    ] {
        for login in [&direct, &api_pool] {
            let error = sqlx::query(statement).execute(login).await.unwrap_err();
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("42501"),
                "{statement}",
            );
        }
    }
    let direct_run: RunRef =
        json(http_submit(&direct_app, &submission("direct", "first")).await).await;
    let api_store = Store::connect(api_pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let app = Service::new(api_store, FixturePolicy::new(account.clone())).http();
    assert_eq!(
        json::<RunRef>(http_submit(&app, &submission("direct", "first")).await).await,
        direct_run
    );
    let direct_status: RunStatus = json(
        http_request(
            &direct_app,
            Method::POST,
            &format!("/v1/runs/{}:cancel", direct_run.run_id),
            "primary",
            None,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(direct_status.phase, Phase::Canceled as i32);

    let mut stale = direct
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .unwrap();
    sqlx::query(
        "SELECT * FROM admission_login_contract.owned_service_events('tenant',$1,'principal','source',NULL)"
    )
        .bind(&direct_run.run_id)
        .execute(&mut *stale)
        .await
        .unwrap();
    let request = submission("restricted", "first");
    let run: RunRef = json(http_submit(&app, &request).await).await;
    assert_eq!(json::<RunRef>(http_submit(&app, &request).await).await, run);
    let handle = RunHandle {
        tenant: "tenant".into(),
        id: run.run_id.clone(),
    };

    let operation = "SELECT admission_login_contract.cancel_run($1,$2,$3,$4)";
    for (tenant, principal, source) in [
        ("other", "principal", "source"),
        ("tenant", "other", "source"),
        ("tenant", "principal", "other"),
    ] {
        for login in [&direct, &api_pool] {
            let visible: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM admission_login_contract.owned_service_events($1,$2,$3,$4,0)",
            )
            .bind(tenant)
            .bind(&handle.id)
            .bind(principal)
            .bind(source)
            .fetch_one(login)
            .await
            .unwrap();
            assert_eq!(visible, 0);
            let error = sqlx::query(operation)
                .bind(tenant)
                .bind(&handle.id)
                .bind(principal)
                .bind(source)
                .execute(login)
                .await
                .unwrap_err();
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("RT002")
            );
        }
    }
    assert_eq!(
        runtime.get(&handle).await.unwrap().state,
        runtrell::RunState::Queued
    );

    let (spec, fingerprint, specification_digest, revision): (serde_json::Value, String, String, String) =
        sqlx::query_as("SELECT r.request_spec, r.request_fingerprint, a.specification_digest, a.input_revision
                       FROM admission_login_contract.runs r JOIN admission_login_contract.service_admissions a
                       ON (r.tenant,r.id)=(a.tenant,a.run_id) WHERE r.id=$1")
        .bind(&handle.id).fetch_one(&pool).await.unwrap();
    let admit = |key: &'static str| {
        sqlx::query_scalar::<_, String>(
            "SELECT admission_login_contract.admit_run($1,$1,$2,NULL,'source',$3,$4,$5,0)",
        )
        .bind(spec.clone())
        .bind(fingerprint.clone())
        .bind(key)
        .bind(specification_digest.clone())
        .bind(revision.clone())
    };
    assert_eq!(
        admit("restricted").fetch_one(&direct).await.unwrap(),
        handle.id
    );
    let full = admit("overflow").fetch_one(&api_pool).await.unwrap_err();
    assert_eq!(
        full.as_database_error().unwrap().code().as_deref(),
        Some("RT001")
    );
    let stale_write = admit("stale").fetch_one(&mut *stale).await.unwrap_err();
    assert_eq!(
        stale_write.as_database_error().unwrap().code().as_deref(),
        Some("40001")
    );
    stale.rollback().await.unwrap();

    let runs = "admission_login_contract.runs";
    let restricted: bool = sqlx::query_scalar(
        "SELECT NOT has_any_column_privilege('admission_login_contract.runs', 'INSERT')
            AND NOT has_column_privilege('admission_login_contract.runs', 'state', 'UPDATE')
            AND NOT has_column_privilege('admission_login_contract.runs', 'completion', 'UPDATE')
            AND NOT has_any_column_privilege('admission_login_contract.service_events', 'SELECT, INSERT, UPDATE')
            AND NOT has_table_privilege('admission_login_contract.service_events', 'DELETE, TRUNCATE')",
    )
    .fetch_one(&api_pool)
    .await
    .unwrap();
    assert!(restricted);

    let mut child_spec = RunSpec::new("tenant", "child", account, "input");
    child_spec.parent = Some(handle.clone());
    child_spec.transcript = runtrell::TranscriptPolicy::PurgeOnFailure;
    let child = runtime.start(child_spec).await.unwrap();
    let cancel_path = format!("/v1/runs/{}:cancel", run.run_id);
    let canceled: RunStatus = json(
        http_request(
            &app,
            Method::POST,
            &cancel_path,
            "primary",
            None,
            Body::empty(),
        )
        .await,
    )
    .await;
    assert_eq!(canceled.phase, Phase::Canceled as i32);
    let child_record = runtime.get(&child).await.unwrap();
    assert_eq!(
        child_record.state,
        runtrell::RunState::Terminal(runtrell::Terminal::Cancelled("client_canceled".into()))
    );
    assert!(child_record.transcript_purged());
    assert_eq!(
        canceled,
        json::<RunStatus>(
            http_request(
                &app,
                Method::POST,
                &cancel_path,
                "primary",
                None,
                Body::empty()
            )
            .await
        )
        .await
    );
    let projection =
        "SELECT key FROM admission_login_contract.owned_service_result_run($1,$2,$3,$4) r
        CROSS JOIN LATERAL jsonb_object_keys(to_jsonb(r)) AS columns(key) ORDER BY key";
    let keys = |principal: &'static str| {
        sqlx::query_scalar::<_, String>(projection)
            .bind(&handle.tenant)
            .bind(&handle.id)
            .bind(principal)
            .bind("source")
            .fetch_all(&api_pool)
    };
    assert_eq!(
        keys("principal").await.unwrap(),
        [
            "completion",
            "configuration_revision",
            "run_id",
            "sequence",
            "snapshot"
        ]
    );
    assert!(keys("unrelated").await.unwrap().is_empty());
    let data = runtrell::data::DataStore::memory(runtrell::data::StoragePolicy::default());
    sqlx::query("SELECT admission_login_contract.request_service_erasure($1,$2,$3,$4)")
        .bind(&handle.tenant)
        .bind(&handle.id)
        .bind("principal")
        .bind("source")
        .execute(&api_pool)
        .await
        .unwrap();
    let eraser_pool = connect_as_login(&pool, "payload_cleanup").await;
    grant_payload_cleanup(&pool, schema, "payload_cleanup").await;
    grant_documented_role(
        &pool,
        schema,
        "trusted_dispatch",
        "#### Worker grants",
        "runtime_worker",
    )
    .await;
    let worker_pool = connect_as_login(&pool, "trusted_dispatch").await;
    let worker = PgStore::connect(worker_pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let eraser = PgStore::connect(eraser_pool.clone(), schema, capacity)
        .await
        .unwrap();
    assert!(matches!(
        eraser.erase_staged_payloads(&handle, &data).await,
        Err(runtrell::Error::Pending(_))
    ));
    worker.stage_erasure(&handle, 0).await.unwrap();
    check_documented_privileges(&worker_pool, schema, 1).await;
    check_documented_privileges(&eraser_pool, schema, 2).await;
    for (login, targets) in [
        (&direct, None),
        (&api_pool, None),
        (&worker_pool, None),
        (&eraser_pool, None),
        (&eraser_pool, Some(serde_json::json!([handle]))),
    ] {
        let error = sqlx::query("SELECT admission_login_contract.finish_run_erasure($1,$2,$3)")
            .bind(&handle.tenant)
            .bind(&handle.id)
            .bind(targets)
            .execute(login)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("42501")
        );
    }
    assert_eq!(
        runtime.erasure_status(&handle).await.unwrap(),
        Some(runtrell_postgres::RunErasureState::Pending)
    );
    eraser.erase_staged_payloads(&handle, &data).await.unwrap();
    eraser.erase_staged_payloads(&handle, &data).await.unwrap();
    assert_eq!(
        runtime.erasure_status(&handle).await.unwrap(),
        Some(runtrell_postgres::RunErasureState::Done)
    );

    let request_writable: bool = sqlx::query_scalar(
        "SELECT has_column_privilege('admission_login_contract.attempts', 'request', 'UPDATE')",
    )
    .fetch_one(&worker_pool)
    .await
    .unwrap();
    assert!(!request_writable);
    let error = sqlx::query(&format!("UPDATE {runs} SET checkpoint = NULL WHERE id=$1"))
        .bind(&handle.id)
        .execute(&worker_pool)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("55000")
    );

    let second: RunRef = json(http_submit(&app, &submission("worker", "first")).await).await;
    let second = RunHandle {
        tenant: "tenant".into(),
        id: second.run_id,
    };
    let mut transaction = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE trusted_dispatch")
        .execute(&mut *transaction)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query(&format!(
            "UPDATE {runs} SET state=$1, completion=$2 WHERE id=$3"
        ))
        .bind(serde_json::json!({"Terminal":"Succeeded"}))
        .bind("completion")
        .bind(&second.id)
        .execute(&mut *transaction)
        .await
        .unwrap()
        .rows_affected(),
        1
    );
    transaction.commit().await.unwrap();
    sqlx::query("SELECT admission_login_contract.request_service_erasure($1,$2,$3,$4)")
        .bind(&second.tenant)
        .bind(&second.id)
        .bind("principal")
        .bind("source")
        .execute(&api_pool)
        .await
        .unwrap();
    worker.stage_erasure(&second, 0).await.unwrap();
    eraser.erase_staged_payloads(&second, &data).await.unwrap();
    let completion: Option<String> =
        sqlx::query_scalar(&format!("SELECT completion FROM {runs} WHERE id=$1"))
            .bind(&second.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(completion.is_none());
    // The result query can run after a host deletion, even if the owner
    // was verified before it. Check the projection on both sides of deletion.
    let result_snapshot = || {
        sqlx::query_scalar::<_, Option<serde_json::Value>>(
            "SELECT snapshot FROM admission_login_contract.owned_service_result_run($1,$2,$3,$4)",
        )
        .bind(&second.tenant)
        .bind(&second.id)
        .bind("principal")
        .bind("source")
        .fetch_optional(&api_pool)
    };
    assert_eq!(result_snapshot().await.unwrap(), Some(None));
    assert_eq!(
        sqlx::query(&format!("DELETE FROM {runs} WHERE tenant=$1 AND id=$2"))
            .bind(&second.tenant)
            .bind(&second.id)
            .execute(&pool)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    assert_eq!(result_snapshot().await.unwrap(), None);

    let working: RunRef = json(http_submit(&app, &submission("working", "first")).await).await;
    let working = RunHandle {
        tenant: "tenant".into(),
        id: working.run_id,
    };
    let claim = worker.claim(&working, "dispatch", 1, 10).await.unwrap();
    let dispatch = runtrell::DispatchRequest::new(
        "tool",
        runtrell::OperationKind::Tool,
        "fake",
        serde_json::json!({}),
        Amount::new(10, 10),
    );
    let attempt = worker.begin(&claim, dispatch, 1).await.unwrap();
    worker.mark_sent(&claim, &attempt.id, 1).await.unwrap();
    sqlx::query(operation)
        .bind(&working.tenant)
        .bind(&working.id)
        .bind("principal")
        .bind("source")
        .execute(&api_pool)
        .await
        .unwrap();
    let record = runtime.get(&working).await.unwrap();
    assert_eq!(record.stop, runtrell::Progress::Pending);
    assert_eq!(record.cleanup, runtrell::Progress::Pending);

    worker
        .record(
            &claim,
            &attempt.id,
            runtrell::ExternalResult::Applied {
                output: serde_json::Value::Null,
                usage: runtrell::Usage::measured(1, 0, 0),
                external_id: None,
                physical_evidence: None,
            },
            2,
        )
        .await
        .unwrap();
    worker
        .cleanup(
            &claim,
            runtrell::Progress::Confirmed,
            runtrell::Progress::Confirmed,
            2,
        )
        .await
        .unwrap();
    sqlx::query("SELECT admission_login_contract.request_service_erasure($1,$2,$3,$4)")
        .bind(&working.tenant)
        .bind(&working.id)
        .bind("principal")
        .bind("source")
        .execute(&api_pool)
        .await
        .unwrap();
    worker
        .stage_erasure(&working, claim.lease_until)
        .await
        .unwrap();
    eraser.erase_staged_payloads(&working, &data).await.unwrap();
    let attempts = "admission_login_contract.attempts";
    let scrubbed: bool = sqlx::query_scalar(&format!(
        "SELECT request->>'target' = '' FROM {attempts} WHERE id=$1"
    ))
    .bind(&attempt.id)
    .fetch_one(&worker_pool)
    .await
    .unwrap();
    assert!(scrubbed);
    let error = sqlx::query(&format!("UPDATE {attempts} SET state=state WHERE id=$1"))
        .bind(&attempt.id)
        .execute(&worker_pool)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("55000")
    );

    drop(app);
    drop(direct_app);
    eraser_pool.close().await;
    worker_pool.close().await;
    api_pool.close().await;
    direct.close().await;
    sqlx::raw_sql(
        "DROP SCHEMA admission_login_contract CASCADE;
         DROP ROLE direct_reception, inherited_reception, reception_rights, extra_rights, trusted_dispatch, payload_cleanup;",
    )
    .execute(&pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn cancel_settled_run_allows_erasure_after_restart() {
    cancel_without_work_allows_erasure("cancel_settled", CancelPoint::Settled).await;
}

#[tokio::test]
async fn cancel_after_prior_phase_purge_allows_erasure_after_restart() {
    cancel_without_work_allows_erasure("cancel_after_phase", CancelPoint::Opened).await;
}

#[tokio::test]
async fn cancel_after_phase_seal_retries_purge_until_it_releases_capacity() {
    cancel_without_work_allows_erasure("cancel_sealed_phase", CancelPoint::Sealed).await;
}

#[derive(PartialEq)]
enum CancelPoint {
    Settled,
    Sealed,
    Opened,
}

struct PhaseCleanup {
    store: PgStore,
    data: runtrell::data::DataStore,
    calls: std::sync::atomic::AtomicUsize,
}

impl runtrell::Finalizer for PhaseCleanup {
    fn finalize(
        &self,
        _: &runtrell::RunRecord,
        _: serde_json::Value,
        _: runtrell::ValidationReceipt,
    ) -> runtrell::Result<runtrell::Completion> {
        panic!("cancellation cannot finalize a Run")
    }

    fn prepare_next_phase(
        &self,
        run: &runtrell::RunRecord,
        seal: &runtrell::PhaseSeal,
    ) -> runtrell::Result<runtrell::PhaseInput> {
        use std::sync::atomic::Ordering::SeqCst;

        assert_eq!(seal.phase, "capture");
        assert!(matches!(
            run.state,
            runtrell::RunState::Terminal(runtrell::Terminal::Cancelled(_))
        ));
        let call = self.calls.fetch_add(1, SeqCst);
        if call == 0 {
            return Err(runtrell::Error::Pending("phase payload purge".into()));
        }
        self.data.erase_run(&run.handle)?;
        if call == 1 {
            // Interrupt confirmation after the payload deletion has committed.
            self.store.fail_next_write();
        }
        Ok(runtrell::PhaseInput {
            input: "must not open the next phase".into(),
            ..Default::default()
        })
    }
}

async fn retry_cancelled_phase_purge(
    worker: &PgStore,
    run: &RunHandle,
    data: runtrell::data::DataStore,
    check_full: impl AsyncFn(),
) {
    use runtrell::data::{Access, Namespace, WorkspaceStore};
    use runtrell_testkit::{DecisionValidator, FakeModel, FakePolicy, TestClock};
    use std::sync::{Arc, atomic::Ordering::SeqCst};

    let clock = TestClock::default();
    let runtime = runtrell::Runtime {
        store: Arc::new(worker.clone()),
        model: FakeModel::scripted(vec![]),
        tools: Vec::<runtrell_testkit::BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: clock.clone(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(PhaseCleanup {
            store: worker.clone(),
            data: data.clone(),
            calls: 0.into(),
        }),
    };
    let first = worker.claim_next("first", 16, 10).await.unwrap().unwrap();
    assert_eq!(&first.run, run);
    clock.set(16);
    let pending = runtime.drive_claimed(&first, &|| false).await.unwrap();
    assert_eq!(runtime.finalizer.calls.load(SeqCst), 1);
    assert!(pending.pending_phase().is_some());
    worker.handoff(&first, "phase purge", 17, 16).await.unwrap();
    check_full().await;

    let interrupted = worker.claim_next("second", 17, 10).await.unwrap().unwrap();
    assert_eq!(&interrupted.run, run);
    clock.set(17);
    assert_eq!(
        runtime
            .drive_claimed(&interrupted, &|| false)
            .await
            .unwrap_err(),
        runtrell::Error::Storage
    );
    assert_eq!(runtime.finalizer.calls.load(SeqCst), 2);
    assert!(worker.get(run).await.unwrap().pending_phase().is_some());
    let access = Access::owner(Namespace {
        owner: run.clone(),
        agent: "fixture".into(),
    });
    assert_eq!(
        data.snapshot(&access).await.unwrap_err(),
        runtrell::Error::Closed
    );
    // Lose the worker after payload deletion, before purge confirmation or handoff.
    check_full().await;
    assert!(worker.claim_next("early", 26, 10).await.unwrap().is_none());
    let takeover = worker
        .claim_next("replacement", 27, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&takeover.run, run);
    clock.set(27);
    let purged = runtime.drive_claimed(&takeover, &|| false).await.unwrap();
    assert_eq!(runtime.finalizer.calls.load(SeqCst), 3);
    assert!(purged.transcript_purged());
    assert!(purged.spec.input.is_empty());
    assert_eq!(purged.phase.unwrap().seals[0].purged_at, Some(27));
    worker.handoff(&takeover, "terminal", 27, 27).await.unwrap();
    assert!(worker.claim_next("done", 28, 10).await.unwrap().is_none());
}

async fn cancel_without_work_allows_erasure(schema: &str, point: CancelPoint) {
    use runtrell::data::{Access, DataStore, Namespace, StoragePolicy, WorkspaceStore};

    let outcomes = runtrell::test_outcomes::guard();
    let pool = runtrell_postgres::pool_options()
        .connect(&std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("isolated test database"))
        .await
        .unwrap();
    let capacity = Capacity {
        service_principal_queue: 1,
        ..Capacity::default()
    };
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let worker_pool = runtrell_postgres::pool_options()
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let worker = PgStore::connect(worker_pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let account = worker
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let admission = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let login = admission_pool(&pool, &format!("{schema}_login")).await;
    let eraser_role = format!("{schema}_eraser");
    sqlx::query(&format!("CREATE ROLE {eraser_role} LOGIN"))
        .execute(&pool)
        .await
        .unwrap();
    grant_payload_cleanup(&pool, schema, &eraser_role).await;
    let eraser_login = admission_pool(&pool, &eraser_role).await;

    let phased = point != CancelPoint::Settled;
    let mut spec = RunSpec::new("tenant", "business-key", account, "first phase body");
    spec.principal = "principal".into();
    spec.transcript = runtrell::TranscriptPolicy::PurgeOnFailure;
    if phased {
        spec.phases = ["capture", "review"]
            .into_iter()
            .map(|id| runtrell::PhaseConfig {
                id: id.into(),
                tools: ["tool".into()].into(),
                completion: runtrell::CompletionPolicy::default(),
            })
            .collect();
    }
    let mut requested = serde_json::json!(spec);
    if !phased {
        let fields = requested.as_object_mut().unwrap();
        fields.remove("session");
        fields.remove("parent");
    }
    let phase = spec.initialize_phases().unwrap();
    let effective = if phased {
        serde_json::json!(spec)
    } else {
        requested.clone()
    };
    let fingerprint = runtrell::digest(&requested);
    let admit_sql = format!(
        "SELECT {schema}.admit_run($1,$2,$3,$4,'source',$5,'fixture-digest','input-revision',0)"
    );
    let admit = |key: &'static str| {
        sqlx::query_scalar::<_, String>(&admit_sql)
            .bind(requested.clone())
            .bind(effective.clone())
            .bind(&fingerprint)
            .bind(phase.as_ref().map(|_| fingerprint.as_str()))
            .bind(key)
    };
    let run = RunHandle {
        tenant: spec.tenant.clone(),
        id: admit("first").fetch_one(&login).await.unwrap(),
    };
    let claim = worker.claim(&run, "worker", 1, 10).await.unwrap();
    let op = worker
        .begin(
            &claim,
            runtrell::DispatchRequest::new(
                "tool",
                runtrell::OperationKind::Tool,
                "tool",
                serde_json::json!("tool input"),
                Amount::default(),
            ),
            1,
        )
        .await
        .unwrap();
    worker.mark_sent(&claim, &op.id, 2).await.unwrap();
    worker
        .record(
            &claim,
            &op.id,
            runtrell::ExternalResult::Applied {
                output: serde_json::json!("tool output"),
                external_id: None,
                usage: runtrell::Usage::measured(0, 0, 0),
                physical_evidence: None,
            },
            3,
        )
        .await
        .unwrap();
    let operations = worker.list_operations(&run).await.unwrap();
    assert_eq!(operations.len(), 1);
    assert!(operations[0].settled);
    if phased {
        let revision = worker.get(&run).await.unwrap().revision;
        let completion = completion(&spec);
        worker
            .seal_phase(&claim, revision, completion.output, completion.receipt, 4)
            .await
            .unwrap();
    }
    if point == CancelPoint::Opened {
        let next = worker.claim(&run, "worker", 5, 10).await.unwrap();
        let revision = worker.get(&run).await.unwrap().revision;
        let opened = worker
            .open_phase(
                &next,
                revision,
                runtrell::PhaseInput {
                    input: "next phase body".into(),
                    ..Default::default()
                },
                6,
            )
            .await
            .unwrap();
        assert_eq!(opened.phase.unwrap().seals[0].purged_at, Some(6));
    }
    if !phased {
        // A settled Run can be canceled after the last worker yielded its slot.
        worker.handoff(&claim, "waiting", 8, 7).await.unwrap();
    }
    let full = admit("next").fetch_one(&login).await.unwrap_err();
    assert_eq!(
        full.as_database_error().unwrap().code().as_deref(),
        Some("RT001")
    );

    let data = DataStore::memory(StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner: run.clone(),
        agent: "fixture".into(),
    });
    data.write(&access, "body.txt", None, b"run body")
        .await
        .unwrap();
    sqlx::query(&format!(
        "SELECT {schema}.cancel_run('tenant',$1,'principal','source')"
    ))
    .bind(&run.id)
    .execute(&login)
    .await
    .unwrap();

    drop(admission);
    drop(worker);
    worker_pool.close().await;
    let restarted_pool = runtrell_postgres::pool_options()
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let worker = PgStore::connect(restarted_pool, schema, capacity.clone())
        .await
        .unwrap();
    let eraser = PgStore::connect(eraser_login.clone(), schema, capacity)
        .await
        .unwrap();
    let canceled = worker.get(&run).await.unwrap();
    assert_eq!(
        canceled.state,
        runtrell::RunState::Terminal(runtrell::Terminal::Cancelled("client_canceled".into()))
    );
    assert_eq!(canceled.cleanup, runtrell::Progress::NotRequired);
    if !phased {
        let full = admit("next").fetch_one(&login).await.unwrap_err();
        assert_eq!(
            full.as_database_error().unwrap().code().as_deref(),
            Some("RT001"),
            "waiting for transcript purge still occupies the service queue"
        );
        let cleanup_claim = worker.claim_next("cleanup", 16, 10).await.unwrap().unwrap();
        assert_eq!(cleanup_claim.run, run);
        let purged = worker.get(&run).await.unwrap();
        assert!(purged.transcript_purged());
        assert!(purged.spec.input.is_empty());
        assert!(
            worker.list_operations(&run).await.unwrap()[0]
                .request
                .input
                .is_null()
        );
        worker
            .handoff(&cleanup_claim, "terminal", 17, 17)
            .await
            .unwrap();
        assert!(
            worker
                .claim_next("cleanup", 18, 10)
                .await
                .unwrap()
                .is_none()
        );
        assert_ne!(admit("next").fetch_one(&login).await.unwrap(), run.id);
    }
    if point == CancelPoint::Sealed {
        retry_cancelled_phase_purge(&worker, &run, data.clone(), async || {
            let full = admit("next").fetch_one(&login).await.unwrap_err();
            assert_eq!(
                full.as_database_error().unwrap().code().as_deref(),
                Some("RT001")
            );
        })
        .await;
        assert_ne!(admit("next").fetch_one(&login).await.unwrap(), run.id);
    }
    sqlx::query(&format!(
        "SELECT {schema}.request_service_erasure('tenant',$1,'principal','source')"
    ))
    .bind(&run.id)
    .execute(&login)
    .await
    .unwrap();
    worker.stage_erasure(&run, 20).await.unwrap();
    eraser.erase_staged_payloads(&run, &data).await.unwrap();
    assert_eq!(
        worker.erasure_status(&run).await.unwrap(),
        Some(runtrell_postgres::RunErasureState::Done)
    );
    let scrubbed: bool = sqlx::query_scalar(&format!(
        "SELECT spec->>'input' = '' AND request_spec->>'input' = '' AND phase IS NULL
         FROM {schema}.runs WHERE (tenant,id)=($1,$2)"
    ))
    .bind(&run.tenant)
    .bind(&run.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(scrubbed);
    assert_eq!(
        data.snapshot(&access).await.unwrap_err(),
        runtrell::Error::Closed
    );
    if point == CancelPoint::Opened {
        assert_ne!(admit("next").fetch_one(&login).await.unwrap(), run.id);
    }

    drop(outcomes);
    login.close().await;
    eraser_login.close().await;
    sqlx::raw_sql(&format!(
        "DROP SCHEMA {schema} CASCADE; DROP ROLE {eraser_role}"
    ))
    .execute(&pool)
    .await
    .unwrap();
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn admission_validates_run_specs() {
    use serde_json::{Value, json};

    let pool = runtrell_postgres::pool_options()
        .connect(&std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("isolated test database"))
        .await
        .unwrap();
    let schema = "admission_numbers";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let worker = PgStore::connect(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let account = worker
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let admission = create_admission_fixture(&pool, schema, capacity).await;
    let login = admission_pool(&pool, "admission_numbers_login").await;
    let valid = json!(RunSpec::new("tenant", "business-key", account, "input"));
    let admit = |requested: Value, effective: Value, key: String| {
        sqlx::query_scalar::<_, String>(
            "SELECT admission_numbers.admit_run($1,$2,'fingerprint',NULL,'source',$3,'digest','input-revision',0)",
        )
        .bind(requested)
        .bind(effective)
        .bind(key)
    };

    for (index, (path, value)) in [
        ("/scheduling/priority", json!(i64::from(i32::MAX) + 1)),
        ("/scheduling/priority", json!(i64::from(i32::MIN) - 1)),
        ("/scheduling/priority", json!("0")),
        ("/scheduling/priority", json!(0.5)),
        ("/scheduling/priority", Value::Null),
        ("/scheduling/weight", json!(u32::from(u16::MAX) + 1)),
        ("/scheduling/weight", json!("2")),
        ("/scheduling/weight", json!(0)),
        ("/scheduling/weight", json!(1.5)),
        ("/deadline", json!("NaN")),
        ("/deadline", json!(-1)),
        ("/deadline", json!(1.5)),
        ("/deadline", json!(u64::MAX as f64)),
        ("/context_revision", json!("0")),
        ("/basis_revision", json!("0")),
        ("/budget", json!({"Wait":{"until":"1"}})),
        (
            "/budget",
            json!({"Shrink":{"min_output_budget_tokens":1.5}}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut spec = valid.clone();
        *spec.pointer_mut(path).unwrap() = value.clone();
        let error = admit(spec.clone(), spec, format!("invalid-{index}"))
            .fetch_one(&login)
            .await
            .expect_err(path);
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("22023"),
            "{path} = {value}"
        );
    }
    let full = json!(run_spec::complete(
        valid["account"].as_str().unwrap().into()
    ));
    for (index, (path, invalid)) in run_spec::invalid_fields(&full).into_iter().enumerate() {
        let mut spec = full.clone();
        *spec.pointer_mut(&path).unwrap() = invalid;
        assert_eq!(
            admit(spec.clone(), spec, format!("type-{index}"))
                .fetch_one(&login)
                .await
                .expect_err(&path)
                .as_database_error()
                .unwrap()
                .code()
                .as_deref(),
            Some("22023"),
            "{path}"
        );
    }
    admit(full.clone(), full, "complete".into())
        .fetch_one(&login)
        .await
        .unwrap();

    let mut shrink = valid.clone();
    shrink["budget"] = json!(runtrell::ReservationPolicy::Shrink {
        min_output_budget_tokens: u64::MAX,
    });
    admit(shrink.clone(), shrink, "shrink".into())
        .fetch_one(&login)
        .await
        .unwrap();

    let mut requested = valid.clone();
    requested["scheduling"]["priority"] = json!(1);
    let mut effective = requested.clone();
    effective["scheduling"]["priority"] = json!(1.0);
    assert_eq!(
        admit(requested, effective, "decimal".into())
            .fetch_one(&login)
            .await
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("22023")
    );
    for (key, priority, weight, deadline) in [
        ("lower", i32::MIN, 1, None),
        ("upper", i32::MAX, u16::MAX, Some(u64::MAX)),
    ] {
        let mut spec = valid.clone();
        spec["scheduling"] = json!({"priority": priority, "weight": weight});
        spec["deadline"] = json!(deadline);
        admit(spec.clone(), spec, key.into())
            .fetch_one(&login)
            .await
            .unwrap();
    }
    assert!(worker.claim_next("worker", 1, 10).await.unwrap().is_some());

    drop(admission);
    login.close().await;
    drop_admission_fixture(&pool, schema).await;
}

#[tokio::test]
async fn admission_matches_runtime_json_boundaries() {
    let pool = runtrell_postgres::pool_options()
        .connect(&std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("isolated test database"))
        .await
        .unwrap();
    let schema = "admission_json_boundaries";
    let capacity = Capacity {
        queue: 64,
        tenant_queue: 64,
        service_principal_queue: 64,
        ..Capacity::default()
    };
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let worker = PgStore::connect(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let account = worker
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let admission = create_admission_fixture(&pool, schema, capacity).await;
    let login = admission_pool(&pool, "admission_json_boundaries_login").await;
    let app = Service::new(admission.clone(), FixturePolicy::new(account.clone())).http();
    let mut spec = RunSpec::new("tenant", "business-key", account, "input");
    spec.principal = "principal".into();
    spec.config_version = "effective-configuration".into();
    spec.completion.output_schema = Some(serde_json::json!("schema placeholder"));
    let raw = serde_json::to_string(&spec).unwrap();
    let mut vectors = Vec::new();
    for (depth, accepted) in [(126, true), (127, true), (128, false)] {
        // RunSpec and CompletionPolicy account for the outer two containers.
        for (open, close, shape) in [("[", "]", "array"), ("{\"next\":", "}", "object")] {
            let nested = format!("{}0{}", open.repeat(depth - 2), close.repeat(depth - 2));
            vectors.push((format!("{shape} depth {depth}"), nested, accepted));
        }
    }
    for (magnitude, accepted) in [
        ("1.7976931348623157e308", true),
        ("1.797693134862315705e308", true),
        ("1.797693134862315807e308", true),
        ("1.797693134862315808e308", false),
        ("1e309", false),
        ("5e-324", true),
        ("1e-400", true),
    ] {
        for sign in ["", "-"] {
            let number = format!("{sign}{magnitude}");
            vectors.push((number.clone(), number, accepted));
        }
    }

    let mut mismatches = Vec::new();
    for (index, (name, value, accepted)) in vectors.into_iter().enumerate() {
        let candidate = raw.replace("\"schema placeholder\"", &value);
        // Decode the JSONB text read by dispatch. Bind the original bytes as
        // text so Rust does not round the number before admission sees it.
        let persisted: String = sqlx::query_scalar("SELECT $1::text::jsonb::text")
            .bind(&candidate)
            .fetch_one(&login)
            .await
            .unwrap();
        let runtime_accepts = serde_json::from_str::<RunSpec>(&persisted).is_ok();
        assert_eq!(runtime_accepts, accepted, "runtime: {name}");
        assert_eq!(
            serde_json::from_str::<RunSpec>(&candidate).is_ok(),
            accepted,
            "input: {name}"
        );
        for (side, requested, effective) in [
            ("requested", &candidate, &raw),
            ("effective", &raw, &candidate),
        ] {
            let result = sqlx::query_scalar::<_, String>(
                "SELECT admission_json_boundaries.admit_run($1::text::jsonb,$2::text::jsonb,
                    'fingerprint',NULL,'source',$3,'digest','input-revision',0)",
            )
            .bind(requested)
            .bind(effective)
            .bind(format!("{side}-{index}"))
            .fetch_one(&login)
            .await;
            if let Err(error) = &result {
                assert_eq!(
                    error.as_database_error().unwrap().code().as_deref(),
                    Some("22023"),
                    "{name} ({side})"
                );
            }
            if result.is_ok() != runtime_accepts {
                mismatches.push(format!("{name} ({side})"));
            }
            if let Ok(id) = result {
                let handle = RunHandle {
                    tenant: spec.tenant.clone(),
                    id,
                };
                worker.get(&handle).await.unwrap();
                worker.cancel(&handle, "fixture").await.unwrap();
                // Admission requires these versions to agree. Change the saved
                // request in the fixture to check which specification is read.
                assert_eq!(
                    sqlx::query(
                        "UPDATE admission_json_boundaries.runs
                         SET request_spec = jsonb_set(request_spec, '{config_version}', to_jsonb($3::text))
                         WHERE tenant = $1 AND id = $2",
                    )
                    .bind(&handle.tenant)
                    .bind(&handle.id)
                    .bind("requested-configuration")
                    .execute(&pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                    1
                );
                let path = format!("/v1/runs/{}/result", handle.id);
                let response =
                    http_request(&app, Method::GET, &path, "primary", None, Body::empty()).await;
                if response.status() == StatusCode::OK {
                    let result: RunResult = json(response).await;
                    assert_eq!(result.configuration_revision, "effective-configuration");
                } else {
                    mismatches.push(format!("{name} ({side}) result: {}", response.status()));
                }
            }
        }
    }
    drop(app);
    drop(admission);
    login.close().await;
    drop_admission_fixture(&pool, schema).await;
    assert!(
        mismatches.is_empty(),
        "admission differs from Rust: {mismatches:?}"
    );
}

#[tokio::test]
async fn dispatch_skips_unreadable_run_specs() {
    use serde_json::json;

    let pool = runtrell_postgres::pool_options()
        .connect(&std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("isolated test database"))
        .await
        .unwrap();
    let schema = "unreadable_specs";
    let capacity = Capacity::default();
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let worker = PgStore::connect(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let account = worker
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let admission = create_admission_fixture(&pool, schema, capacity).await;
    let login = admission_pool(&pool, "unreadable_specs_login").await;
    let mut ids = Vec::new();
    for key in ["priority", "effective", "requested", "deadline", "valid"] {
        let spec = json!(RunSpec::new("tenant", key, account.clone(), "input"));
        let id: String = sqlx::query_scalar(
            "SELECT unreadable_specs.admit_run($1,$1,$2,NULL,'source',$2,'digest','input-revision',0)",
        )
        .bind(spec)
        .bind(key)
        .fetch_one(&login)
        .await
        .unwrap();
        ids.push(id);
    }

    // Introduce unreadable stored data through the fixture owner, after admission.
    for (id, column, path, value) in [
        (
            &ids[0],
            "spec",
            vec!["scheduling", "priority"],
            json!("invalid"),
        ),
        (&ids[1], "spec", vec!["basis_revision"], json!("invalid")),
        (
            &ids[2],
            "request_spec",
            vec!["basis_revision"],
            json!("invalid"),
        ),
        (&ids[3], "spec", vec!["deadline"], json!("invalid")),
    ] {
        sqlx::query(&format!(
            "UPDATE {schema}.runs SET {column}=jsonb_set({column},$2,$3) WHERE id=$1"
        ))
        .bind(id)
        .bind(path)
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE unreadable_specs.service_runs SET capacity_scopes='{}' WHERE run_id=$1")
        .bind(&ids[3])
        .execute(&pool)
        .await
        .unwrap();
    let claim = worker.claim_next("worker", 1, 10).await.unwrap().unwrap();
    assert_eq!(claim.run.id, ids[4]);
    assert!(worker.claim_next("worker", 2, 10).await.unwrap().is_none());

    drop(admission);
    login.close().await;
    drop_admission_fixture(&pool, schema).await;
}
