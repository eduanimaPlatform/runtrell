// SPDX-License-Identifier: Apache-2.0
// Shared contract fixture from runtrell-2a testkit (2d31acf).
use runtrell_testkit::SendBody;
use super::{MemoryStore, block_on};
use runtrell::*;
use runtrell_testkit::*;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
struct RetryModel {
    calls: AtomicU64,
    success: bool,
}
impl ModelPort for RetryModel {
    fn limits(&self) -> ModelLimits {
        FakeModel::default().limits()
    }
    fn input_upper_bound(&self, r: &PreparedModelRequest) -> Result<u64> {
        FakeModel::default().input_upper_bound(r)
    }
    fn recovery(&self) -> Option<(String, u64)> {
        Some(("retry".into(), 100))
    }
    async fn lookup(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
    async fn invoke(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<ExternalResult> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut usage = Usage::measured(3, 1, 4);
        usage.model = "fake".into();
        usage.cached = Some(0);
        if n == 0 || !self.success {
            Ok(ExternalResult::Failed {
 repair_hint: None,
 physical_evidence: None,
                code: "TRANSIENT".into(),
                usage,
                retry_after: Some(1_000),
                provider_diagnostic: None,
            })
        } else {
            Ok(ExternalResult::Applied {
 physical_evidence: None,
                output: serde_json::to_value(FakeModel::decision(json!({"decision":"answered"})))
                    .unwrap(),
                usage,
                external_id: None,
            })
        }
    }
}
#[test]
fn charged_retry_is_settled_before_next_attempt_and_uses_shared_budget() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(async {
        let s = Arc::new(MemoryStore::default());
        let a = s
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let h = s
            .start(RunSpec::new("t", "retry", a.clone(), "answer"))
            .await
            .unwrap();
        let c = s.claim(&h, "worker", 0, 100_000).await.unwrap();
        let clock = TestClock::default();
        let policy = FakePolicy::default();
        let rt = Runtime {
            store: s.clone(),
            model: RetryModel {
                calls: AtomicU64::new(0),
                success: true,
            },
            tools: Vec::<BusinessTool>::new(),
            policy,
            clock: clock.clone(),
            validator: std::sync::Arc::new(DecisionValidator::default()),
            finalizer: std::sync::Arc::new(DecisionFinalizer),
        };
        assert!(matches!(
            rt.drive(&c).await.unwrap().state,
            RunState::Waiting(_)
        ));
        assert_eq!(s.account(&a).await.unwrap().used.tokens, 4);
        assert_eq!(s.account(&a).await.unwrap().reserved.tokens, 0);
        assert!(matches!(
            rt.drive(&c).await.unwrap().state,
            RunState::Waiting(_)
        ));
        assert_eq!(rt.model.calls.load(Ordering::SeqCst), 1);
        // retry_after is 1_000 ms: still backing off one millisecond before it.
        clock.set(999);
        assert!(matches!(
            rt.drive(&c).await.unwrap().state,
            RunState::Waiting(_)
        ));
        assert_eq!(rt.model.calls.load(Ordering::SeqCst), 1);
        clock.set(1_000);
        assert_eq!(
            rt.drive(&c).await.unwrap().state,
            RunState::Terminal(Terminal::Succeeded)
        );
        assert_eq!(s.account(&a).await.unwrap().used.tokens, 8);
        assert_eq!(s.operations(&h).await.unwrap().len(), 2);
    });
}
#[test]
fn retry_bound_and_authorization_are_rechecked_after_restart() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(async {
        for revoke in [false, true] {
            let s = Arc::new(MemoryStore::default());
            let a = s
                .create_account("t", Amount::new(1000, 1000), None)
                .await
                .unwrap();
            let h = s
                .start(RunSpec::new("t", "retry", a, "answer"))
                .await
                .unwrap();
            let c = s.claim(&h, "worker", 0, 100_000).await.unwrap();
            let clock = TestClock::default();
            let policy = FakePolicy::default();
            let rt = Runtime {
                store: s.clone(),
                model: RetryModel {
                    calls: AtomicU64::new(0),
                    success: false,
                },
                tools: Vec::<BusinessTool>::new(),
                policy: policy.clone(),
                clock: clock.clone(),
                validator: std::sync::Arc::new(DecisionValidator::default()),
                finalizer: std::sync::Arc::new(DecisionFinalizer),
            };
            rt.drive(&c).await.unwrap();
            if revoke {
                policy.revoked.store(true, Ordering::SeqCst);
            }
            for time in 1..=3 {
                clock.set(time * 1_000);
                rt.drive(&c).await.unwrap();
            }
            assert_eq!(
                rt.model.calls.load(Ordering::SeqCst),
                if revoke { 1 } else { 3 }
            );
            assert!(matches!(
                s.get(&h).await.unwrap().state,
                RunState::Terminal(Terminal::Failed(_))
            ));
        }
    });
}

