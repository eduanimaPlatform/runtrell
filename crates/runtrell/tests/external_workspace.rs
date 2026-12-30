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
            .bytes(),
        &bytes[2..5]
    );
    assert_eq!(
        store
            .read_workspace_body(&access, &file, 256, bytes.len())
            .await
            .unwrap()
            .as_slice(),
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

#[derive(Default)]
struct CountingBodySource {
    inner: MemoryBodySource,
    reads: Mutex<Vec<std::ops::Range<u64>>>,
}

impl BodySource for CountingBodySource {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: std::ops::Range<u64>,
        reservation: &runtrell::preparation::MemoryReservation,
    ) -> runtrell::Result<Vec<u8>> {
        self.reads.lock().unwrap().push(range.clone());
        self.inner.read_range(access, body, range, reservation)
    }
}

fn counting_workspace() -> (DataStore, Access, ExternalBody, Arc<CountingBodySource>) {
    let access = Access::owner(Namespace {
        owner: RunHandle {
            tenant: "t".into(),
            id: "r".into(),
        },
        agent: "a".into(),
    });
    let bytes: Vec<u8> = (0..20).collect();
    let body = ExternalBody {
        version_id: "version-1".into(),
        media_type: "application/octet-stream".into(),
        bytes: bytes.len() as u64,
        hash: content_digest(&bytes),
    };
    let source = Arc::new(CountingBodySource::default());
    source.inner.insert(&access, &body, bytes).unwrap();
    let store = DataStore::memory(StoragePolicy {
        max_read: 8,
        ..StoragePolicy::default()
    })
    .with_body_source(source.clone());
    (store, access, body, source)
}

#[tokio::test]
async fn external_range_fetches_only_requested_bytes_after_verification() {
    let (store, access, body, source) = counting_workspace();
    let file = store
        .link_external(&access, "input", None, body)
        .await
        .unwrap();
    let reader = store.clone();
    assert_eq!(
        store
            .read(&access, &file.path, file.revision, 7, 3)
            .await
            .unwrap()
            .bytes(),
        [7, 8, 9]
    );
    assert_eq!(
        reader
            .read(&access, &file.path, file.revision, 15, 2)
            .await
            .unwrap()
            .bytes(),
        [15, 16]
    );
    assert_eq!(*source.reads.lock().unwrap(), [0..8, 8..16, 16..20, 15..17]);
}

#[tokio::test]
async fn external_range_retries_failed_hash_verification() {
    let (store, access, mut body, source) = counting_workspace();
    body.hash = content_digest(b"wrong");
    let file = store
        .link_external(&access, "input", None, body)
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            store.read(&access, &file.path, file.revision, 7, 3).await,
            Err(Error::Conflict)
        );
    }
    assert_eq!(
        *source.reads.lock().unwrap(),
        [0..8, 8..16, 16..20, 0..8, 8..16, 16..20]
    );
}

#[tokio::test]
async fn search_pages_mix_verified_external_and_inline_text() {
    let (_, access, _, source) = counting_workspace();
    let store = DataStore::memory(StoragePolicy {
        max_read: 128,
        ..StoragePolicy::default()
    })
    .with_body_source(source.clone());
    let bytes = format!("{}\n語 hit\n", "x".repeat(126)).into_bytes();
    let body = ExternalBody {
        version_id: "text".into(),
        media_type: "text/plain".into(),
        bytes: bytes.len() as u64,
        hash: content_digest(&bytes),
    };
    source.inner.insert(&access, &body, bytes).unwrap();
    let external = store.link_external(&access, "a", None, body).await.unwrap();
    let inline = store.write(&access, "b", None, b"hit").await.unwrap();
    assert_eq!(
        store.list(&access, None, 2).await.unwrap().entries,
        [external, inline]
    );
    let unauthorized = Access::for_actor(
        Namespace {
            agent: "other".into(),
            ..access.namespace().clone()
        },
        access.namespace().clone(),
    );
    assert_eq!(
        store.list(&unauthorized, None, 2).await,
        Err(Error::PermissionDenied)
    );
    assert_eq!(
        store.search(&unauthorized, "hit", None, 1, 128).await,
        Err(Error::PermissionDenied)
    );
    assert!(source.reads.lock().unwrap().is_empty());
    let first = store.search(&access, "hit", None, 1, 128).await.unwrap();
    assert_eq!(first.entries[0].path, "a");
    assert_eq!(first.entries[0].line, 2);
    assert_eq!(first.entries[0].text, "語 hit");
    let second = store
        .search(&access, "hit", first.next, 1, 128)
        .await
        .unwrap();
    assert_eq!(second.entries[0].path, "b");
    assert_eq!(second.next, None);
    assert_eq!(*source.reads.lock().unwrap(), [0..128, 128..135]);
}

