// SPDX-License-Identifier: Apache-2.0
use super::*;
use runtrell::data::{ExternalBody, content_digest};
use runtrell_testkit::SendBody;
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "requires Linux Docker and the ubuntu:24.04 image"]
async fn lost_owner_receipt_is_recovered_from_another_container() {
    let pool = pool().await;
    let schema = format!("receipt_oci_{}", uuid::Uuid::new_v4().simple());
    let shared = SharedDirectory::new(&schema);
    let store = PgStore::initialize(pool.clone(), &schema, Capacity::default())
        .await
        .unwrap();
    let version: i32 = sqlx::query_scalar(&format!("SELECT version FROM {schema}.schema_config"))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, 11);
    let owner = Owner::initialize(pool.clone(), &schema).await;
    let mut tx = pool.begin().await.unwrap();
    let account = store
        .create_account_in(&mut tx, "t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "receipt", account.clone(), "input");
    spec.basis_revision = 7;
    spec.config_version = "receipt-config-v1".into();
    spec.phases = vec![
        PhaseConfig {
            id: "collect".into(),
            tools: Default::default(),
            completion: CompletionPolicy::default(),
        },
        PhaseConfig {
            id: "finish".into(),
            tools: ["outbound".into()].into(),
            completion: CompletionPolicy::default(),
        },
    ];
    let run = store.start_service_in(&mut tx, spec, "s", 1).await.unwrap();
    tx.commit().await.unwrap();

    let mut ready_signal = listen_ready(&pool, &schema).await;
    let first = Container::start(&schema, "receipt-first", &shared.0);
    wait_ready(&mut ready_signal).await;
    drop(ready_signal);
    let committed = owner.receipt().await.unwrap();
    let pending = store.get(&run).await.unwrap();
    let stale = pending.owner.clone().unwrap();
    assert_eq!(pending.active_phase().unwrap().id, "collect");
    assert!(pending.pending_phase().is_none());
    assert!(pending.completion.is_none());
    assert_eq!(pending.spec.basis_revision, 7);
    assert_eq!(pending.spec.config_version, "receipt-config-v1");
    assert!(pending.checkpoint.is_some());
    assert_eq!(committed.generation, stale.generation);
    assert_eq!(owner.events().await, ["effect"]);
    docker(&["kill", "--signal", "KILL", &first.0]);
    assert_eq!(store.get(&run).await.unwrap(), pending);
    assert!(store.claim_next("early", 10, 10).await.unwrap().is_none());

    let replacement = Container::start(&schema, "receipt-replacement", &shared.0);
    assert_eq!(
        docker(&["wait", &replacement.0]).trim(),
        "0",
        "{}",
        docker(&["logs", &replacement.0])
    );
    let sealed = store.get(&run).await.unwrap();
    let seal = sealed.pending_phase().unwrap();
    assert_eq!(seal.generation, stale.generation + 1);
    assert_eq!(seal.output, candidate());
    assert_eq!(seal.receipt.hash, committed.candidate_digest);
    assert_eq!(owner.receipt().await.unwrap(), committed);
    assert_eq!(owner.events().await, ["effect", "publication"]);
    assert_eq!(
        store.account(&account).await.unwrap().used,
        Amount::new(4, 4)
    );

    settle_after_takeover(&store, &owner, &run, &account).await;
}

fn candidate() -> Value {
    json!({"decision": "publish"})
}

