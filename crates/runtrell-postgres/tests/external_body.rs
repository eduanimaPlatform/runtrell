// SPDX-License-Identifier: Apache-2.0
use runtrell::{Error, Result, RunHandle, data::*};
use sqlx::PgPool;
use std::{
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::runtime::Handle;

// Exercise the host's opaque namespace CAS contract against PostgreSQL
// independently of the control and queue tables.
struct PgNamespace {
    runtime: Handle,
    pool: PgPool,
    table: String,
    loads: AtomicUsize,
}

impl NamespaceBackend for PgNamespace {
    fn load(&self, key: &str) -> Result<(String, Option<Vec<u8>>)> {
        self.loads.fetch_add(1, Ordering::Relaxed);
        let query = format!(
            "SELECT revision, payload FROM {} WHERE key = $1",
            self.table
        );
        let row: Option<(i64, Vec<u8>)> = self
            .runtime
            .block_on(sqlx::query_as(&query).bind(key).fetch_optional(&self.pool))
            .map_err(|error| runtrell_postgres::storage_error("test.namespace.load", error))?;
        Ok(match row {
            Some((revision, payload)) => (revision.to_string(), Some(payload)),
            None => ("0".into(), None),
        })
    }

    fn compare_exchange(&self, key: &str, expected: &str, payload: &[u8]) -> Result<()> {
        let expected = expected.parse::<i64>().map_err(|_| Error::Storage)?;
        let changed = self
            .runtime
            .block_on(async {
                if expected == 0 {
                    let query = format!(
                        "INSERT INTO {} (key, revision, payload) VALUES ($1, 1, $2)
                     ON CONFLICT (key) DO NOTHING",
                        self.table
                    );
                    sqlx::query(&query)
                        .bind(key)
                        .bind(payload)
                        .execute(&self.pool)
                        .await
                } else {
                    let query = format!(
                        "UPDATE {} SET revision = revision + 1, payload = $3
                     WHERE key = $1 AND revision = $2",
                        self.table
                    );
                    sqlx::query(&query)
                        .bind(key)
                        .bind(expected)
                        .bind(payload)
                        .execute(&self.pool)
                        .await
                }
            })
            .map_err(|error| runtrell_postgres::storage_error("test.namespace.cas", error))?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

#[derive(Default)]
struct TrackedSource {
    bodies: MemoryBodySource,
    reads: Mutex<Vec<(String, Range<u64>)>>,
}

impl BodySource for TrackedSource {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: Range<u64>,
        reservation: &runtrell::preparation::MemoryReservation,
    ) -> Result<Vec<u8>> {
        assert_eq!(access.actor(), access.namespace());
        self.reads
            .lock()
            .unwrap()
            .push((body.version_id.clone(), range.clone()));
        self.bodies.read_range(access, body, range, reservation)
    }

    fn put(&self, access: &Access, body: &ExternalBody, bytes: &[u8]) -> Result<()> {
        self.bodies.put(access, body, bytes)
    }
}

impl PgNamespace {
    async fn payload(&self) -> Vec<u8> {
        sqlx::query_scalar(&format!("SELECT payload FROM {}", self.table))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn external_workspace_and_derived_bodies_round_trip_through_postgres_metadata() {
    const CHUNK: usize = 256 * 1024;
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .connect(&url)
        .await
        .unwrap();
    let schema = format!("external_body_{}", uuid::Uuid::new_v4().simple());
    let table = format!("{schema}.namespace_state");
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(&format!(
        "CREATE TABLE {table} (key text PRIMARY KEY, revision bigint NOT NULL, payload bytea NOT NULL)"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let backend = Arc::new(PgNamespace {
        runtime: Handle::current(),
        pool,
        table,
        loads: AtomicUsize::new(0),
    });
    let source = Arc::new(TrackedSource::default());
    let open = || {
        DataStore::external(backend.clone(), StoragePolicy::default())
            .with_body_source(source.clone())
            .with_inline_body_limit(1024)
    };
    let access = Access::owner(Namespace {
        owner: RunHandle {
            tenant: "tenant".into(),
            id: "run".into(),
        },
        agent: "agent".into(),
    });
    let bytes = vec![173; 2 * CHUNK + 17];
    let metadata = ExternalBody {
        version_id: "external-input-version".into(),
        bytes: bytes.len() as u64,
        hash: content_digest(&bytes),
        media_type: "application/pdf".into(),
    };
    source
        .bodies
        .insert(&access, &metadata, bytes.clone())
        .unwrap();
    let file = open()
        .link_external(&access, "input.pdf", None, metadata.clone())
        .await
        .unwrap();
    let persisted = backend.payload().await;
    assert!(persisted.len() < 2048);
    assert!(
        std::str::from_utf8(&persisted)
            .unwrap()
            .contains(&metadata.version_id)
    );
    assert_eq!(
        open().snapshot(&access).await.unwrap().files.as_slice(),
        std::slice::from_ref(&file)
    );
    assert!(source.reads.lock().unwrap().is_empty());

    backend.loads.store(0, Ordering::Relaxed);
    assert_eq!(
        open()
            .read_workspace_body(&access, &file, CHUNK, bytes.len())
            .await
            .unwrap()
            .as_slice(),
        bytes,
    );
    assert_eq!(backend.loads.load(Ordering::Relaxed), 1);
    assert_eq!(
        std::mem::take(&mut *source.reads.lock().unwrap()),
        vec![
            (metadata.version_id.clone(), 0..CHUNK as u64),
            (
                metadata.version_id.clone(),
                CHUNK as u64..(2 * CHUNK) as u64
            ),
            (metadata.version_id, (2 * CHUNK) as u64..bytes.len() as u64),
        ],
    );

    let derived = vec![247; CHUNK + 29];
    let store = open();
    let staged = ArtifactStore::stage_named(
        &store,
        &access,
        ArtifactSpec {
            id: "derived-artifact".into(),
            class: DataClass::Intermediate,
            media_type: "application/octet-stream".into(),
        },
        &derived,
        0,
    )
    .await
    .unwrap();
    let StoredBody::External(derived_metadata) = &staged.body else {
        panic!("artifact exceeded the inline cap");
    };
    let staged_payload = backend.payload().await;
    assert!(staged_payload.len() < 4096);
    assert!(
        std::str::from_utf8(&staged_payload)
            .unwrap()
            .contains(&derived_metadata.version_id)
    );

    let reopened = open();
    let recovered = ArtifactStore::staged(&reopened, &access, &staged.id)
        .await
        .unwrap();
    assert_eq!(recovered, staged);
    let artifact = reopened.save(&access, recovered, 1).await.unwrap();
    assert_eq!(artifact.hash, content_digest(&derived));
    let saved_payload = backend.payload().await;
    assert!(saved_payload.len() < 4096);
    assert!(
        std::str::from_utf8(&saved_payload)
            .unwrap()
            .contains(&derived_metadata.version_id)
    );
    assert!(source.reads.lock().unwrap().is_empty());

    let part = open()
        .read_artifact(&access, &artifact, CHUNK as u64, CHUNK)
        .await
        .unwrap();
    assert_eq!(part.bytes(), &derived[CHUNK..]);
    assert_eq!(part.total, derived.len() as u64);
    assert!(!part.truncated);
    assert_eq!(
        *source.reads.lock().unwrap(),
        vec![
            (derived_metadata.version_id.clone(), 0..CHUNK as u64),
            (
                derived_metadata.version_id.clone(),
                CHUNK as u64..derived.len() as u64
            ),
        ],
    );
    let text = b"external-needle";
    let metadata = ExternalBody {
        version_id: "external-text".into(),
        bytes: text.len() as u64,
        hash: content_digest(text),
        media_type: "text/plain".into(),
    };
    source
        .bodies
        .insert(&access, &metadata, text.to_vec())
        .unwrap();
    let store = open();
    let linked = store
        .link_external(&access, "notes", None, metadata)
        .await
        .unwrap();
    assert_eq!(
        store.list(&access, None, 10).await.unwrap().entries[1],
        linked
    );
    let page = open()
        .search(&access, "needle", None, 10, 1024)
        .await
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].path, "notes");
    assert_eq!(page.entries[0].text, "external-needle");
    assert!(!String::from_utf8_lossy(&backend.payload().await).contains("external-needle"));
}