#[test]
fn outcome_retry_is_fenced_once_and_preserves_both_reservations() {
    let _outcomes = runtrell::test_outcomes::guard();
    block_on(async {
        let s = MemoryStore::default();
        let policy = AccountPolicy {
            continue_with_unknown: true,
            ..AccountPolicy::default()
        };
        let parent = s
            .create_account_with_policy("t", Amount::new(80, 80), None, policy.clone())
            .await
            .unwrap();
        let account = s
            .create_account_with_policy("t", Amount::new(200, 200), Some(parent.clone()), policy)
            .await
            .unwrap();
        let run = s
            .start(RunSpec::new(
                "t",
                "outcome-retry",
                account.clone(),
                "answer",
            ))
            .await
            .unwrap();
        let first = s.claim(&run, "first", 0, 10).await.unwrap();
        let mut original = DispatchRequest::new(
            "model:0",
            OperationKind::Model,
            "fake",
            json!({"model":"fake"}),
            Amount::new(40, 40),
        );
        original.scope = Some("model-proof".into());
        original.recovery_until = Some(100);
        let op = s.begin(&first, original.clone(), 0).await.unwrap();
        s.mark_sent(&first, &op.id, 1).await.unwrap();

        let mut replacement = original.clone();
        replacement.attempt = 2;
        replacement.outcome_retry = true;
        assert_eq!(
            s.begin(&first, replacement.clone(), 1).await,
            Err(Error::Conflict)
        );

        let second = s.claim(&run, "second", 10, 100).await.unwrap();
        s.record(
            &second,
            &op.id,
            ExternalResult::ambiguous(
                AmbiguityEvidence::DispatchRecorded,
                AmbiguityReason::RecoveryUnconfirmed,
            ),
            11,
        )
        .await
        .unwrap();

        let mut underquoted = replacement.clone();
        underquoted.reserve = Amount::new(1, 1);
        assert_eq!(
            s.begin(&second, underquoted, 11).await,
            Err(Error::Conflict)
        );
        assert_eq!(
            s.begin(&first, replacement.clone(), 11).await,
            Err(Error::OwnershipLost)
        );

        let (left, right) = tokio::join!(
            s.begin(&second, replacement.clone(), 11),
            s.begin(&second, replacement.clone(), 11),
        );
        let extra = left.unwrap();
        assert_ne!(extra.id, op.id);
        assert_eq!(extra.id, right.unwrap().id);
        for id in [&account, &parent] {
            let current = s.account(id).await.unwrap();
            assert_eq!(current.reserved, Amount::new(80, 80));
            assert_eq!(current.unknown, 1);
        }
        assert_eq!(
            s.proven_unsent(&second, &op.id, "model-proof", 11).await,
            Err(Error::UsageUnknown)
        );
        let (left, right) = tokio::join!(
            s.mark_sent(&second, &extra.id, 12),
            s.mark_sent(&second, &extra.id, 12),
        );
        assert!(matches!(
            (left, right),
            (Ok(()), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(()))
        ));
        assert_eq!(
            s.proven_unsent(&second, &extra.id, "model-proof", 12).await,
            Err(Error::UsageUnknown)
        );

        s.record(
            &second,
            &extra.id,
            ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: "TRANSIENT".into(),
                usage: Usage::measured(3, 1, 4),
                retry_after: Some(1),
                provider_diagnostic: None,
            },
            13,
        )
        .await
        .unwrap();

        replacement.attempt = 3;
        assert_eq!(
            s.begin(&second, replacement.clone(), 14).await,
            Err(Error::Conflict)
        );
        replacement.outcome_retry = false;
        assert_eq!(
            s.begin(&second, replacement, 14).await,
            Err(Error::Conflict)
        );
        assert_eq!(
            s.account(&parent).await.unwrap().reserved,
            Amount::new(40, 40)
        );
        s.record(
            &second,
            &op.id,
            ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage: Usage::measured(3, 1, 4),
                external_id: None,
            },
            14,
        )
        .await
        .unwrap();
        for id in [&account, &parent] {
            let current = s.account(id).await.unwrap();
            assert_eq!(current.reserved, Amount::new(0, 0));
            assert_eq!(current.unknown, 0);
            assert_eq!(current.used, Amount::new(8, 8));
        }
    });
}