async fn settle_after_takeover(store: &PgStore, owner: &Owner, run: &RunHandle, account: &str) {
    let before = store
        .claim_next("before-settlement", 12, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&before.run, run);
    let current = store.get(run).await.unwrap();
    store
        .open_phase(&before, current.revision, PhaseInput::default(), 12)
        .await
        .unwrap();
    let reserved = Amount::new(10, 10);
    let request = DispatchRequest::new(
        "outbound",
        OperationKind::Tool,
        "outbound",
        Value::Null,
        reserved,
    );
    let operation = store
        .begin(&before, request, 12)
        .await
        .unwrap_or_else(|err| {
            panic!(
                "failed to begin outbound tool in finish phase for run {} at generation {}: {err:?}",
                run.id, before.generation
            )
        });
    store.mark_sent(&before, &operation.id, 12).await.unwrap();
    store
        .terminate(&before, Terminal::Failed("fixture ended".into()), 12)
        .await
        .unwrap();
    store
        .handoff(&before, "settlement pending", 13, 12)
        .await
        .unwrap();

    let attempt = store
        .claim_next("settlement", 13, 10)
        .await
        .unwrap()
        .unwrap();
    store
        .handoff(&attempt, "settlement pending", 14, 13)
        .await
        .unwrap();
    assert_eq!(store.account(account).await.unwrap().reserved, reserved);
    let retry = store.get(run).await.unwrap().settlement_retry.unwrap();
    assert_eq!(retry.next_at, 4_013);
    assert!(
        store
            .claim_next("too soon", retry.next_at - 1, 10)
            .await
            .unwrap()
            .is_none()
    );

    let reopened = PgStore::connect(pool().await, &owner.schema, Capacity::default())
        .await
        .unwrap();
    assert_eq!(
        reopened.get(run).await.unwrap().settlement_retry,
        Some(retry)
    );
    let store = &reopened;
    let recovered = store
        .claim_next("settlement", retry.next_at, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&recovered.run, run);
    assert!(recovered.generation > attempt.generation);
    let result = ExternalResult::Applied {
        output: json!({"done": true}),
        usage: Usage::measured(2, 1, 3),
        physical_evidence: None,
        external_id: Some("owner-effect".into()),
    };
    assert_eq!(
        owner
            .note_settlement(&attempt, &operation.id, retry.next_at)
            .await,
        Err(Error::OwnershipLost)
    );
    assert_eq!(
        owner
            .note_settlement(&recovered, "wrong-operation", retry.next_at)
            .await,
        Err(Error::Conflict)
    );
    owner
        .note_settlement(&recovered, &operation.id, retry.next_at)
        .await
        .unwrap();
    store.fail_next_write();
    assert_eq!(
        store
            .record(&recovered, &operation.id, result.clone(), retry.next_at)
            .await,
        Err(Error::Storage)
    );
    assert_eq!(store.account(account).await.unwrap().reserved, reserved);
    for _ in 0..2 {
        owner
            .note_settlement(&recovered, &operation.id, retry.next_at)
            .await
            .unwrap();
        store
            .record(&recovered, &operation.id, result.clone(), retry.next_at)
            .await
            .unwrap();
    }
    let settled = store.operation(run, "outbound").await.unwrap().unwrap();
    assert_eq!(settled.id, operation.id);
    assert!(settled.settled);
    assert_eq!(settled.send_count, 1);
    let budget = store.account(account).await.unwrap();
    assert_eq!(budget.reserved, Amount::default());
    assert_eq!(budget.used, Amount::new(7, 7));
    let terminal = store.get(run).await.unwrap();
    assert_eq!(
        terminal.state,
        RunState::Terminal(Terminal::Failed("fixture ended".into()))
    );
    assert_eq!(
        (terminal.stop, terminal.cleanup, terminal.settlement),
        (Progress::Pending, Progress::Pending, Progress::Confirmed)
    );
    // This fixture has no external process or sandbox to stop or reclaim.
    store
        .cleanup(
            &recovered,
            Progress::NotRequired,
            Progress::NotRequired,
            retry.next_at,
        )
        .await
        .unwrap();
    store
        .handoff(&recovered, "settled", retry.next_at + 1, retry.next_at)
        .await
        .unwrap();
    assert!(
        store
            .claim_next("finished", retry.next_at + 1, 10)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        owner.events().await,
        ["effect", "publication", "settlement"]
    );
}

#[derive(Clone)]
struct Owner {
    pool: sqlx::PgPool,
    schema: String,
}

