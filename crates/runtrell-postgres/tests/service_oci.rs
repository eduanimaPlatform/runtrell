// SPDX-License-Identifier: Apache-2.0
//! Disposable PostgreSQL and two isolated OCI processes. Run the ignored
//! process-loss tests on a Linux Docker host with the selected Ubuntu image.
//! Set RUNTRELL_OCI_POSTGRES_MAJOR to 16 for PostgreSQL 16. CI defaults to 18.
#![cfg(target_os = "linux")]
use runtrell::data::{
    Access, ArtifactRef, ArtifactSpec, ArtifactStore, DataClass, DataStore, Namespace,
    StoragePolicy, WorkspaceStore,
};
use runtrell::*;
use runtrell_postgres::PgStore;

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[path = "service_oci/receipt.rs"]
mod receipt;

const WORKSPACE_BYTES: &[u8] = b"workspace report\n";
const ARTIFACT_BYTES: &[u8] = b"artifact\x00body\xff";

fn access(run: &RunHandle) -> Access {
    Access::owner(Namespace {
        owner: run.clone(),
        agent: "main".into(),
    })
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    if args[0] == "logs" {
        return stdout + &String::from_utf8_lossy(&output.stderr);
    }
    stdout
}

struct Container(String);

impl Container {
    fn start(schema: &str, mode: &str, shared: &Path) -> Self {
        let ubuntu =
            std::env::var("RUNTRELL_OCI_UBUNTU_VERSION").unwrap_or_else(|_| "24.04".into());
        let executable = std::env::current_exe().unwrap();
        let mount = format!("{}:/service-test:ro", executable.display());
        let data_mount = format!("{}:/service-data", shared.display());
        let owner = shared.metadata().unwrap();
        let user = format!("{}:{}", owner.uid(), owner.gid());
        Self(
            docker(&[
                "run",
                "-d",
                "--pull",
                "never",
                "--network",
                "host",
                "--user",
                &user,
                "-e",
                "RUNTRELL_TEST_DATABASE_URL",
                "-e",
                "RUNTRELL_OCI_POSTGRES_MAJOR",
                "-e",
                &format!("RT_TEST_SCHEMA={schema}"),
                "-e",
                &format!("RT_TEST_MODE={mode}"),
                "-e",
                &format!("RT_TEST_UBUNTU_VERSION={ubuntu}"),
                "-v",
                &mount,
                "-v",
                &data_mount,
                "--entrypoint",
                "/service-test",
                &format!("ubuntu:{ubuntu}"),
                "--ignored",
                "--exact",
                "oci_worker_child",
                "--nocapture",
            ])
            .trim()
            .into(),
        )
    }
}

struct SharedDirectory(PathBuf);

impl SharedDirectory {
    fn new(schema: &str) -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(schema);
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for SharedDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-fv", &self.0]).output();
    }
}

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    let pool = runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap();
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::integer")
        .fetch_one(&pool)
        .await
        .unwrap();
    let expected = match std::env::var("RUNTRELL_OCI_POSTGRES_MAJOR").as_deref() {
        Ok("16") => 16,
        Ok("18") | Err(std::env::VarError::NotPresent) => 18,
        _ => panic!("RUNTRELL_OCI_POSTGRES_MAJOR must be 16 or 18"),
    };
    assert_eq!(
        version / 10_000,
        expected,
        "unexpected PostgreSQL version {version}"
    );
    pool
}

