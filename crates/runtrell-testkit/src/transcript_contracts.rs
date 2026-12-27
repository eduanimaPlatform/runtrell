// SPDX-License-Identifier: Apache-2.0
use crate::*;

pub async fn unsuccessful_transcript_purge(store: &impl ControlStore) {
    for terminal in [
        Terminal::Failed("failure reason".into()),
        Terminal::Cancelled("cancel reason".into()),
        Terminal::DeadlineReached,
        Terminal::StorageByteLimit,
    ] {
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", &format!("{terminal:?}"), account.clone(), "run body");
        spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        let run = store.start(spec.clone()).await.unwrap();
        let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
        let checkpoint = Checkpoint {
            schema: 1,
            revision: 0,
            cursor: 3,
            messages: vec![],
            payload: json!({"body":"checkpoint body"}),
        };
        let revision = store.get(&run).await.unwrap().revision;
        store
            .checkpoint(&claim, revision, checkpoint.clone(), 1)
            .await
            .unwrap();
        let request = DispatchRequest::new(
            "tool:0",
            OperationKind::Tool,
            "tool",
            json!({"body":"attempt input"}),
            Amount::new(10, 5),
        );
        let op = store.begin(&claim, request, 2).await.unwrap();
        store.mark_sent(&claim, &op.id, 2).await.unwrap();
        store
            .record(
                &claim,
                &op.id,
                ExternalResult::Applied {
                    physical_evidence: None,
                    output: json!({"body":"attempt output"}),
                    usage: Usage::measured(2, 3, 1),
                    external_id: None,
                },
                3,
            )
            .await
            .unwrap();
        let before = store.account(&account).await.unwrap();
        let attempt = store.list_operations(&run).await.unwrap().remove(0);

        store.wait(&claim, "retry backoff", 3).await.unwrap();
        let waiting = store.get(&run).await.unwrap();
        assert!(!waiting.transcript_purged());
        assert_eq!(waiting.checkpoint, Some(checkpoint.clone()));
        assert_eq!(
            store.list_operations(&run).await.unwrap(),
            vec![attempt.clone()]
        );

        if let Terminal::Cancelled(reason) = &terminal {
            store.cancel(&run, reason).await.unwrap();
        } else {
            store.terminate(&claim, terminal.clone(), 4).await.unwrap();
        }
        let record = store.get(&run).await.unwrap();
        assert_eq!(record.state, RunState::Terminal(terminal.clone()));
        assert_eq!(record.settlement, Progress::Confirmed);
        assert_eq!(store.account(&account).await.unwrap(), before);
        assert_eq!(store.start(spec.clone()).await.unwrap(), run);
        assert_eq!(store.find_request(&spec).await.unwrap(), Some(run.clone()));
        spec.input.clear();
        assert_eq!(store.start(spec).await, Err(Error::Conflict));
        let after = store.list_operations(&run).await.unwrap().remove(0);
        if terminal == Terminal::StorageByteLimit {
            assert!(!record.transcript_purged());
            assert_eq!(record.checkpoint, Some(checkpoint));
            assert_eq!(after, attempt);
        } else {
            assert!(record.transcript_purged());
            assert!(record.spec.input.is_empty());
            assert!(record.checkpoint.is_none());
            assert!(after.request.input.is_null());
            assert_eq!(after.finished_at, attempt.finished_at);
            assert!(matches!(after.result, Some(ExternalResult::Applied {
                output: Value::Null, usage, ..
            }) if usage.input == Some(2) && usage.output == Some(3)));
        }
    }
}

pub async fn pending_work_retains_transcript(store: &impl ControlStore) {
    for child_active in [false, true] {
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new(
            "t",
            &format!("pending-{child_active}"),
            account.clone(),
            "run body",
        );
        spec.transcript = TranscriptPolicy::PurgeOnTerminal;
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
        if child_active {
            let mut child = RunSpec::new("t", "child", account, "child body");
            child.parent = Some(run.clone());
            store.start(child).await.unwrap();
        } else {
            let op = store
                .begin(
                    &claim,
                    DispatchRequest::new(
                        "tool:0",
                        OperationKind::Tool,
                        "tool",
                        json!("attempt body"),
                        Amount::new(10, 5),
                    ),
                    1,
                )
                .await
                .unwrap();
            store.mark_sent(&claim, &op.id, 1).await.unwrap();
        }
        let attempts = store.list_operations(&run).await.unwrap();
        let terminal = Terminal::Failed("failure reason".into());
        store.terminate(&claim, terminal.clone(), 2).await.unwrap();
        let record = store.get(&run).await.unwrap();
        assert_eq!(record.state, RunState::Terminal(terminal));
        assert_eq!(record.spec.input, "run body");
        assert!(!record.transcript_purged());
        assert_eq!(store.list_operations(&run).await.unwrap(), attempts);
    }
}

pub async fn body_storage_limits_end_run<S: ControlStore>(store: Arc<S>) {
    use runtrell::data::{
        Access, ContextItem, DataClass, DataStore, Namespace, Source, StoragePolicy,
    };

    for class in [
        DataClass::Workspace,
        DataClass::Intermediate,
        DataClass::Final,
        DataClass::Checkpoint,
        DataClass::Log,
    ] {
        let account = store
            .create_account("t", Amount::new(1000, 1000), None)
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new(
                "t",
                &format!("body-store-{class:?}"),
                account,
                "input",
            ))
            .await
            .unwrap();
        let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
        let access = Access::owner(Namespace {
            owner: run.clone(),
            agent: "main".into(),
        });
        let mut policy = StoragePolicy::default();
        policy.classes.get_mut(&class).unwrap().max_bytes = if class == DataClass::Checkpoint {
            256
        } else {
            4
        };
        let data = DataStore::memory(policy);
        let runtime = Runtime {
            store: store.clone(),
            model: FakeModel::scripted(vec![FakeModel::decision(json!("x".repeat(512)))]),
            tools: Vec::<BusinessTool>::new(),
            policy: FakePolicy::default(),
            clock: TestClock::default(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        if class == DataClass::Checkpoint {
            let previous = data
                .append_context(
                    &access,
                    ContextItem {
                        source: Source::Document,
                        value: json!("previous context"),
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                runtime
                    .compact_context(&claim, &data, &access, "summary")
                    .await,
                Err(Error::StorageByteLimit)
            );
            assert_eq!(data.context(&access).await.unwrap(), previous);
        } else {
            let request = DispatchRequest::new(
                "save",
                OperationKind::Tool,
                "save",
                Value::Null,
                Amount::default(),
            );
            assert_eq!(
                runtime
                    .dispatch(
                        &claim,
                        request,
                        "save",
                        |_| async {
                            if class == DataClass::Workspace {
                                data.write(&access, "large.txt", None, b"too much").await?;
                            } else {
                                data.put(&access, b"too much", class, 0).await?;
                            }
                            panic!("body write should exceed the storage byte limit")
                        },
                        |_| async { Ok(Lookup::Unknown) },
                    )
                    .await,
                Err(Error::StorageByteLimit)
            );
        }
        assert_eq!(
            store.get(&run).await.unwrap().state,
            RunState::Terminal(Terminal::StorageByteLimit)
        );
    }
}