#[tokio::test]
async fn search_bounds_external_verification_before_reading() {
    let (_, access, mut body, source) = counting_workspace();
    body.bytes = StoragePolicy::default().classes[&DataClass::Workspace].max_bytes as u64 + 1;
    let store = DataStore::memory(StoragePolicy::default()).with_body_source(source.clone());
    store
        .link_external(&access, "oversized", None, body)
        .await
        .unwrap();
    assert_eq!(
        store.search(&access, "hit", None, 1, 128).await,
        Err(Error::Invalid("SEARCH_SCAN_LIMIT".into()))
    );
    assert!(source.reads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn search_scan_budget_resumes_at_the_next_file() {
    let (_, access, _, source) = counting_workspace();
    let mut policy = StoragePolicy::default();
    policy
        .classes
        .get_mut(&DataClass::Workspace)
        .unwrap()
        .max_bytes = 5;
    let store = DataStore::memory(policy).with_body_source(source.clone());
    for (path, bytes) in [("a", b"skip"), ("b", b"hit!")] {
        let body = ExternalBody {
            version_id: path.into(),
            media_type: "text/plain".into(),
            bytes: bytes.len() as u64,
            hash: content_digest(bytes),
        };
        source.inner.insert(&access, &body, bytes.to_vec()).unwrap();
        store
            .link_external(&access, path, None, body)
            .await
            .unwrap();
    }
    let first = store.search(&access, "hit", None, 1, 128).await.unwrap();
    assert!(first.entries.is_empty());
    assert!(first.truncated);
    assert_eq!(source.reads.lock().unwrap().len(), 1);
    let second = store
        .search(&access, "hit", first.next, 1, 128)
        .await
        .unwrap();
    assert_eq!(second.entries[0].path, "b");
    assert_eq!(second.next, None);
    assert_eq!(source.reads.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn budget_waits_before_external_reads_and_follows_the_output() {
    use runtrell::preparation::MemoryBudget;
    use std::{num::NonZeroUsize, time::Duration};
    use tokio::time::timeout;

    let weight = NonZeroUsize::new(28).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, weight).unwrap();
    let (store, access, body, source) = counting_workspace();
    let store = store.with_preparation_budget(budget.clone());
    let file = store
        .link_external(&access, "input", None, body)
        .await
        .unwrap();
    let held = budget.reserve_memory(weight).await.unwrap();
    let mut waiting = Box::pin(store.read(&access, &file.path, file.revision, 7, 3));
    timeout(Duration::from_secs(60), async {
        while !budget.has_waiters() {
            tokio::select! {
                result = &mut waiting => panic!("read finished before memory admission: {result:?}"),
                () = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("read must wait for memory admission");
    drop(waiting);
    assert!(source.reads.lock().unwrap().is_empty());

    let result = timeout(
        Duration::from_secs(60),
        store.read_workspace_body_reserved(&access, &file, 8, 20, Some(held)),
    )
    .await
    .expect("a full-budget read must use its caller's reservation")
    .unwrap();
    assert_eq!(result.as_slice(), (0..20).collect::<Vec<u8>>());
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(weight)
        )))
        .is_pending()
    );
    drop(result);
    let range = store
        .read(&access, &file.path, file.revision, 7, 3)
        .await
        .unwrap();
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(weight)
        )))
        .is_pending()
    );
    assert_eq!(range.reservation().unwrap().weight_bytes(), 3);
    let retained_range = range.clone();
    drop(range);
    assert_eq!(retained_range.bytes(), &[7, 8, 9]);
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(weight)
        )))
        .is_pending()
    );
    drop(retained_range);
    assert!(
        timeout(Duration::from_secs(60), budget.reserve_memory(weight))
            .await
            .is_ok()
    );
}

struct BlockingBodySource {
    inner: Arc<CountingBodySource>,
    started: tokio::sync::Notify,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    cached: Mutex<Option<runtrell::preparation::PreparedBytes>>,
}

impl BodySource for BlockingBodySource {
    fn read_peak_bytes(&self, body_bytes: u64, range_bytes: usize) -> runtrell::Result<usize> {
        Ok(body_bytes as usize + range_bytes)
    }

    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: std::ops::Range<u64>,
        reservation: &runtrell::preparation::MemoryReservation,
    ) -> runtrell::Result<Vec<u8>> {
        let peak = self.read_peak_bytes(body.bytes, (range.end - range.start) as usize)?;
        assert!(reservation.weight_bytes() >= peak);
        self.started.notify_one();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(60))
            .map_err(|_| Error::Storage)?;
        let final_chunk = range.end == body.bytes;
        let bytes = self.inner.read_range(access, body, range, reservation)?;
        if final_chunk {
            *self.cached.lock().unwrap() = Some(runtrell::preparation::PreparedBytes::new(
                bytes.clone(),
                reservation.clone(),
            ));
        }
        Ok(bytes)
    }
}

#[tokio::test]
async fn cancelled_read_holds_capacity_until_blocking_read_and_cache_retirement() {
    use runtrell::preparation::MemoryBudget;
    use std::{num::NonZeroUsize, time::Duration};
    use tokio::time::timeout;

    let (store, access, body, inner) = counting_workspace();
    let weight = NonZeroUsize::new(48).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, weight).unwrap();
    let (release, receiver) = std::sync::mpsc::channel();
    let source = Arc::new(BlockingBodySource {
        inner,
        started: tokio::sync::Notify::new(),
        release: Mutex::new(receiver),
        cached: Mutex::new(None),
    });
    let store = store
        .with_body_source(source.clone())
        .with_preparation_budget(budget.clone());
    let file = store
        .link_external(&access, "input", None, body)
        .await
        .unwrap();
    let first_request =
        tokio::spawn(async move { store.read_workspace_body(&access, &file, 20, 20).await });
    timeout(Duration::from_secs(60), source.started.notified())
        .await
        .unwrap();
    first_request.abort();
    assert!(first_request.await.unwrap_err().is_cancelled());
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(weight)
        )))
        .is_pending()
    );
    release.send(()).unwrap();
    release.send(()).unwrap();
    release.send(()).unwrap();
    drop(release);
    timeout(Duration::from_secs(60), async {
        while source.inner.reads.lock().unwrap().len() != 3
            || source.cached.lock().unwrap().is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(weight)
        )))
        .is_pending()
    );
    drop(source.cached.lock().unwrap().take());
    assert!(
        timeout(Duration::from_secs(60), budget.reserve_memory(weight))
            .await
            .is_ok()
    );
}