#[tokio::test]
#[ignore = "requires Linux Docker, an Ubuntu worker image and disposable PostgreSQL"]
async fn killed_owner_is_replaced_in_another_container() {
    let pool = pool().await;
    let schema = format!("service_oci_{}", uuid::Uuid::new_v4().simple());
    let shared = SharedDirectory::new(&schema);
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start_service_in(&mut tx, RunSpec::new("t", "key", account, "input"), "s", 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut ready_signal = listen_ready(&pool, &schema).await;
    let first = Container::start(&schema, "first", &shared.0);
    wait_ready(&mut ready_signal).await;
    drop(ready_signal);
    let ready = store.get(&run).await.unwrap().owner.unwrap();
    docker(&["kill", "--signal", "KILL", &first.0]);
    assert!(store.claim_next("early", 10, 10).await.unwrap().is_none());

    let replacement = Container::start(&schema, "replacement", &shared.0);
    wait_for_replacement(&replacement).await;
    let saved = store.get(&run).await.unwrap();
    assert_eq!(saved.generation, ready.generation + 1);
    assert_eq!(saved.checkpoint.unwrap().payload["workspace_revision"], 1);
    assert_eq!(
        store.check(&ready, 11, false).await.unwrap_err(),
        Error::OwnershipLost
    );
    assert_eq!(store.service_metrics(11).await.unwrap().takeovers, 1);
    assert_eq!(store.slot_count(OperationKind::Run).await.unwrap(), 0);
}

#[tokio::test]
#[ignore = "invoked only as the container entrypoint"]
async fn oci_worker_child() {
    let ubuntu = std::env::var("RT_TEST_UBUNTU_VERSION").unwrap();
    let release = std::fs::read_to_string("/etc/os-release").unwrap();
    let version = format!("VERSION_ID=\"{ubuntu}\"");
    assert!(release.lines().any(|line| line == "ID=ubuntu"));
    assert!(release.lines().any(|line| line == version));
    let schema = std::env::var("RT_TEST_SCHEMA").unwrap();
    let mode = std::env::var("RT_TEST_MODE").unwrap();
    if mode.starts_with("receipt-") {
        receipt::worker(&schema, &mode).await;
        return;
    }
    let pool = pool().await;
    let store = PgStore::connect(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let data = DataStore::local(Path::new("/service-data"), StoragePolicy::default()).unwrap();
    if mode == "first" {
        let claim = store.claim_next("first", 1, 10).await.unwrap().unwrap();
        let revision = store.get(&claim.run).await.unwrap().revision;
        let access = access(&claim.run);
        data.write(&access, "report", None, WORKSPACE_BYTES)
            .await
            .unwrap();
        let workspace_revision = data.snapshot(&access).await.unwrap().revision;
        let artifact = data
            .put(&access, ARTIFACT_BYTES, DataClass::Intermediate, 1)
            .await
            .unwrap();
        store
            .checkpoint(
                &claim,
                revision,
                Checkpoint {
                    schema: 1,
                    revision,
                    payload: serde_json::json!({
                        "workspace_revision": workspace_revision,
                        "artifact": artifact,
                    }),
                    messages: Vec::new(),
                    cursor: 0,
                },
                1,
            )
            .await
            .unwrap();
        // The sandbox has a newer copy and its next Artifact body has been staged.
        // The worker has yet to publish either change when the parent kills it.
        let private_root = Path::new("/tmp/unpublished-workspace");
        std::fs::create_dir(private_root).unwrap();
        let private = DataStore::local(private_root, StoragePolicy::default()).unwrap();
        private
            .write(&access, "report", None, b"unpublished")
            .await
            .unwrap();
        data.stage_named(
            &access,
            ArtifactSpec {
                id: "interrupted-save".into(),
                media_type: "application/octet-stream".into(),
                class: DataClass::Intermediate,
            },
            b"unpublished",
            1,
        )
        .unwrap();
        signal_ready(&pool, &schema).await;
        std::future::pending::<()>().await;
    } else {
        let claim = store
            .claim_next("replacement", 11, 10)
            .await
            .unwrap()
            .unwrap();
        let checkpoint = store.get(&claim.run).await.unwrap().checkpoint.unwrap();
        let workspace_revision = checkpoint.payload["workspace_revision"].as_u64().unwrap();
        let access = access(&claim.run);
        assert_eq!(
            data.read(&access, "report", workspace_revision, 0, 100)
                .await
                .unwrap()
                .bytes(),
            WORKSPACE_BYTES,
        );
        let artifact: ArtifactRef =
            serde_json::from_value(checkpoint.payload["artifact"].clone()).unwrap();
        assert_eq!(
            data.read_artifact(&access, &artifact, 0, 100)
                .await
                .unwrap()
                .bytes(),
            ARTIFACT_BYTES,
        );
        assert_eq!(
            data.snapshot(&access).await.unwrap().revision,
            workspace_revision
        );
        assert!(data.staged(&access, "interrupted-save").is_ok());
        assert_eq!(
            data.artifact(&access, "interrupted-save")
                .await
                .unwrap_err(),
            Error::NotFound
        );
        store.handoff(&claim, "paused", 100, 11).await.unwrap();
    }
}

async fn listen_ready(pool: &sqlx::PgPool, schema: &str) -> sqlx::postgres::PgListener {
    let mut listener = sqlx::postgres::PgListener::connect_with(pool)
        .await
        .unwrap();
    listener.listen(schema).await.unwrap();
    listener
}

async fn signal_ready(pool: &sqlx::PgPool, schema: &str) {
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(schema)
        .execute(pool)
        .await
        .unwrap();
}

async fn wait_ready(listener: &mut sqlx::postgres::PgListener) {
    tokio::time::timeout(Duration::from_secs(10), listener.recv())
        .await
        .expect("worker did not reach the interruption point")
        .unwrap();
}

async fn wait_for_replacement(container: &Container) {
    let id = container.0.clone();
    let wait = tokio::task::spawn_blocking(move || docker(&["wait", &id]));
    let status = tokio::time::timeout(Duration::from_secs(15), wait)
        .await
        .expect("replacement has not exited")
        .unwrap();
    assert_eq!(status.trim(), "0", "{}", docker(&["logs", &container.0]));
}
