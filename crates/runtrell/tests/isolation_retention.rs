// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, memory::MemoryStore, *};
use std::sync::Arc;

fn access(owner: RunHandle, agent: &str) -> Access {
    Access::owner(Namespace {
        owner,
        agent: agent.into(),
    })
}

fn retention_policy(class: DataClass, duration: u64) -> StoragePolicy {
    let mut policy = StoragePolicy::default();
    policy.classes.insert(
        class,
        ClassPolicy {
            max_bytes: 4,
            retention: duration,
            deletable: true,
        },
    );
    policy
}

#[tokio::test]
async fn reopened_isolation_store_enforces_capacity_and_retention_for_every_class() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let owner = access(
        RunHandle {
            tenant: "tenant".into(),
            id: "run".into(),
        },
        "owner",
    );
    for (index, class) in [
        DataClass::Workspace,
        DataClass::Intermediate,
        DataClass::Final,
        DataClass::Checkpoint,
        DataClass::Log,
    ]
    .into_iter()
    .enumerate()
    {
        let duration = 10 + index as u64;
        let policy = retention_policy(class, duration);
        let store = DataStore::local(&root, policy.clone()).unwrap();
        if class == DataClass::Workspace {
            assert!(matches!(
                store.write(&owner, "large", None, b"12345").await,
                Err(Error::Invalid(_))
            ));
            store.write(&owner, "input", None, b"1234").await.unwrap();
        }
        assert!(matches!(
            store.put(&owner, b"12345", class, 100).await,
            Err(Error::Invalid(_))
        ));
        let saved = store.put(&owner, b"1234", class, 100).await.unwrap();
        assert_eq!(saved.retention_until, 100 + duration);
        let rejected = store.stage(&owner, b"5", class, 100).unwrap();
        assert!(matches!(
            store.save(&owner, rejected, 100).await,
            Err(Error::Invalid(_))
        ));
        let until = store.retain(&owner, class, 100).await.unwrap();
        assert_eq!(until, 100 + duration);
        let revision = store.snapshot(&owner).await.unwrap().revision;
        drop(store);

        let reopened = DataStore::local(&root, policy).unwrap();
        assert_eq!(
            reopened
                .cleanup_class(&owner, class, revision, until - 1)
                .await,
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            reopened
                .read_artifact(&owner, &saved, 0, 4)
                .await
                .unwrap()
                .bytes(),
            b"1234"
        );
        assert_eq!(
            reopened
                .cleanup_class(&owner, class, revision, until)
                .await
                .unwrap(),
            Progress::Confirmed
        );
        assert_eq!(
            reopened.artifact(&owner, &saved.id).await,
            Err(Error::NotFound)
        );
        assert!(reopened.snapshot(&owner).await.unwrap().files.is_empty());
    }
}

#[tokio::test]
async fn revoked_workspace_grant_rejects_a_warm_external_body_cache_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let control = MemoryStore::default();
    let account = control
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let parent = control
        .start(RunSpec::new("tenant", "parent", account.clone(), "test"))
        .await
        .unwrap();
    let unrelated = control
        .start(RunSpec::new("tenant", "unrelated", account.clone(), "test"))
        .await
        .unwrap();
    let mut child = RunSpec::new("tenant", "child", account, "test");
    child.parent = Some(parent.clone());
    let child = control.start(child).await.unwrap();
    let child = control.get(&child).await.unwrap();

    let owner = access(parent, "owner");
    let unrelated = access(unrelated, "owner");
    let policy = StoragePolicy {
        max_read: 4,
        ..StoragePolicy::default()
    };
    let bodies = Arc::new(MemoryBodySource::default());
    let store = DataStore::local(&root, policy.clone())
        .unwrap()
        .with_body_source(bodies.clone());
    let body = ExternalBody {
        version_id: "source-v1".into(),
        media_type: "text/plain".into(),
        bytes: 8,
        hash: content_digest(b"abcdefgh"),
    };
    bodies.insert(&owner, &body, b"abcdefgh".to_vec()).unwrap();
    let file = store
        .link_external(&owner, "body", None, body)
        .await
        .unwrap();
    let grant = store
        .share(&owner, &child, "reader", false, file.revision)
        .await
        .unwrap();
    assert_eq!(
        store
            .read(&grant, "body", file.revision, 2, 2)
            .await
            .unwrap()
            .bytes(),
        b"cd"
    );
    let other_agent = Access::for_actor(
        Namespace {
            agent: "other".into(),
            ..grant.actor().clone()
        },
        owner.namespace().clone(),
    );
    let other_run = Access::for_actor(unrelated.actor().clone(), owner.namespace().clone());
    for denied in [&other_agent, &other_run] {
        assert_eq!(
            store.read(denied, "body", file.revision, 2, 2).await,
            Err(Error::PermissionDenied)
        );
    }
    let resumed = DataStore::local(&root, policy)
        .unwrap()
        .with_body_source(bodies);
    resumed.revoke(&owner).await.unwrap();
    for connection in [store, resumed] {
        assert_eq!(
            connection.read(&grant, "body", file.revision, 2, 2).await,
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            connection
                .read(&owner, "body", file.revision, 2, 2)
                .await
                .unwrap()
                .bytes(),
            b"cd"
        );
    }
}
