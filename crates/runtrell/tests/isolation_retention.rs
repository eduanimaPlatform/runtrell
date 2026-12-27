// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, memory::MemoryStore, *};
use std::sync::Arc;

fn access(owner: RunHandle, agent: &str) -> Access {
    Access::owner(Namespace {
        owner,
        agent: agent.into(),
    })
}

#[tokio::test]
async fn reopened_store_tracks_independent_class_capacity_expiry_and_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let owner = access(
        RunHandle {
            tenant: "tenant".into(),
            id: "run".into(),
        },
        "owner",
    );
    let classes = [
        DataClass::Workspace,
        DataClass::Intermediate,
        DataClass::Final,
        DataClass::Checkpoint,
        DataClass::Log,
    ];
    let mut policy = StoragePolicy::default();
    for (index, class) in classes.into_iter().enumerate() {
        policy.classes.insert(
            class,
            ClassPolicy {
                max_bytes: if class == DataClass::Checkpoint {
                    512
                } else {
                    4 + index
                },
                retention: 10 + index as u64,
                deletable: class != DataClass::Log,
            },
        );
    }
    let store = DataStore::local(&root, policy.clone()).unwrap();
    assert!(matches!(
        store.write(&owner, "large", None, b"12345").await,
        Err(Error::StorageByteLimit)
    ));
    store.write(&owner, "input", None, b"1234").await.unwrap();

    let checkpoint = store
        .append_context(
            &owner,
            ContextItem {
                source: Source::Document,
                value: serde_json::json!("retained input"),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        store
            .append_context(
                &owner,
                ContextItem {
                    source: Source::Document,
                    value: serde_json::json!("x".repeat(512)),
                }
            )
            .await,
        Err(Error::StorageByteLimit)
    ));
    let mut artifacts = Vec::new();
    for (index, class) in classes.into_iter().enumerate() {
        let bytes = vec![b'x'; policy.classes[&class].max_bytes];
        let saved = store.put(&owner, &bytes, class, 100).await.unwrap();
        let until = store.retain(&owner, class, 100).await.unwrap();
        assert_eq!(until, 110 + index as u64);
        assert_eq!(saved.retention_until, until);
        let staged = store.stage(&owner, b"x", class, 100).unwrap();
        assert!(matches!(
            store.save(&owner, staged, 100).await,
            Err(Error::StorageByteLimit)
        ));
        artifacts.push((saved, bytes));
    }
    drop(store);

    let store = DataStore::local(&root, policy).unwrap();
    assert_eq!(store.context(&owner).await.unwrap(), checkpoint);
    for (index, (saved, bytes)) in artifacts.iter().enumerate() {
        let revision = store.snapshot(&owner).await.unwrap().revision;
        let until = saved.retention_until;
        assert_eq!(
            store
                .cleanup_class(&owner, saved.class, revision, until - 1)
                .await,
            Err(Error::PermissionDenied)
        );
        assert_eq!(
            store
                .read_artifact(&owner, saved, 0, bytes.len())
                .await
                .unwrap()
                .bytes(),
            bytes.as_slice()
        );
        let outcome = store
            .cleanup_class(&owner, saved.class, revision, until)
            .await;
        if saved.class == DataClass::Log {
            assert_eq!(outcome, Err(Error::PermissionDenied));
            assert_eq!(store.artifact(&owner, &saved.id).await.unwrap(), *saved);
        } else {
            assert_eq!(outcome, Ok(Progress::Confirmed));
            assert_eq!(
                store.artifact(&owner, &saved.id).await,
                Err(Error::NotFound)
            );
        }
        assert!(store.snapshot(&owner).await.unwrap().files.is_empty());
        if saved.class == DataClass::Checkpoint {
            assert!(store.context(&owner).await.unwrap().history.is_empty());
        }
        for (other, _) in &artifacts[index + 1..] {
            assert_eq!(store.artifact(&owner, &other.id).await.unwrap(), *other);
        }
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