#[derive(Debug, PartialEq, serde::Deserialize, serde::Serialize)]
struct Receipt {
    operation_id: String,
    generation: u64,
    checkpoint_digest: String,
    candidate_digest: String,
    validation: ValidationReceipt,
    workspace: runtrell::data::WorkspaceSnapshot,
    artifact: ArtifactRef,
}

impl Owner {
    async fn initialize(pool: sqlx::PgPool, schema: &str) -> Self {
        sqlx::query(&format!(
            "CREATE TABLE {schema}.owner_events (
                kind text PRIMARY KEY, sequence bigint GENERATED ALWAYS AS IDENTITY,
                operation_id text NOT NULL, payload jsonb NOT NULL
             )"
        ))
        .execute(&pool)
        .await
        .unwrap();
        Self {
            pool,
            schema: schema.into(),
        }
    }

    async fn receipt(&self) -> Option<Receipt> {
        let row: Option<sqlx::types::Json<Receipt>> = sqlx::query_scalar(&format!(
            "SELECT payload FROM {}.owner_events WHERE kind='effect'",
            self.schema,
        ))
        .fetch_optional(&self.pool)
        .await
        .unwrap();
        row.map(|value| value.0)
    }

    async fn events(&self) -> Vec<String> {
        sqlx::query_scalar(&format!(
            "SELECT kind FROM {}.owner_events ORDER BY sequence",
            self.schema,
        ))
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn transaction(
        &self,
        claim: &Claim,
        now: u64,
    ) -> Result<sqlx::Transaction<'_, sqlx::Postgres>> {
        let mut tx = self.pool.begin().await.map_err(|_| Error::Storage)?;
        sqlx::query("SET LOCAL synchronous_commit = on")
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Storage)?;
        // Serialize the fixture's writes with generation changes on the Run row.
        let current: Option<bool> = sqlx::query_scalar(&format!(
            "SELECT COALESCE(owner_worker=$3 AND owner_generation=$4::text::numeric
                      AND lease_until>$5::text::numeric, false)
             FROM {}.runs WHERE tenant=$1 AND id=$2 FOR UPDATE",
            self.schema
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .bind(&claim.worker)
        .bind(claim.generation.to_string())
        .bind(now.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| Error::Storage)?;
        if current != Some(true) {
            return Err(Error::OwnershipLost);
        }
        Ok(tx)
    }

    async fn note_phase(
        &self,
        claim: &Claim,
        now: u64,
        evidence: Receipt,
        first: bool,
    ) -> Result<()> {
        let mut tx = self.transaction(claim, now).await?;
        if first {
            sqlx::query(&format!(
                "INSERT INTO {}.owner_events(kind,operation_id,payload) VALUES('effect',$1,$2)",
                self.schema,
            ))
            .bind(&evidence.operation_id)
            .bind(sqlx::types::Json(&evidence))
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Storage)?;
        } else {
            let saved: sqlx::types::Json<Receipt> = sqlx::query_scalar(&format!(
                "SELECT payload FROM {}.owner_events WHERE kind='effect'",
                self.schema,
            ))
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| Error::Storage)?;
            if saved.0
                != (Receipt {
                    generation: saved.0.generation,
                    ..evidence
                })
            {
                return Err(Error::Conflict);
            }
            sqlx::query(&format!(
                "INSERT INTO {}.owner_events(kind,operation_id,payload)
                 VALUES('publication',$1,$2) ON CONFLICT (kind) DO NOTHING",
                self.schema,
            ))
            .bind(&saved.0.operation_id)
            .bind(sqlx::types::Json(&saved.0.candidate_digest))
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Storage)?;
        }
        tx.commit().await.map_err(|_| Error::Storage)
    }

    async fn note_settlement(&self, claim: &Claim, operation_id: &str, now: u64) -> Result<()> {
        let mut tx = self.transaction(claim, now).await?;
        let matches: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM {}.attempts
             WHERE tenant=$1 AND run_id=$2 AND id=$3 AND operation_key='outbound')",
            self.schema,
        ))
        .bind(&claim.run.tenant)
        .bind(&claim.run.id)
        .bind(operation_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| Error::Storage)?;
        if !matches {
            return Err(Error::Conflict);
        }
        sqlx::query(&format!(
            "INSERT INTO {}.owner_events(kind,operation_id,payload)
             VALUES('settlement',$1,'null') ON CONFLICT (kind) DO NOTHING",
            self.schema,
        ))
        .bind(operation_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Storage)?;
        tx.commit().await.map_err(|_| Error::Storage)
    }
}

