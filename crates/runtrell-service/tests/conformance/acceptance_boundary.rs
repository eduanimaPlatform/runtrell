// SPDX-License-Identifier: Apache-2.0
use super::*;
use runtrell::{
    DispatchRequest, Error, ExternalResult, Lookup, OperationKind, Usage,
    data::{
        Access, ArtifactStore, DataClass, DataStore, ExternalBody, MemoryBodySource, Namespace,
        StoragePolicy, WorkspaceStore, content_digest,
    },
};
use runtrell_testkit::{DecisionFinalizer, DecisionValidator, FakeModel, TestClock};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
struct Scope {
    account: String,
    allowed: Arc<AtomicBool>,
}

#[derive(Clone)]
struct ScopedHost {
    scopes: BTreeMap<String, Scope>,
}

fn subject(caller: &Caller) -> String {
    format!(
        "{}/{}/{}",
        caller.tenant, caller.principal, caller.request_source
    )
}

impl Policy for ScopedHost {
    async fn authenticate(&self, headers: &http::HeaderMap) -> Result<Caller, Failure> {
        FixturePolicy {
            account: String::new(),
        }
        .authenticate(headers)
        .await
    }

    async fn resolve(
        &self,
        caller: &Caller,
        specification: &Specification,
        key: &str,
    ) -> Result<Resolved, Failure> {
        let subject = subject(caller);
        let scope = self.scopes.get(&subject).ok_or(Kind::Denied)?;
        if !scope.allowed.load(Ordering::SeqCst) || specification.body.as_slice() != b"shared-input"
        {
            return Err(Kind::Denied.into());
        }
        let mut spec = RunSpec::new(&caller.tenant, key, scope.account.clone(), &subject);
        spec.principal.clone_from(&caller.principal);
        Ok(Resolved {
            spec,
            input_revision: "shared-input-v1".into(),
        })
    }

    async fn authorize(&self, caller: &Caller, _: Action, _: &str) -> Result<(), Failure> {
        let scope = self.scopes.get(&subject(caller)).ok_or(Kind::Denied)?;
        if scope.allowed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Kind::Denied.into())
        }
    }

    async fn artifacts(
        &self,
        caller: &Caller,
        run: &RunRecord,
    ) -> Result<Vec<ArtifactRef>, Failure> {
        if run.spec.input != subject(caller) {
            return Err(Kind::Denied.into());
        }
        Ok(Vec::new())
    }
}

