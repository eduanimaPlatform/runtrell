// SPDX-License-Identifier: Apache-2.0
use runtrell::{Error, RunHandle, data::*};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct StateBackend(Mutex<Option<Vec<u8>>>);

impl NamespaceBackend for StateBackend {
    fn load(&self, _: &str) -> runtrell::Result<(String, Option<Vec<u8>>)> {
        Ok((String::new(), self.0.lock().unwrap().clone()))
    }

    fn compare_exchange(&self, _: &str, _: &str, payload: &[u8]) -> runtrell::Result<()> {
        *self.0.lock().unwrap() = Some(payload.to_vec());
        Ok(())
    }
}

#[tokio::test]
async fn external_workspace_body_is_verified_and_not_serialized() {
    let backend = Arc::new(StateBackend::default());
    let source = Arc::new(MemoryBodySource::default());
    let bytes = b"external-only test body".repeat(1000);
    let access = Access::owner(Namespace {
        owner: RunHandle {
            tenant: "t".into(),
            id: "r".into(),
        },
        agent: "a".into(),
    });
    let body = ExternalBody {
        version_id: "version-1".into(),
        media_type: "application/pdf".into(),
        bytes: bytes.len() as u64,
        hash: content_digest(&bytes),
    };
    source.insert(&access, &body, bytes.clone()).unwrap();
    let policy = StoragePolicy {
        max_read: 1024,
        ..StoragePolicy::default()
    };
    let store = DataStore::external(backend.clone(), policy).with_body_source(source);
    let file = store
        .link_external(&access, "input.pdf", None, body.clone())
        .await
        .unwrap();
    assert!(backend.0.lock().unwrap().as_ref().unwrap().len() < 1024);
    assert_eq!(
        store.snapshot(&access).await.unwrap().files.as_slice(),
        std::slice::from_ref(&file)
    );
    assert_eq!(
        store
            .read(&access, &file.path, file.revision, 2, 3)
            .await
            .unwrap()
            .bytes,
        bytes[2..5]
    );
    assert_eq!(
        store
            .read_workspace_body(&access, &file, 256, bytes.len())
            .await
            .unwrap(),
        bytes
    );
    let wrong = ExternalBody {
        hash: content_digest(b"wrong"),
        ..body
    };
    let bad = store
        .link_external(&access, "bad.pdf", None, wrong)
        .await
        .unwrap();
    assert_eq!(
        store.read(&access, &bad.path, bad.revision, 0, 3).await,
        Err(Error::Conflict)
    );
    let other = Access::owner(Namespace {
        agent: "b".into(),
        ..access.namespace().clone()
    });
    assert_eq!(
        store.read(&other, &file.path, file.revision, 0, 3).await,
        Err(Error::NotFound)
    );
}