struct SharedBody {
    path: PathBuf,
    namespace: Namespace,
}

impl runtrell::data::BodySource for SharedBody {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: std::ops::Range<u64>,
        _reservation: &runtrell::preparation::MemoryReservation,
    ) -> Result<Vec<u8>> {
        if access.namespace() != &self.namespace || access.actor() != &self.namespace {
            return Err(Error::PermissionDenied);
        }
        if body.version_id != "source-v1" {
            return Err(Error::NotFound);
        }
        use std::io::{Read, Seek, SeekFrom};

        let mut file = std::fs::File::open(&self.path).map_err(|_| Error::Storage)?;
        let size = file.metadata().map_err(|_| Error::Storage)?.len();
        if range.start > range.end || range.end > size {
            return Err(Error::Conflict);
        }
        let length = usize::try_from(range.end - range.start).map_err(|_| Error::Conflict)?;
        let mut bytes = vec![0; length];
        file.seek(SeekFrom::Start(range.start))
            .map_err(|_| Error::Storage)?;
        file.read_exact(&mut bytes).map_err(|_| Error::Storage)?;
        Ok(bytes)
    }
}

struct PhaseOwner {
    owner: Owner,
    data: DataStore,
    access: Access,
    now: u64,
    first: bool,
}

impl Finalizer for PhaseOwner {
    fn finalize(&self, _: &RunRecord, _: Value, _: ValidationReceipt) -> Result<Completion> {
        panic!("the intermediate phase must seal before final completion")
    }

    fn complete_phase(
        &self,
        claim: &Claim,
        operation_id: &str,
        run: &RunRecord,
        output: &Value,
        receipt: &ValidationReceipt,
    ) -> Result<()> {
        tokio::runtime::Handle::current().block_on(async {
            let snapshot = self.data.snapshot(&self.access).await?;
            let actual = self
                .data
                .read(&self.access, "report", snapshot.revision, 0, 100)
                .await?;
            assert_eq!(actual.bytes(), WORKSPACE_BYTES);
            assert_eq!(receipt.basis_revision, 7);
            assert_eq!(receipt.config_version, run.spec.config_version);
            assert!(receipt.passed);
            assert_eq!(receipt.hash, digest(output));
            let evidence = Receipt {
                operation_id: operation_id.into(),
                generation: claim.generation,
                checkpoint_digest: digest(&json!(run.checkpoint)),
                candidate_digest: receipt.hash.clone(),
                validation: receipt.clone(),
                workspace: snapshot,
                artifact: self.data.artifact(&self.access, "phase-artifact").await?,
            };
            assert_eq!(
                self.data
                    .read_artifact(&self.access, &evidence.artifact, 0, 100)
                    .await?
                    .bytes(),
                ARTIFACT_BYTES
            );
            self.owner
                .note_phase(claim, self.now, evidence, self.first)
                .await?;
            if self.first {
                signal_ready(&self.owner.pool, &self.owner.schema).await;
            }
            Ok::<(), Error>(())
        })?;
        if self.first {
            // The parent observes the committed effect and kills this container
            // while the confirmation is still blocked here.
            loop {
                std::thread::park();
            }
        }
        Ok(())
    }
}

struct ValidateOnce(bool);

impl Validator for ValidateOnce {
    fn validate(&self, run: &RunRecord, value: &Value) -> Result<ValidationReceipt> {
        assert!(self.0, "takeover must use the persisted validation receipt");
        runtrell_testkit::DecisionValidator::default().validate(run, value)
    }
}

