// SPDX-License-Identifier: Apache-2.0
use runtrell::{data::*, memory::MemoryStore, *};
use runtrell_testkit::*;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Waker},
};
use tokio::sync::Notify;

async fn claimed(store: &MemoryStore, key: &str, deadline: Option<u64>) -> (Claim, String) {
    let account = store
        .create_account("tenant", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("tenant", key, account.clone(), "input");
    spec.deadline = deadline;
    let run = store.start(spec).await.unwrap();
    (
        store.claim(&run, "original", 0, 100).await.unwrap(),
        account,
    )
}

struct ConflictingTool {
    name: &'static str,
    data: DataStore,
    access: Access,
    base: u64,
    first: bool,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Tool for ConflictingTool {
    fn descriptor(&self) -> ToolDescriptor {
        BusinessTool::new(self.name).descriptor()
    }

    async fn invoke(&self, _: &ToolContext, _: Value) -> Result<ExternalResult> {
        self.entered.notify_one();
        if self.first {
            self.release.notified().await;
        }
        let won = match self
            .data
            .write(
                &self.access,
                "report",
                Some(self.base),
                self.name.as_bytes(),
            )
            .await
        {
            Ok(_) => true,
            Err(Error::Conflict) => false,
            Err(error) => return Err(error),
        };
        Ok(ExternalResult::Applied {
            physical_evidence: None,
            output: json!({"wrote": won}),
            usage: Usage::measured(0, 0, 0),
            external_id: None,
        })
    }

    async fn lookup(&self, _: &ToolContext, _: Value) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
}

#[tokio::test]
async fn undeclared_tools_run_in_order_and_competing_workspace_write_loses_cas() {
    let _outcomes = test_outcomes::guard();
    let store = Arc::new(MemoryStore::default());
    let (claim, _) = claimed(&store, "ordered-tools", None).await;
    let data = DataStore::memory(StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner: claim.run.clone(),
        agent: "main".into(),
    });
    let base = data
        .write(&access, "report", None, b"base")
        .await
        .unwrap()
        .revision;
    let release = Arc::new(Notify::new());
    let first = Arc::new(Notify::new());
    let second = Arc::new(Notify::new());
    let rt = Runtime {
        store: store.clone(),
        model: FakeModel::scripted(vec![
            FakeModel::calls(
                ["first", "second"]
                    .map(|name| ToolCall {
                        id: name.into(),
                        name: name.into(),
                        arguments: json!({}),
                    })
                    .to_vec(),
            ),
            FakeModel::decision(json!({"decision": "keep"})),
        ]),
        tools: [
            ("first", true, first.clone()),
            ("second", false, second.clone()),
        ]
        .map(|(name, is_first, entered)| ConflictingTool {
            name,
            data: data.clone(),
            access: access.clone(),
            base,
            first: is_first,
            entered,
            release: release.clone(),
        })
        .into(),
        policy: FakePolicy::default(),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let mut drive = pin!(rt.drive(&claim));
    tokio::select! {
        () = first.notified() => {}
        _ = &mut drive => panic!("drive completed before the first write"),
    }
    let second_entered = second.notified();
    let mut second_entered = pin!(second_entered);
    assert!(
        second_entered
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(
        store
            .operation(&claim.run, "tool:1:second")
            .await
            .unwrap()
            .is_none()
    );
    release.notify_one();
    assert_eq!(
        drive.await.unwrap().state,
        RunState::Terminal(Terminal::Succeeded)
    );
    assert!(
        second_entered
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_ready()
    );
    for (key, wrote) in [("tool:1:first", true), ("tool:1:second", false)] {
        let op = store.operation(&claim.run, key).await.unwrap().unwrap();
        assert!(op.settled);
        assert!(
            matches!(op.result, Some(ExternalResult::Applied { output, .. }) if output == json!({"wrote": wrote}))
        );
    }
    let revision = data.snapshot(&access).await.unwrap().revision;
    assert_eq!(revision, base + 1);
    assert_eq!(
        data.read(&access, "report", revision, 0, 32)
            .await
            .unwrap()
            .bytes(),
        b"first"
    );
}

#[tokio::test]
async fn sustained_asymmetric_queue_enforces_both_limits_and_expires_waiters() {
    let store = MemoryStore::new(Capacity {
        queue: 5,
        tenant_queue: 3,
        ..Capacity::default()
    });
    let clock = TestClock::default();
    let enqueue = |key: String, tenant: &str, deadline| {
        store.enqueue(QueueEntry {
            key,
            tenant: tenant.into(),
            scheduling: SchedulingPolicy::default(),
            deadline,
        })
    };
    let mut batch = std::collections::VecDeque::new();
    for i in 0..3 {
        let key = format!("batch-{i}");
        enqueue(key.clone(), "batch", 100).await.unwrap();
        batch.push_back(key);
    }
    for round in 1..=16 {
        let now = round * 4;
        clock.set(now);
        let quiet = format!("quiet-{round}");
        assert_eq!(
            enqueue(format!("over-tenant-{round}"), "batch", 100).await,
            Err(Error::Backpressure)
        );
        let (quiet_admitted, transient_admitted) = tokio::join!(
            enqueue(quiet.clone(), "quiet", now + 3),
            enqueue(format!("expiring-{round}"), "transient", now + 1),
        );
        quiet_admitted.unwrap();
        transient_admitted.unwrap();
        assert_eq!(
            enqueue(format!("over-global-{round}"), "another", 100).await,
            Err(Error::Backpressure)
        );
        assert_eq!(store.queue_len().await, 5);
        clock.set(now + 1);
        assert_eq!(
            store.dequeue(clock.now()).await.unwrap_err(),
            Error::QueueTimeout
        );
        assert_eq!(
            Some(store.dequeue(clock.now()).await.unwrap().unwrap().key),
            batch.pop_front()
        );
        let fresh = format!("refill-{round}");
        enqueue(fresh.clone(), "batch", 100).await.unwrap();
        batch.push_back(fresh);
        assert_eq!(
            store.dequeue(clock.now()).await.unwrap().unwrap().key,
            quiet
        );
    }
    for key in batch {
        assert_eq!(store.dequeue(clock.now()).await.unwrap().unwrap().key, key);
    }
    assert!(store.dequeue(clock.now()).await.unwrap().is_none());
}
