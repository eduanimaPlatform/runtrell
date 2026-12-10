// SPDX-License-Identifier: Apache-2.0
//! Disposable PostgreSQL and two isolated OCI processes. Run the ignored
//! process-loss test explicitly on a Linux Docker host with ubuntu:24.04.
#![cfg(target_os = "linux")]
use runtrell::data::{
    Access, ArtifactRef, ArtifactStore, DataClass, DataStore, Namespace, StoragePolicy,
    WorkspaceStore,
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
                &format!("RT_TEST_SCHEMA={schema}"),
                "-e",
                &format!("RT_TEST_MODE={mode}"),
                "-v",
                &mount,
                "-v",
                &data_mount,
                "--entrypoint",
                "/service-test",
                "ubuntu:24.04",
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
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("RUNTRELL_TEST_DATABASE_URL").expect("dedicated database required");
    runtrell_postgres::pool_options()
        .max_connections(2)
        .connect(&url)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Linux Docker and the ubuntu:24.04 image"]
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
    let first = Container::start(&schema, "first", &shared.0);
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let saved = store.get(&run).await.unwrap();
            if saved.checkpoint.is_some() {
                return saved.owner.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "first worker failed to checkpoint: {}",
            docker(&["logs", &first.0])
        )
    });
    docker(&["kill", "--signal", "KILL", &first.0]);
    assert!(store.claim_next("early", 10, 10).await.unwrap().is_none());

    let replacement = Container::start(&schema, "replacement", &shared.0);
    assert_eq!(
        docker(&["wait", &replacement.0]).trim(),
        "0",
        "{}",
        docker(&["logs", &replacement.0]),
    );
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
    let schema = std::env::var("RT_TEST_SCHEMA").unwrap();
    let mode = std::env::var("RT_TEST_MODE").unwrap();
    if mode.starts_with("receipt-") {
        receipt::worker(&schema, &mode).await;
        return;
    }
    let store = PgStore::connect(pool().await, &schema, Capacity::default())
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
        std::future::pending::<()>().await;
    } else {
        let claim = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(claim) = store.claim_next("replacement", 11, 10).await.unwrap() {
                    break claim;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("expired ownership should become available");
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
        store.handoff(&claim, "paused", 100, 11).await.unwrap();
    }
}