pub(super) async fn worker(schema: &str, mode: &str) {
    use runtrell_testkit::{BusinessTool, FakeModel, FakePolicy, TestClock};
    use std::sync::Arc;

    let first = match mode {
        "receipt-first" => true,
        "receipt-replacement" => false,
        _ => panic!("unexpected receipt worker mode"),
    };
    let now = if first { 1 } else { 11 };
    let pool = pool().await;
    let store = Arc::new(
        PgStore::connect(pool.clone(), schema, Capacity::default())
            .await
            .unwrap(),
    );
    let owner = Owner {
        pool,
        schema: schema.into(),
    };

    let prior = if first {
        None
    } else {
        let runs = store.recovery_candidates(now).await.unwrap();
        let [run] = runs.as_slice() else {
            panic!("expected exactly one recoverable run");
        };
        Some(store.get(run).await.unwrap())
    };
    let claim = store
        .claim_next("phase-owner", now, 10)
        .await
        .unwrap()
        .unwrap();
    if let Some(prior) = prior {
        let stale = prior.owner.unwrap();
        assert_eq!(stale.worker, claim.worker);
        assert_eq!(
            owner
                .note_phase(&stale, now, owner.receipt().await.unwrap(), false)
                .await,
            Err(Error::OwnershipLost)
        );
        let mut saved = owner.receipt().await.unwrap();
        let checkpoint = prior.checkpoint.unwrap();
        assert_eq!(
            store
                .checkpoint(&stale, prior.revision, checkpoint, now)
                .await,
            Err(Error::OwnershipLost)
        );
        assert_eq!(
            store
                .finalize(
                    &stale,
                    Completion {
                        id: "stale-publication".into(),
                        output: candidate(),
                        receipt: saved.validation.clone(),
                    },
                    now
                )
                .await,
            Err(Error::OwnershipLost)
        );
        saved.operation_id.push_str("-mismatch");
        assert_eq!(
            owner.note_phase(&claim, now, saved, false).await,
            Err(Error::Conflict)
        );
    }

    let access = access(&claim.run);
    let root = Path::new("/service-data");
    let body_path = root.join("external-report");
    let data = DataStore::local(root, StoragePolicy::default())
        .unwrap()
        .with_body_source(Arc::new(SharedBody {
            path: body_path.clone(),
            namespace: access.namespace().clone(),
        }));
    if first {
        let mut file = std::fs::File::create(body_path).unwrap();
        std::io::Write::write_all(&mut file, WORKSPACE_BYTES).unwrap();
        file.sync_all().unwrap();
        data.link_external(
            &access,
            "report",
            None,
            ExternalBody {
                version_id: "source-v1".into(),
                media_type: "text/plain".into(),
                bytes: WORKSPACE_BYTES.len() as u64,
                hash: content_digest(WORKSPACE_BYTES),
            },
        )
        .await
        .unwrap();
        let staged = data
            .stage_named(
                &access,
                ArtifactSpec {
                    id: "phase-artifact".into(),
                    media_type: "application/octet-stream".into(),
                    class: DataClass::Intermediate,
                },
                ARTIFACT_BYTES,
                now,
            )
            .unwrap();
        data.save(&access, staged, now).await.unwrap();
    }
    let clock = TestClock::default();
    clock.set(now);
    let model = if first {
        FakeModel::scripted(vec![FakeModel::decision(candidate())])
    } else {
        FakeModel::default()
    };
    let rt = Runtime {
        store,
        model: model.clone(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock,
        validator: Arc::new(ValidateOnce(first)),
        finalizer: Arc::new(PhaseOwner {
            owner,
            data,
            access,
            now,
            first,
        }),
    };
    let sealed = rt.drive(&claim).await.unwrap();
    assert!(!first, "the first worker ran past the lost response");
    assert!(model.requests.lock().unwrap().is_empty());
    assert_eq!(sealed.pending_phase().unwrap().output, candidate());
}
