// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, memory::MemoryStore, *};
use runtrell_testkit::{FakeModel, block_on, runtime};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct ResumePolicy {
    permission: AtomicBool,
    credential: AtomicBool,
}

impl Policy for ResumePolicy {
    fn authorize(&self, run: &RunRecord, target: &str, permission: &str) -> Result<()> {
        if run.spec.principal == "reader"
            && permission == "read-linked-source"
            && match target {
                "cached-source" => self.permission.load(Ordering::SeqCst),
                "paid-source" => self.credential.load(Ordering::SeqCst),
                _ => false,
            }
        {
            Ok(())
        } else {
            Err(Error::PermissionDenied)
        }
    }
}

#[test]
fn resumed_run_cannot_replay_cached_input_or_reconcile_with_revoked_credential() {
    block_on(async {
        let store = Arc::new(MemoryStore::default());
        let account = store
            .create_account("tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let parent = store
            .start(RunSpec::new("tenant", "parent", account.clone(), "source"))
            .await
            .unwrap();
        let mut child = RunSpec::new("tenant", "child", account.clone(), "read source");
        child.principal = "reader".into();
        child.parent = Some(parent.clone());
        let run = store.start(child).await.unwrap();
        let claim = store.claim(&run, "first", 0, 100).await.unwrap();

        let owner = Access::owner(Namespace {
            owner: parent,
            agent: "main".into(),
        });
        let bodies = Arc::new(MemoryBodySource::default());
        let data = DataStore::memory(StoragePolicy::default()).with_body_source(bodies.clone());
        let body = ExternalBody {
            version_id: "source-v1".into(),
            media_type: "text/plain".into(),
            bytes: 8,
            hash: content_digest(b"evidence"),
        };
        bodies.insert(&owner, &body, b"evidence".to_vec()).unwrap();
        let file = data
            .link_external(&owner, "source", None, body)
            .await
            .unwrap();
        let grant = data
            .share(
                &owner,
                &store.get(&run).await.unwrap(),
                "reader",
                false,
                file.revision,
            )
            .await
            .unwrap();

        let base = runtime(store.clone(), FakeModel::default(), vec![]);
        let rt = Runtime {
            store: base.store,
            model: base.model,
            tools: base.tools,
            clock: base.clock,
            validator: base.validator,
            finalizer: base.finalizer,
            policy: ResumePolicy {
                permission: AtomicBool::new(true),
                credential: AtomicBool::new(true),
            },
        };
        let permission = "read-linked-source";
        let cached = DispatchRequest::new(
            "read",
            OperationKind::Tool,
            "cached-source",
            json!({}),
            Amount::default(),
        );
        let held = DispatchRequest::new(
            "paid",
            OperationKind::Tool,
            "paid-source",
            json!({}),
            Amount::new(5, 5),
        );
        let bytes = data
            .read(&grant, "source", file.revision, 0, 8)
            .await
            .unwrap();
        assert_eq!(bytes.bytes(), b"evidence");
        rt.dispatch(
            &claim,
            cached.clone(),
            permission,
            |_| async {
                Ok(ExternalResult::Applied {
                    physical_evidence: None,
                    output: json!(std::str::from_utf8(bytes.bytes()).unwrap()),
                    usage: Usage::measured(0, 0, 0),
                    external_id: None,
                })
            },
            |_| async { panic!("first read must not use lookup") },
        )
        .await
        .unwrap();
        assert_eq!(
            store.operation(&run, "read").await.unwrap().unwrap().state,
            OperationState::Applied
        );
        rt.dispatch(
            &claim,
            held.clone(),
            permission,
            |_| async {
                Ok(ExternalResult::Accepted {
                    external_id: "pending-source".into(),
                })
            },
            |_| async { panic!("first send must not use lookup") },
        )
        .await
        .unwrap();

        data.revoke(&owner).await.unwrap();
        rt.policy.permission.store(false, Ordering::SeqCst);
        rt.policy.credential.store(false, Ordering::SeqCst);
        rt.clock.set(101);
        let successor = store.claim(&run, "successor", 101, 100).await.unwrap();
        assert_eq!(
            data.read(&grant, "source", file.revision, 0, 8).await,
            Err(Error::PermissionDenied)
        );
        for request in [cached, held] {
            assert_eq!(
                rt.dispatch(
                    &successor,
                    request,
                    permission,
                    |_| async { panic!("revoked request must not send") },
                    |_| async { panic!("revoked credential must not query the provider") },
                )
                .await,
                Err(Error::PermissionDenied)
            );
        }
        let operation = store.operation(&run, "paid").await.unwrap().unwrap();
        assert_eq!(operation.send_count, 1);
        assert_eq!(operation.state, OperationState::Accepted);
        assert!(!operation.settled);
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::new(5, 5)
        );
        assert_eq!(
            data.read(&owner, "source", file.revision, 0, 8)
                .await
                .unwrap()
                .bytes(),
            b"evidence"
        );
    });
}