impl runtrell::Policy for ScopedHost {
    fn authorize(&self, run: &RunRecord, target: &str, permission: &str) -> runtrell::Result<()> {
        let scope = self.scopes.get(target).ok_or(Error::PermissionDenied)?;
        if permission == "read-source"
            && target == run.spec.input
            && scope.account == run.spec.account
            && scope.allowed.load(Ordering::SeqCst)
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}

#[tokio::test]
async fn service_scopes_shared_input_body_budget_and_replay_to_the_authenticated_source() {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL")
        .expect("use the disposable PostgreSQL test runner");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let capacity = Capacity::default();
    let schema = "execution_service_boundary";
    Store::initialize(pool.clone(), schema, capacity.clone())
        .await
        .unwrap();
    let service_store = create_admission_fixture(&pool, schema, capacity.clone()).await;
    let control = Arc::new(
        PgStore::connect(pool.clone(), schema, capacity)
            .await
            .unwrap(),
    );

    let callers = [
        ("primary", "tenant", "tenant/principal/source"),
        ("other-source", "tenant", "tenant/principal/other"),
        ("other-principal", "tenant", "tenant/other/source"),
        ("other-tenant", "other", "other/principal/source"),
    ];
    let mut scopes = BTreeMap::new();
    for (_, tenant, binding) in callers {
        let account = control
            .create_account(tenant, Amount::new(100, 100), None)
            .await
            .unwrap();
        scopes.insert(
            binding.into(),
            Scope {
                account,
                allowed: Arc::new(AtomicBool::new(true)),
            },
        );
    }
    let host = ScopedHost { scopes };
    let service = Service::new(service_store, host.clone());
    let (mut client, server) = start_grpc(service).await;
    let request = submission("shared-key", "shared-input");

    let clock = TestClock::default();
    let runtime = runtrell::Runtime {
        store: control.clone(),
        policy: host.clone(),
        clock: clock.clone(),
        model: FakeModel::default(),
        tools: Vec::<runtrell_testkit::BusinessTool>::new(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let bodies = Arc::new(MemoryBodySource::default());
    let data = DataStore::memory(StoragePolicy::default()).with_body_source(bodies.clone());
    let mut runs = Vec::with_capacity(callers.len());
    for (token, tenant, binding) in callers {
        let reference = client
            .submit(grpc(request.clone(), token))
            .await
            .unwrap()
            .into_inner();
        let handle = RunHandle {
            tenant: tenant.into(),
            id: reference.run_id.clone(),
        };
        assert!(
            runs.iter()
                .all(|(older, _, _, _): &(runtrell::Claim, _, _, _)| older.run != handle)
        );
        let access = Access::owner(Namespace {
            owner: handle.clone(),
            agent: "main".into(),
        });
        let body = ExternalBody {
            version_id: "shared-version".into(),
            media_type: "text/plain".into(),
            bytes: binding.len() as u64,
            hash: content_digest(binding.as_bytes()),
        };
        bodies
            .insert(&access, &body, binding.as_bytes().to_vec())
            .unwrap();
        let file = data
            .link_external(&access, "shared-path", None, body)
            .await
            .unwrap();
        let claim = control.claim(&handle, "worker", 0, 100).await.unwrap();
        let operation = DispatchRequest::new(
            "source-read",
            OperationKind::Tool,
            binding,
            json!({}),
            Amount::new(4, 4),
        );
        runtime
            .dispatch(
                &claim,
                operation.clone(),
                "read-source",
                |_| async {
                    let contents = data
                        .read(&access, "shared-path", file.revision, 0, 64)
                        .await?;
                    assert_eq!(contents.bytes(), binding.as_bytes());
                    assert_eq!(
                        control
                            .account(&host.scopes[binding].account)
                            .await?
                            .reserved,
                        Amount::new(4, 4)
                    );
                    Ok(ExternalResult::Applied {
                        physical_evidence: None,
                        output: json!(binding),
                        usage: Usage::measured(1, 0, 1),
                        external_id: None,
                    })
                },
                |_| async { Ok(Lookup::Unknown) },
            )
            .await
            .unwrap();
        let replay = runtime
            .dispatch(
                &claim,
                operation.clone(),
                "read-source",
                |_| async { panic!("authorized replay must use the settled result") },
                |_| async { panic!("settled result must not use credential lookup") },
            )
            .await
            .unwrap();
        assert!(
            matches!(replay, ExternalResult::Applied { output, .. } if output == json!(binding))
        );
        let artifact = data
            .put(&access, binding.as_bytes(), DataClass::Intermediate, 0)
            .await
            .unwrap();
        runs.push((claim, access, operation, artifact));
    }

    let (primary_claim, access, primary_request, artifact) = &runs[0];
    let primary = &primary_claim.run;
    for ((token, _, binding), (claim, other, _, _)) in callers.into_iter().zip(&runs).skip(1) {
        let foreign = RunRef {
            run_id: primary.id.clone(),
        };
        assert_eq!(
            client
                .get_status(grpc(foreign, token))
                .await
                .unwrap_err()
                .code(),
            Code::NotFound
        );
        let cross_scope = Access::for_actor(other.actor().clone(), access.namespace().clone());
        assert_eq!(
            data.read_artifact(&cross_scope, artifact, 0, 64).await,
            Err(Error::PermissionDenied)
        );
        let mut foreign_request = primary_request.clone();
        foreign_request.key = "foreign-source".into();
        assert_eq!(
            runtime
                .dispatch(
                    claim,
                    foreign_request,
                    "read-source",
                    |_| async { panic!("another source cannot use the primary credential") },
                    |_| async { panic!("another source cannot read the primary replay cache") },
                )
                .await,
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            control
                .account(&host.scopes[binding].account)
                .await
                .unwrap()
                .used,
            Amount::new(1, 1)
        );
    }

    host.scopes[callers[0].2]
        .allowed
        .store(false, Ordering::SeqCst);
    clock.set(101);
    let resumed = control.claim(primary, "successor", 101, 100).await.unwrap();
    assert_eq!(
        runtime
            .dispatch(
                &resumed,
                primary_request.clone(),
                "read-source",
                |_| async { panic!("revoked credential must not send") },
                |_| async { panic!("revoked source must not reconcile") },
            )
            .await,
        Err(Error::PermissionDenied)
    );
    let reference = RunRef {
        run_id: primary.id.clone(),
    };
    assert_eq!(
        client
            .get_status(grpc(reference, "primary"))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        control
            .account(&host.scopes[callers[0].2].account)
            .await
            .unwrap()
            .used,
        Amount::new(1, 1)
    );
    server.abort();
    drop_admission_fixture(&pool, schema).await;
}
