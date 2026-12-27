// SPDX-License-Identifier: Apache-2.0
//! Durable preparation and adapter-reported physical-send evidence contracts.
use crate::SendBody;
use runtrell::test_outcomes::{ExpectedOutcome, OutcomeException, expect, expect_operations};
use runtrell::*;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

/// A deadline that expires after admission can discard only a never-sent intent.
/// Reopening the store must not restore its reservation or operation slot.
pub async fn abort_never_sent_retry<S: ControlStore>(first: Arc<S>, reopened: Arc<S>) {
    let account = first
        .create_account_with_policy(
            "t",
            Amount::new(100, 100),
            None,
            AccountPolicy {
                quantity_limits: [("calls".into(), 2)].into(),
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new("t", "abort-retry", account.clone(), "answer"))
        .await
        .unwrap();
    let claim = first.claim(&run, "worker", 0, 100_000).await.unwrap();
    let mut request = DispatchRequest::new(
        "model",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(10, 10),
    );
    request.quantities.insert("calls".into(), 1);
    let prior = first.begin(&claim, request.clone(), 0).await.unwrap();
    first.mark_sent(&claim, &prior.id, 0).await.unwrap();
    let mut billed = Usage::measured(1, 1, 2);
    billed.quantities.insert("calls".into(), 1);
    first
        .record(
            &claim,
            &prior.id,
            ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: "TRANSIENT".into(),
                usage: billed,
                retry_after: Some(1),
                provider_diagnostic: None,
            },
            0,
        )
        .await
        .unwrap();
    request.attempt = 2;
    let op = first.begin(&claim, request, 1).await.unwrap();
    assert_eq!(
        first.account(&account).await.unwrap().reserved,
        Amount::new(10, 10)
    );
    let mut wrong_generation = claim.clone();
    wrong_generation.generation += 1;
    assert_eq!(
        first.abort_unsent(&wrong_generation, &op.id, 60_000).await,
        Err(Error::OwnershipLost)
    );
    let result = first.abort_unsent(&claim, &op.id, 60_000).await.unwrap();
    let ExternalResult::Failed {
        code,
        usage,
        retry_after,
        ..
    } = result
    else {
        panic!("no-send failure")
    };
    assert_eq!(code, "RETRY_EXHAUSTED: total elapsed");
    assert_eq!(
        (usage.input, usage.output, usage.micro_usd, retry_after),
        (Some(0), Some(0), Some(0), None)
    );
    let saved = reopened.list_operations(&run).await.unwrap();
    assert_eq!(saved.len(), 2);
    let aborted = saved.iter().find(|saved| saved.id == op.id).unwrap();
    assert_eq!(
        (aborted.state.clone(), aborted.send_count, aborted.settled),
        (OperationState::Failed, 0, true)
    );
    let a = reopened.account(&account).await.unwrap();
    assert_eq!(a.reserved, Amount::default());
    assert_eq!(a.quantity_reserved.get("calls"), Some(&0));
    assert_eq!(a.unknown, 0);
    assert_eq!(
        reopened.abort_unsent(&claim, &op.id, 60_001).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        reopened.abort_unsent(&claim, &prior.id, 60_001).await,
        Err(Error::Conflict)
    );

    let sent_run = first
        .start(RunSpec::new("t", "sent-retry", account.clone(), "answer"))
        .await
        .unwrap();
    let sent_claim = first.claim(&sent_run, "worker", 0, 100_000).await.unwrap();
    let mut sent_request = DispatchRequest::new(
        "model",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(5, 5),
    );
    let sent_prior = first
        .begin(&sent_claim, sent_request.clone(), 0)
        .await
        .unwrap();
    first
        .mark_sent(&sent_claim, &sent_prior.id, 0)
        .await
        .unwrap();
    first
        .record(
            &sent_claim,
            &sent_prior.id,
            ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: "TRANSIENT".into(),
                usage: Usage::measured(1, 1, 2),
                retry_after: Some(1),
                provider_diagnostic: None,
            },
            0,
        )
        .await
        .unwrap();
    sent_request.attempt = 2;
    let sent = first.begin(&sent_claim, sent_request, 1).await.unwrap();
    first.mark_sent(&sent_claim, &sent.id, 1).await.unwrap();
    first.cancel(&sent_run, "owner requested").await.unwrap();
    assert_eq!(
        first.abort_unsent(&sent_claim, &sent.id, 60_000).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        reopened.account(&account).await.unwrap().reserved,
        Amount::new(5, 5)
    );
    expect_operations(
        &sent_run,
        [
            OutcomeException::unsettled("model", OperationKind::Model, OperationState::Sent)
                .at_attempt(2),
        ],
    );
}

/// A received transient failure can be retried under a new reservation even when
/// the first charge is unknown. Its original failed evidence survives recovery.
pub async fn failed_unknown_retry_and_owner_recovery<S: ControlStore>(
    first: Arc<S>,
    reopened: Arc<S>,
) {
    let policy = AccountPolicy {
        continue_with_unknown: true,
        ..AccountPolicy::default()
    };
    let parent = first
        .create_account_with_policy("t", Amount::new(100, 100), None, policy.clone())
        .await
        .unwrap();
    let account = first
        .create_account_with_policy("t", Amount::new(100, 100), Some(parent.clone()), policy)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new(
            "t",
            "failed-unknown-retry",
            account.clone(),
            "answer",
        ))
        .await
        .unwrap();
    let claim = first.claim(&run, "worker", 0, 100_000).await.unwrap();
    let old_shared = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let new_shared = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let price = Price {
        model: "fake".into(),
        input: 1_000_000,
        cached: 0,
        output: 1_000_000,
        reasoning: 1_000_000,
        image_input: 1_000_000,
        image_output: 1_000_000,
        cached_image_input: 0,
    };
    let mut request = DispatchRequest::new(
        "model",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(10, 10),
    );
    request.price = Some(price.clone());
    request.shared_budget_accounts = vec![old_shared.clone()];
    let first_op = first.begin(&claim, request.clone(), 0).await.unwrap();
    first.mark_sent(&claim, &first_op.id, 0).await.unwrap();
    let mut unknown = Usage::measured(3, 1, 0);
    unknown.micro_usd = None;
    unknown.cached = Some(0);
    unknown.model = "fake".into();
    let diagnostic = ProviderDiagnostic {
        phase: ProviderFailurePhase::HttpError,
        send_certainty: ProviderSendCertainty::Sent,
        http_status: Some(503),
        provider_type: None,
        provider_code: None,
        provider_param: None,
        request_id: None,
    };
    assert_eq!(
        first
            .record(
                &claim,
                &first_op.id,
                ExternalResult::Failed {
                    physical_evidence: None,
                    code: "provider-overloaded".into(),
                    usage: unknown.clone(),
                    retry_after: Some(6_000),
                    repair_hint: None,
                    provider_diagnostic: Some(diagnostic.clone()),
                },
                0
            )
            .await,
        Err(Error::UsageUnknown)
    );
    request.attempt = 2;
    request.shared_budget_accounts = vec![new_shared.clone()];
    let second_op = reopened.begin(&claim, request, 6_000).await.unwrap();
    reopened
        .mark_sent(&claim, &second_op.id, 6_000)
        .await
        .unwrap();
    assert_eq!(second_op.request.attempt, 2);
    assert_eq!(
        reopened.account(&parent).await.unwrap().reserved,
        Amount::new(20, 20)
    );
    assert_eq!(reopened.account(&parent).await.unwrap().unknown, 1);
    for (id, unknown) in [(&old_shared, 1), (&new_shared, 0)] {
        let balance = reopened.account(id).await.unwrap();
        assert_eq!(balance.reserved, Amount::new(10, 10));
        assert_eq!(balance.unknown, unknown);
    }
    let saved = reopened
        .list_operations(&run)
        .await
        .unwrap()
        .into_iter()
        .find(|op| op.id == first_op.id)
        .unwrap();
    assert_eq!(saved.provider_diagnostic(), Some(&diagnostic));
    assert!(matches!(saved.result, Some(ExternalResult::Failed { .. })));
    let recovery = SettlementRecovery {
        basis: "fake-provider-usage-receipt".into(),
        usage: unknown,
        price: Some(price),
    };
    let command = crate::owner_contracts::command("failed-unknown-recovery");
    let receipt = reopened
        .settle_recovered(&run, &first_op.id, recovery.clone(), command.clone(), 6_001)
        .await
        .unwrap();
    assert_eq!(
        reopened
            .settle_recovered(&run, &first_op.id, recovery, command, 6_002)
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(
        reopened.account(&parent).await.unwrap().reserved,
        Amount::new(10, 10)
    );
    assert_eq!(reopened.account(&parent).await.unwrap().unknown, 0);
    let old = reopened.account(&old_shared).await.unwrap();
    assert_eq!(old.unknown, 0);
    assert_eq!(old.reserved, Amount::default());
    assert_eq!(old.used, Amount::new(4, 4));
    let new = reopened.account(&new_shared).await.unwrap();
    assert_eq!(new.reserved, Amount::new(10, 10));
    assert_eq!(new.used, Amount::default());
    let saved = reopened
        .list_operations(&run)
        .await
        .unwrap()
        .into_iter()
        .find(|op| op.id == first_op.id)
        .unwrap();
    assert!(matches!(saved.result, Some(ExternalResult::Failed { .. })));
    assert_eq!(saved.provider_diagnostic(), Some(&diagnostic));
    expect(
        &run,
        ExpectedOutcome {
            exceptions: vec![
                OutcomeException::unsettled("model", OperationKind::Model, OperationState::Sent)
                    .at_attempt(2),
            ],
            operator_wait: true,
            ..Default::default()
        },
    );
}

/// The same contract runs against memory and a reopened PostgreSQL client.
pub async fn provider_diagnostic_survives_reopen<S: ControlStore>(first: Arc<S>, resumed: Arc<S>) {
    let account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = first
        .start(RunSpec::new(
            "t",
            "provider-diagnostic",
            account.clone(),
            "input",
        ))
        .await
        .unwrap();
    let claim = first.claim(&run, "first", 0, 100).await.unwrap();
    let operation = first
        .begin(
            &claim,
            DispatchRequest::new(
                "diagnostic",
                OperationKind::Model,
                "provider",
                json!({}),
                Amount::new(10, 10),
            ),
            0,
        )
        .await
        .unwrap();
    first.mark_sent(&claim, &operation.id, 0).await.unwrap();
    let diagnostic = ProviderDiagnostic {
        phase: ProviderFailurePhase::ResponseDecode,
        send_certainty: ProviderSendCertainty::Sent,
        http_status: Some(200),
        provider_type: None,
        provider_code: None,
        provider_param: None,
        request_id: None,
    };
    first
        .record(
            &claim,
            &operation.id,
            ExternalResult::ambiguous(
                AmbiguityEvidence::Provider(diagnostic.clone()),
                AmbiguityReason::ResponseLost,
            ),
            0,
        )
        .await
        .unwrap();
    // A later lookup that cannot recover the result must not erase transport evidence.
    first
        .record(&claim, &operation.id, crate::ambiguous_fixture(), 0)
        .await
        .unwrap();
    let saved = resumed
        .operation(&run, "diagnostic")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.provider_diagnostic(), Some(&diagnostic));
    assert_eq!(saved.send_count, 1);
    assert_eq!(saved.state, OperationState::Unknown);
    assert_eq!(
        resumed.account(&account).await.unwrap().reserved,
        Amount::new(10, 10)
    );
    assert_eq!(resumed.account(&account).await.unwrap().unknown, 1);
    let paid_account = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let paid_run = first
        .start(RunSpec::new(
            "t",
            "provider-http-failed",
            paid_account,
            "input",
        ))
        .await
        .unwrap();
    let paid_claim = first.claim(&paid_run, "first", 0, 100).await.unwrap();
    let paid_op = first
        .begin(
            &paid_claim,
            DispatchRequest::new(
                "http-failed",
                OperationKind::Model,
                "provider",
                json!({}),
                Amount::new(10, 10),
            ),
            0,
        )
        .await
        .unwrap();
    first.mark_sent(&paid_claim, &paid_op.id, 0).await.unwrap();
    let http_diagnostic = ProviderDiagnostic {
        phase: ProviderFailurePhase::HttpError,
        send_certainty: ProviderSendCertainty::Sent,
        http_status: Some(400),
        provider_type: Some(
            SafeProviderField::try_from("invalid_request_error".to_owned()).unwrap(),
        ),
        provider_code: None,
        provider_param: None,
        request_id: None,
    };
    let failed = ExternalResult::Failed {
        physical_evidence: None,
        code: "INVALID_REQUEST".into(),
        usage: Usage::default(),
        retry_after: None,
        repair_hint: None,
        provider_diagnostic: Some(http_diagnostic.clone()),
    };
    assert_eq!(
        first
            .record(&paid_claim, &paid_op.id, failed.clone(), 0)
            .await,
        Err(Error::UsageUnknown)
    );
    let saved = resumed
        .operation(&paid_run, "http-failed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.unsettled_result, Some(failed));
    assert_eq!(saved.provider_diagnostic(), Some(&http_diagnostic));
    assert_eq!(saved.send_count, 1);
    expect_operations(
        &run,
        [OutcomeException::unresolved(
            "diagnostic",
            OperationKind::Model,
            AmbiguityReason::InvocationInterrupted,
        )],
    );
    expect_operations(
        &paid_run,
        [OutcomeException::unresolved_usage(
            "http-failed",
            OperationKind::Model,
            OperationState::Failed,
            UsageIssue::Missing,
        )],
    );
}

/// Complete fenced observations recover without lookup; incomplete and stale
/// observations never authorize a guessed settlement. Use a fresh store client
/// as `resumed` to exercise the durable boundary as well as the shared contract.
pub async fn saved_observations<S: ControlStore>(first: Arc<S>, resumed: Arc<S>) {
    for case in [
        "complete",
        "failed",
        "proof",
        "reconcile",
        "incomplete",
        "late",
        "price",
        "quantity",
        "malformed",
    ] {
        let account = first
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let run = first
            .start(RunSpec::new("t", case, account.clone(), "input"))
            .await
            .unwrap();
        let old = first.claim(&run, "old", 0, 100).await.unwrap();
        let mut request = DispatchRequest::new(
            "saved",
            OperationKind::Sandbox,
            "external",
            json!({}),
            Amount::new(10, 10),
        );
        if case == "proof" {
            request.scope = Some("saved-proof".into());
            request.recovery_until = Some(1000);
        }
        if case == "price" {
            request.kind = OperationKind::Model;
            request.price = crate::FakeModel::default().limits().price;
        }
        if case == "malformed" {
            request.kind = OperationKind::Model;
        }
        if case == "quantity" {
            request.kind = OperationKind::Tool;
            request.quantities.insert("units".into(), 1);
        }
        let operation = first.begin(&old, request.clone(), 0).await.unwrap();
        first.mark_sent(&old, &operation.id, 0).await.unwrap();
        if case == "proof" {
            first
                .proven_unsent(&old, &operation.id, "saved-proof", 0)
                .await
                .unwrap();
        }
        let result = if case == "failed" {
            ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: "charged".into(),
                usage: Usage::measured(2, 3, 7),
                retry_after: Some(1),
                provider_diagnostic: None,
            }
        } else {
            ExternalResult::Applied {
                physical_evidence: None,
                output: json!({"receipt":case}),
                usage: if case == "incomplete" {
                    Usage::default()
                } else if case == "malformed" {
                    Usage {
                        cached: Some(99),
                        ..Usage::measured(2, 3, 7)
                    }
                } else if case == "price" {
                    Usage {
                        model: "fake".into(),
                        cached: Some(0),
                        micro_usd: None,
                        ..Usage::measured(2, 3, 7)
                    }
                } else {
                    Usage::measured(2, 3, 7)
                },
                external_id: Some(case.into()),
            }
        };
        if case != "late" {
            first
                .observe_result(&old, &operation.id, result.clone(), 0)
                .await
                .unwrap();
        }
        let current = resumed.claim(&run, "current", 101, 100).await.unwrap();
        assert_eq!(
            first
                .observe_result(&old, &operation.id, result.clone(), 101)
                .await,
            Err(Error::OwnershipLost)
        );
        let clock = crate::TestClock::default();
        clock.set(101);
        let rt = Runtime {
            store: resumed.clone(),
            model: crate::FakeModel::default(),
            tools: Vec::<crate::BusinessTool>::new(),
            policy: crate::FakePolicy::default(),
            clock,
            validator: Arc::new(crate::DecisionValidator::default()),
            finalizer: Arc::new(crate::DecisionFinalizer),
        };
        assert_eq!(
            rt.dispatch(
                &old,
                request.clone(),
                "action",
                |_| async { panic!("stale owner must not send") },
                |_| async { panic!("stale owner must not lookup") }
            )
            .await,
            Err(Error::OwnershipLost)
        );
        rt.policy.revoked.store(true, Ordering::SeqCst);
        assert_eq!(
            rt.dispatch(
                &current,
                request.clone(),
                "action",
                |_| async { panic!("revoked host must not send") },
                |_| async { panic!("revoked host must not lookup") }
            )
            .await,
            Err(Error::PermissionDenied)
        );
        rt.policy.revoked.store(false, Ordering::SeqCst);
        if case == "proof" {
            assert_eq!(
                resumed.mark_sent(&current, &operation.id, 101).await,
                Err(Error::Conflict)
            );
            assert_eq!(
                resumed
                    .proven_unsent(&current, &operation.id, "saved-proof", 101)
                    .await,
                Err(Error::Conflict)
            );
        }
        if case == "reconcile" {
            resumed.cancel(&run, "stop before recovery").await.unwrap();
            rt.reconcile(&current).await.unwrap();
            rt.reconcile(&current).await.unwrap();
        } else {
            let actual = rt
                .dispatch(
                    &current,
                    request.clone(),
                    "action",
                    |_| async { panic!("recovery must not resend") },
                    |_| async { Ok(Lookup::Unknown) },
                )
                .await;
            if matches!(
                case,
                "incomplete" | "late" | "price" | "quantity" | "malformed"
            ) {
                if case == "late" {
                    assert_eq!(actual, Err(Error::UsageUnknown));
                } else {
                    assert_eq!(actual, Ok(result.clone()));
                }
                let balance = resumed.account(&account).await.unwrap();
                assert_eq!(balance.used, Amount::default());
                assert_eq!(balance.reserved, Amount::new(10, 10));
                assert_eq!(balance.unknown, 1);
                let saved = resumed.operation(&run, "saved").await.unwrap().unwrap();
                assert!(!saved.settled);
                if case != "late" {
                    assert_eq!(saved.result, Some(result.clone()));
                    assert_eq!(saved.unsettled_result, Some(result.clone()));
                }
                if case == "malformed" {
                    let mut corrected = result.clone();
                    if let ExternalResult::Applied { usage, .. } = &mut corrected {
                        *usage = Usage::measured(2, 3, 7);
                    }
                    assert_eq!(
                        rt.dispatch(
                            &current,
                            request,
                            "action",
                            |_| async { panic!("correction must not resend") },
                            |_| async { Ok(Lookup::Found(corrected.clone())) }
                        )
                        .await,
                        Ok(corrected)
                    );
                    let balance = resumed.account(&account).await.unwrap();
                    assert_eq!(
                        (balance.used, balance.reserved, balance.unknown),
                        (Amount::new(5, 7), Amount::default(), 0)
                    );
                }
                let held = |kind, issue| OutcomeException {
                    operator_action: true,
                    ..OutcomeException::unresolved_usage(
                        "saved",
                        kind,
                        OperationState::Applied,
                        issue,
                    )
                };
                let exception = match case {
                    "incomplete" => Some(held(OperationKind::Sandbox, UsageIssue::Missing)),
                    "late" => Some(OutcomeException::unresolved(
                        "saved",
                        OperationKind::Sandbox,
                        AmbiguityReason::RecoveryUnconfirmed,
                    )),
                    "price" => Some(held(OperationKind::Model, UsageIssue::PricingUnavailable)),
                    "quantity" => Some(held(OperationKind::Tool, UsageIssue::SettlementUnverified)),
                    _ => None,
                };
                if let Some(exception) = exception {
                    expect_operations(&run, [exception]);
                }
                continue;
            }
            assert_eq!(actual, Ok(result.clone()));
            assert_eq!(
                rt.dispatch(
                    &current,
                    request,
                    "action",
                    |_| async { panic!("settled must not resend") },
                    |_| async { panic!("settled must not lookup") }
                )
                .await,
                Ok(result.clone())
            );
        }
        resumed
            .record(&current, &operation.id, result.clone(), 101)
            .await
            .unwrap();
        assert_eq!(
            resumed
                .record(&current, &operation.id, crate::ambiguous_fixture(), 101)
                .await,
            Err(Error::Conflict)
        );
        assert_eq!(
            resumed
                .observe_result(&current, &operation.id, crate::ambiguous_fixture(), 101)
                .await,
            Err(Error::Conflict)
        );
        let saved = resumed.operation(&run, "saved").await.unwrap().unwrap();
        assert!(saved.settled);
        assert_eq!(saved.result, Some(result));
        assert!(saved.unsettled_result.is_none());
        assert!(saved.usage_observations.is_empty());
        assert_eq!(saved.send_count, 1);
        let balance = resumed.account(&account).await.unwrap();
        assert_eq!(
            (balance.used, balance.reserved, balance.unknown),
            (Amount::new(5, 7), Amount::default(), 0)
        );
    }
}

struct PreparedModel {
    fail: AtomicBool,
    prepared: AtomicUsize,
    expires: AtomicU64,
    found: AtomicBool,
    unsent: AtomicBool,
    seen: Mutex<Vec<RecoveryProof>>,
    generation: Mutex<String>,
}
impl ModelPort for PreparedModel {
    fn limits(&self) -> ModelLimits {
        crate::FakeModel::scripted(vec![]).limits()
    }
    fn input_upper_bound(&self, _: &PreparedModelRequest) -> Result<u64> {
        Ok(5)
    }
    fn recovery(&self) -> Option<(String, u64)> {
        None
    }
    fn requires_recovery_preparation(&self) -> bool {
        true
    }
    async fn prepare_recovery(
        &self,
        c: &PreparationContext,
        _: &Value,
    ) -> Result<Option<RecoveryProof>> {
        self.prepared.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        assert_eq!(c.principal, "host");
        assert!(c.attempt >= 1);
        assert!(!c.key.is_empty());
        if self.fail.load(Ordering::SeqCst) {
            return Err(Error::Storage);
        }
        Ok(Some(RecoveryProof {
            bytes: vec![1, 2, 3],
            generation: self.generation.lock().unwrap().clone(),
            expires_at: self.expires.load(Ordering::SeqCst),
        }))
    }
    async fn invoke(&self, c: &ToolContext, _: PreparedModelRequest) -> Result<ExternalResult> {
        self.seen
            .lock()
            .unwrap()
            .push(c.recovery_proof.clone().unwrap());
        Ok(crate::ambiguous_fixture())
    }
    async fn lookup(&self, c: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
        assert_eq!(
            Some(&self.seen.lock().unwrap()[0]),
            c.recovery_proof.as_ref()
        );
        if c.recovery_proof.as_ref().unwrap().generation != *self.generation.lock().unwrap() {
            return Ok(Lookup::Unknown);
        }
        if self.unsent.load(Ordering::SeqCst) {
            return Ok(Lookup::NotFound {
                scope: c.recovery_proof.as_ref().unwrap().generation.clone(),
            });
        }
        if self.found.load(Ordering::SeqCst) {
            Ok(Lookup::Found(ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: Some(evidence()),
                code: "provider-failed".into(),
                usage: Usage::measured(0, 0, 2),
                retry_after: Some(1),
                provider_diagnostic: None,
            }))
        } else {
            Ok(Lookup::Unknown)
        }
    }
}
fn evidence() -> PhysicalSendEvidence {
    PhysicalSendEvidence {
        completeness: EvidenceCompleteness::Truncated,
        observations: vec![
            PhysicalSendObservation {
                sequence: 1,
                bytes: vec![9, 8],
            },
            PhysicalSendObservation {
                sequence: 3,
                bytes: vec![7],
            },
        ],
    }
}
pub async fn preparation_and_evidence<S: ControlStore>(s: Arc<S>) {
    let account = s
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "preparation", account.clone(), "judge"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let rt = Runtime {
        store: s.clone(),
        model: PreparedModel {
            fail: AtomicBool::new(true),
            prepared: AtomicUsize::new(0),
            expires: AtomicU64::new(50),
            found: AtomicBool::new(false),
            unsent: AtomicBool::new(false),
            seen: Mutex::new(vec![]),
            generation: Mutex::new("epoch-a".into()),
        },
        tools: Vec::<crate::BusinessTool>::new(),
        policy: crate::FakePolicy::default(),
        clock: crate::TestClock::default(),
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    let request = ModelRequest {
        attachments: vec![],
        model: "fake".into(),
        messages: vec![],
        tools: vec![],
        max_output: 5,
        metadata: Value::Null,
        images: vec![],
    };
    let d = DispatchRequest::new(
        "prepared",
        OperationKind::Model,
        "fake",
        json!(request),
        Amount::new(10, 10),
    );
    macro_rules! dispatch {
        () => {
            rt.dispatch(
                &c,
                d.clone(),
                "model",
                |ctx| {
                    let request = request.clone();
                    let model = &rt.model;
                    async move {
                        model
                            .invoke(&ctx, PreparedModelRequest::text(request)?)
                            .await
                    }
                },
                |ctx| {
                    let request = request.clone();
                    let model = &rt.model;
                    async move {
                        model
                            .lookup(&ctx, PreparedModelRequest::text(request)?)
                            .await
                    }
                },
            )
            .await
        };
    }
    assert_eq!(dispatch!(), Err(Error::Storage));
    assert!(s.list_operations(&h).await.unwrap().is_empty());
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    assert!(rt.model.seen.lock().unwrap().is_empty());
    rt.model.fail.store(false, Ordering::SeqCst);
    assert_eq!(dispatch!(), Ok(crate::ambiguous_fixture()));
    let op = s.operation(&h, "prepared").await.unwrap().unwrap();
    assert_eq!(op.request.recovery_until, Some(50));
    assert_eq!(
        op.request.recovery_proof.as_ref().unwrap().bytes,
        vec![1, 2, 3]
    );
    rt.model.fail.store(true, Ordering::SeqCst);
    assert_eq!(dispatch!(), Err(Error::UsageUnknown));
    assert_eq!(
        rt.model.prepared.load(Ordering::SeqCst),
        2,
        "existing unknown must not prepare again"
    );
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::new(10, 10)
    );
    assert_eq!(
        s.operation(&h, "prepared").await.unwrap().unwrap().request,
        op.request
    );
    *rt.model.generation.lock().unwrap() = "epoch-b".into();
    rt.model.found.store(true, Ordering::SeqCst);
    assert_eq!(
        dispatch!(),
        Err(Error::UsageUnknown),
        "changed adapter generation cannot validate original proof"
    );
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::new(10, 10)
    );
    *rt.model.generation.lock().unwrap() = "epoch-a".into();
    rt.model.found.store(true, Ordering::SeqCst);
    let failed = dispatch!().unwrap();
    s.record(&c, &op.id, failed.clone(), 0).await.unwrap();
    let saved = s.operation(&h, "prepared").await.unwrap().unwrap();
    assert_eq!(saved.result, Some(failed));
    assert_eq!(
        saved.usage_observations.len(),
        0,
        "logical observations are not physical sends"
    );
    assert_eq!(s.account(&account).await.unwrap().used, Amount::new(0, 2));
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    // A new billed attempt may obtain a new proof, but inherits the old absolute deadline.
    rt.model.fail.store(false, Ordering::SeqCst);
    rt.model.expires.store(200, Ordering::SeqCst);
    let mut retry = saved.request.clone();
    retry.attempt = 2;
    let result = rt
        .dispatch(
            &c,
            retry,
            "model",
            |ctx| {
                let model = &rt.model;
                let request = request.clone();
                async move {
                    model
                        .invoke(&ctx, PreparedModelRequest::text(request)?)
                        .await
                }
            },
            |_| async { Ok(Lookup::Unknown) },
        )
        .await
        .unwrap();
    assert_eq!(result, crate::ambiguous_fixture());
    let retry = s.operation(&h, "prepared").await.unwrap().unwrap();
    assert_eq!(retry.request.recovery_until, Some(50));
    assert_eq!(
        retry.request.recovery_proof.as_ref().unwrap().expires_at,
        200
    );
    let retry_failure = ExternalResult::Failed {
        repair_hint: None,
        physical_evidence: Some(evidence()),
        code: "retry failed".into(),
        usage: Usage::measured(0, 0, 0),
        retry_after: None,
        provider_diagnostic: None,
    };
    s.record(&c, &retry.id, retry_failure, 0).await.unwrap();
    let second = s
        .begin(
            &c,
            DispatchRequest::new(
                "success-evidence",
                OperationKind::Tool,
                "local",
                json!({}),
                Amount::new(0, 3),
            ),
            0,
        )
        .await
        .unwrap();
    let success = ExternalResult::Applied {
        physical_evidence: Some(PhysicalSendEvidence {
            completeness: EvidenceCompleteness::Complete,
            ..evidence()
        }),
        output: json!({}),
        usage: Usage::measured(0, 0, 3),
        external_id: None,
    };
    s.record(&c, &second.id, success.clone(), 0).await.unwrap();
    s.record(&c, &second.id, success.clone(), 0).await.unwrap();
    assert_eq!(
        s.operation(&h, "success-evidence")
            .await
            .unwrap()
            .unwrap()
            .result,
        Some(success)
    );
    assert_eq!(s.account(&account).await.unwrap().used, Amount::new(0, 5));
    let mut expiring = DispatchRequest::new(
        "expired-before-send",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(0, 3),
    );
    expiring.recovery_proof = Some(RecoveryProof {
        bytes: vec![4],
        generation: "epoch-a".into(),
        expires_at: 10,
    });
    expiring.recovery_until = Some(10);
    let pending = s.begin(&c, expiring, 0).await.unwrap();
    assert_eq!(
        s.mark_sent(&c, &pending.id, 10).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::new(0, 3)
    );
    assert_eq!(
        s.operation(&h, "expired-before-send")
            .await
            .unwrap()
            .unwrap()
            .send_count,
        0
    );
    let oversized = PhysicalSendEvidence {
        observations: vec![PhysicalSendObservation {
            sequence: 0,
            bytes: vec![0; 65_537],
        }],
        completeness: EvidenceCompleteness::Complete,
    };
    let invalid = ExternalResult::Failed {
        repair_hint: None,
        physical_evidence: Some(oversized),
        code: "invalid".into(),
        usage: Usage::measured(0, 0, 0),
        retry_after: None,
        provider_diagnostic: None,
    };
    assert!(s.observe_result(&c, &second.id, invalid, 0).await.is_err());
    expect_operations(
        &h,
        [OutcomeException::unsettled(
            "expired-before-send",
            OperationKind::Tool,
            OperationState::Intent,
        )],
    );
}

struct PreparedJob(Arc<PreparedModel>);
impl Tool for PreparedJob {
    fn descriptor(&self) -> ToolDescriptor {
        crate::BusinessTool::new("prepared-job").descriptor()
    }
    fn requires_recovery_preparation(&self) -> bool {
        true
    }
    async fn prepare_recovery(
        &self,
        c: &PreparationContext,
        input: &Value,
    ) -> Result<Option<RecoveryProof>> {
        self.0.prepare_recovery(c, input).await
    }
    async fn invoke(&self, c: &ToolContext, _: Value) -> Result<ExternalResult> {
        self.0
            .seen
            .lock()
            .unwrap()
            .push(c.recovery_proof.clone().unwrap());
        Ok(crate::ambiguous_fixture())
    }
    async fn lookup(&self, c: &ToolContext, _: Value) -> Result<Lookup> {
        self.0
            .lookup(
                c,
                PreparedModelRequest::text(ModelRequest {
                    attachments: vec![],
                    model: "fake".into(),
                    messages: vec![],
                    tools: vec![],
                    max_output: 1,
                    metadata: Value::Null,
                    images: vec![],
                })?,
            )
            .await
    }
}
pub async fn job_preparation<S: ControlStore>(s: Arc<S>) {
    use runtrell::assembly::RegisteredTool;
    let account = s
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "prepared-job", account.clone(), "job"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let state = Arc::new(PreparedModel {
        fail: AtomicBool::new(true),
        prepared: AtomicUsize::new(0),
        expires: AtomicU64::new(50),
        found: AtomicBool::new(false),
        unsent: AtomicBool::new(false),
        seen: Mutex::new(vec![]),
        generation: Mutex::new("epoch-a".into()),
    });
    let tool = RegisteredTool::new(PreparedJob(state.clone()));
    let rt = Runtime {
        store: s.clone(),
        model: crate::FakeModel::scripted(vec![]),
        tools: vec![tool.clone()],
        policy: crate::FakePolicy::default(),
        clock: crate::TestClock::default(),
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    let mut d = DispatchRequest::new(
        "job",
        OperationKind::Tool,
        "prepared-job",
        json!({}),
        Amount::new(0, 10),
    );
    d.scope = Some(runtrell::file_tools::catalog_digest(&tool.descriptor()));
    macro_rules! dispatch {
        () => {
            rt.dispatch(
                &c,
                d.clone(),
                "prepared-job",
                |ctx| {
                    let tool = &tool;
                    async move { tool.invoke(&ctx, json!({})).await }
                },
                |ctx| {
                    let tool = &tool;
                    async move { tool.lookup(&ctx, json!({})).await }
                },
            )
            .await
        };
    }
    assert_eq!(dispatch!(), Err(Error::Storage));
    assert!(s.list_operations(&h).await.unwrap().is_empty());
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    state.fail.store(false, Ordering::SeqCst);
    assert_eq!(dispatch!(), Ok(crate::ambiguous_fixture()));
    let original = s.operation(&h, "job").await.unwrap().unwrap();
    state.fail.store(true, Ordering::SeqCst);
    assert_eq!(dispatch!(), Err(Error::UsageUnknown));
    assert_eq!(state.prepared.load(Ordering::SeqCst), 2);
    assert_eq!(
        s.operation(&h, "job").await.unwrap().unwrap().request,
        original.request
    );
    assert_eq!(
        s.account(&account).await.unwrap().reserved,
        Amount::new(0, 10)
    );
    state.unsent.store(true, Ordering::SeqCst);
    assert_eq!(dispatch!(), Ok(crate::ambiguous_fixture()));
    assert_eq!(state.prepared.load(Ordering::SeqCst), 2);
    let replayed = s.operation(&h, "job").await.unwrap().unwrap();
    assert_eq!(replayed.request, original.request);
    assert_eq!(replayed.send_count, 2);
    state.unsent.store(false, Ordering::SeqCst);
    state.found.store(true, Ordering::SeqCst);
    assert!(matches!(
        dispatch!().unwrap(),
        ExternalResult::Failed { .. }
    ));
    assert_eq!(s.account(&account).await.unwrap().used, Amount::new(0, 2));
    assert_eq!(state.seen.lock().unwrap().len(), 2);
}

/// A cancelled initial compaction intent holds no provider work to reconcile.
pub async fn cancel_unsent_compaction<S: ControlStore>(store: Arc<S>, reopened: Arc<S>) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    let reserve = Amount::new(1200, 2400);
    let parent = store.create_account("t", reserve, None).await.unwrap();
    let account = store
        .create_account("t", reserve, Some(parent.clone()))
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "cancel-compaction",
            account.clone(),
            "finish work",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "original", 0, 10).await.unwrap();
    let attempt = store
        .begin(
            &claim,
            DispatchRequest::new(
                "summary",
                OperationKind::Compaction,
                "fake",
                Value::Null,
                reserve,
            ),
            0,
        )
        .await
        .unwrap();
    store.cancel(&run, "owner requested").await.unwrap();
    assert_eq!(
        store.mark_sent(&claim, &attempt.id, 1).await,
        Err(Error::Closed)
    );
    let claim = reopened.claim(&run, "successor", 11, 10).await.unwrap();
    let clock = TestClock::default();
    clock.set(11);
    let runtime = Runtime {
        store: reopened.clone(),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock,
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    for _ in 0..2 {
        let record = runtime.drive(&claim).await.unwrap();
        assert!(matches!(
            record.state,
            RunState::Terminal(Terminal::Cancelled(_))
        ));
        assert_eq!(
            (record.stop, record.cleanup, record.settlement),
            (
                Progress::NotRequired,
                Progress::NotRequired,
                Progress::Confirmed
            )
        );
    }
    let op = reopened.list_operations(&run).await.unwrap().remove(0);
    assert!(op.settled && !op.unknown_usage);
    assert_eq!((op.send_count, op.send_generation), (0, None));
    assert!(
        matches!(op.result, Some(ExternalResult::Failed {code, usage, ..})
        if code == "CANCELLED_BEFORE_SEND" && usage.amount() == Ok(Amount::default()))
    );
    for id in [account, parent] {
        let ledger = reopened.account(&id).await.unwrap();
        assert_eq!(
            (ledger.reserved, ledger.used, ledger.unknown),
            (Amount::default(), Amount::default(), 0)
        );
    }
}

pub async fn tool_lookup_preserves_the_observed_boundary<S: ControlStore>(store: Arc<S>) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };

    for (label, boundary, reason) in [
        (
            "commit",
            OperationBoundary::CommitReplyLost,
            AmbiguityReason::ReceiptCommitUnconfirmed,
        ),
        (
            "receipt",
            OperationBoundary::ReceiptUnverified,
            AmbiguityReason::ResponseIdentityUnverified,
        ),
        (
            "takeover",
            OperationBoundary::DispatchInterrupted,
            AmbiguityReason::InvocationInterrupted,
        ),
    ] {
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new("t", label, account.clone(), "judge"))
            .await
            .unwrap();
        let old = store.claim(&run, "old", 0, 10).await.unwrap();
        let request = DispatchRequest::new(
            "write",
            OperationKind::Tool,
            "job",
            json!({}),
            Amount::new(10, 10),
        );
        let clock = TestClock::default();
        let rt = Runtime {
            store: store.clone(),
            model: FakeModel::default(),
            tools: Vec::<BusinessTool>::new(),
            policy: FakePolicy::default(),
            clock: clock.clone(),
            validator: Arc::new(DecisionValidator::default()),
            finalizer: Arc::new(DecisionFinalizer),
        };
        if boundary == OperationBoundary::CommitReplyLost {
            let result = rt
                .dispatch(
                    &old,
                    request.clone(),
                    "execute",
                    |ctx| async move {
                        Ok(ExternalResult::operation_unknown(
                            ctx.operation,
                            ctx.attempt,
                            boundary,
                        ))
                    },
                    |_| async { panic!("new operation should invoke") },
                )
                .await
                .unwrap();
            assert_eq!(result.ambiguity().unwrap().reason(), reason);
        } else {
            let op = store.begin(&old, request.clone(), 0).await.unwrap();
            store.mark_sent(&old, &op.id, 0).await.unwrap();
            let unrelated = ExternalResult::operation_unknown(
                op.id.clone(),
                op.request.attempt + 1,
                OperationBoundary::ReceiptUnverified,
            );
            assert_eq!(
                store.record(&old, &op.id, unrelated.clone(), 0).await,
                Err(Error::Conflict)
            );
            assert_eq!(
                rt.dispatch(
                    &old,
                    request.clone(),
                    "execute",
                    |_| async { panic!("unresolved tool must not be invoked again") },
                    |_| async { Ok(Lookup::Found(unrelated)) },
                )
                .await,
                Err(Error::Pending("external reconciliation".into()))
            );
            assert_eq!(
                rt.dispatch(
                    &old,
                    request.clone(),
                    "execute",
                    |_| async { panic!("failed lookup must not cause a resend") },
                    |_| async { Ok(Lookup::Unavailable(LookupFailure::Transport)) },
                )
                .await,
                Err(Error::Pending("external reconciliation".into())),
            );
            assert!(
                store
                    .operation(&run, "write")
                    .await
                    .unwrap()
                    .unwrap()
                    .result
                    .is_none()
            );
        }
        let op = store.operation(&run, "write").await.unwrap().unwrap();
        let expected =
            ExternalResult::operation_unknown(op.id.clone(), op.request.attempt, boundary);
        let claim = store.claim(&run, "successor", 11, 100).await.unwrap();
        clock.set(11);
        let observed = expected.clone();
        let result = rt
            .dispatch(
                &claim,
                request.clone(),
                "execute",
                |_| async { panic!("unresolved tool must not be invoked again") },
                |ctx| async move {
                    assert_eq!(ctx.operation, op.id);
                    assert_eq!(ctx.attempt, op.request.attempt);
                    Ok(if boundary == OperationBoundary::ReceiptUnverified {
                        Lookup::Found(observed)
                    } else {
                        Lookup::Unavailable(LookupFailure::Transport)
                    })
                },
            )
            .await
            .unwrap();
        assert_eq!(result, expected);
        let result = rt
            .dispatch(
                &claim,
                request.clone(),
                "execute",
                |_| async { panic!("unresolved tool must not be invoked again") },
                |_| async { Ok(Lookup::Unavailable(LookupFailure::Transport)) },
            )
            .await
            .unwrap();
        assert_eq!(result, expected);
        let saved = store.operation(&run, "write").await.unwrap().unwrap();
        assert_eq!(saved.result, Some(expected));
        assert_eq!(saved.send_count, 1);
        assert_eq!(saved.lookup_failure, Some(LookupFailure::Transport));
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::new(10, 10)
        );

        if boundary == OperationBoundary::DispatchInterrupted {
            let receipt = ExternalResult::operation_unknown(
                saved.id.clone(),
                saved.request.attempt,
                OperationBoundary::ReceiptUnverified,
            );
            assert_eq!(
                rt.dispatch(
                    &claim,
                    request.clone(),
                    "execute",
                    |_| async { panic!("reconciliation must not invoke") },
                    |_| async { Ok(Lookup::Found(receipt.clone())) },
                )
                .await
                .unwrap(),
                receipt,
            );
            let saved = store.operation(&run, "write").await.unwrap().unwrap();
            assert_eq!(saved.result, Some(receipt.clone()));
            assert_eq!(saved.unsettled_result, Some(receipt));
        }

        if boundary == OperationBoundary::ReceiptUnverified {
            let rejected_without_usage = ExternalResult::Failed {
                physical_evidence: None,
                code: "REJECTED".into(),
                usage: Usage::default(),
                retry_after: None,
                repair_hint: None,
                provider_diagnostic: None,
            };
            assert_eq!(
                store
                    .record(&claim, &saved.id, rejected_without_usage.clone(), 11)
                    .await,
                Err(Error::UsageUnknown),
            );
            let ambiguity = ExternalResult::operation_unknown(
                saved.id.clone(),
                saved.request.attempt,
                OperationBoundary::ReceiptUnverified,
            );
            assert_eq!(
                store.record(&claim, &saved.id, ambiguity, 11).await,
                Err(Error::Conflict)
            );
            let current = store.operation(&run, "write").await.unwrap().unwrap();
            assert_eq!(current.result, Some(rejected_without_usage));
        }

        let confirmed = ExternalResult::Failed {
            physical_evidence: None,
            code: "REJECTED".into(),
            usage: Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
            retry_after: None,
            repair_hint: None,
            provider_diagnostic: None,
        };
        assert_eq!(
            rt.dispatch(
                &claim,
                request,
                "execute",
                |_| async { panic!("reconciliation must not invoke") },
                |_| async { Ok(Lookup::Found(confirmed.clone())) },
            )
            .await
            .unwrap(),
            confirmed
        );
        assert_eq!(
            store.account(&account).await.unwrap().reserved,
            Amount::default()
        );
    }
}

pub async fn boundary_then_tool_acceptance<S: ControlStore>(store: Arc<S>) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "boundary-first", account, "judge"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let mut request = DispatchRequest::new(
        "write",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(10, 10),
    );
    request.scope = Some("stable".into());
    request.recovery_until = Some(500);
    let boundary = runtime
        .dispatch(
            &claim,
            request.clone(),
            "execute",
            |ctx| async move {
                Ok(ExternalResult::operation_unknown(
                    ctx.operation,
                    ctx.attempt,
                    OperationBoundary::CommitReplyLost,
                ))
            },
            |_| async { panic!("fresh operation should invoke") },
        )
        .await
        .unwrap();
    let result = runtime
        .dispatch(
            &claim,
            request.clone(),
            "execute",
            |_| async { panic!("reconciliation must not invoke") },
            |_| async {
                Ok(Lookup::Found(ExternalResult::Accepted {
                    external_id: "job-1".into(),
                }))
            },
        )
        .await
        .unwrap();
    assert_eq!(result, boundary);
    let saved = store.operation(&run, "write").await.unwrap().unwrap();
    assert_eq!(saved.accepted_external_id.as_deref(), Some("job-1"));
    assert_eq!(saved.result.as_ref(), Some(&boundary));
    assert_eq!(saved.unsettled_result.as_ref(), Some(&boundary));
    assert_eq!(
        store.get(&run).await.unwrap().delivery,
        Delivery::Accepted("job-1".into())
    );
    assert_eq!(
        store.proven_unsent(&claim, &saved.id, "stable", 1).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request,
                "execute",
                |_| async { panic!("an accepted operation must not be resent") },
                |_| async {
                    Ok(Lookup::NotFound {
                        scope: "stable".into(),
                    })
                },
            )
            .await
            .unwrap(),
        boundary
    );
    assert_eq!(
        store
            .operation(&run, "write")
            .await
            .unwrap()
            .unwrap()
            .send_count,
        1
    );
}

pub async fn accepted_tool_boundary_evidence<S: ControlStore>(store: Arc<S>) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "accepted", account, "judge"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock: TestClock::default(),
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let request = DispatchRequest::new(
        "write",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(10, 10),
    );
    let accepted = ExternalResult::Accepted {
        external_id: "job-1".into(),
    };
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request.clone(),
                "execute",
                |_| {
                    let accepted = accepted.clone();
                    async move { Ok(accepted) }
                },
                |_| async { panic!("fresh operation should invoke") },
            )
            .await
            .unwrap(),
        accepted
    );
    let result = runtime
        .dispatch(
            &claim,
            request,
            "execute",
            |_| async { panic!("must use original operation") },
            |ctx| async move {
                Ok(Lookup::Found(ExternalResult::operation_unknown(
                    ctx.operation,
                    ctx.attempt,
                    OperationBoundary::ReceiptUnverified,
                )))
            },
        )
        .await
        .unwrap();
    let saved = store.operation(&run, "write").await.unwrap().unwrap();
    let expected = ExternalResult::operation_unknown(
        saved.id.clone(),
        saved.request.attempt,
        OperationBoundary::ReceiptUnverified,
    );
    assert_eq!(result, expected);
    assert_eq!(saved.accepted_external_id.as_deref(), Some("job-1"));
    assert_eq!(saved.result, Some(expected.clone()));
    assert_eq!(saved.unsettled_result, Some(expected));
    assert_eq!(
        store.get(&run).await.unwrap().delivery,
        Delivery::Accepted("job-1".into())
    );
}

pub async fn stale_lookup_preserves_stronger_boundary<S: ControlStore>(store: Arc<S>) {
    stale_lookup_preserves_saved_result(
        store,
        |operation| {
            let weaker = ExternalResult::operation_unknown(
                operation.id.clone(),
                operation.request.attempt,
                OperationBoundary::CommitReplyLost,
            );
            let stronger = ExternalResult::operation_unknown(
                operation.id.clone(),
                operation.request.attempt,
                OperationBoundary::ReceiptUnverified,
            );
            (weaker, stronger)
        },
        Ok(()),
    )
    .await;
}

pub async fn stale_lookup_preserves_failed<S: ControlStore>(store: Arc<S>) {
    stale_lookup_preserves_saved_result(
        store,
        |_| {
            let weaker = ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage: Usage::measured(1, 1, 2),
                external_id: None,
            };
            let stronger = ExternalResult::Failed {
                physical_evidence: None,
                code: "REJECTED".into(),
                usage: Usage::default(),
                retry_after: None,
                repair_hint: None,
                provider_diagnostic: None,
            };
            (weaker, stronger)
        },
        Err(Error::UsageUnknown),
    )
    .await;
}

async fn stale_lookup_preserves_saved_result<S: ControlStore>(
    store: Arc<S>,
    results: impl FnOnce(&Operation) -> (ExternalResult, ExternalResult),
    expected_write: Result<()>,
) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "race", account, "judge"))
        .await
        .unwrap();
    let old = store.claim(&run, "old", 0, 10).await.unwrap();
    let request = DispatchRequest::new(
        "write",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(10, 10),
    );
    let operation = store.begin(&old, request.clone(), 0).await.unwrap();
    store.mark_sent(&old, &operation.id, 0).await.unwrap();
    let claim = store.claim(&run, "successor", 11, 100).await.unwrap();
    let clock = TestClock::default();
    clock.set(11);
    let runtime = Runtime {
        store: store.clone(),
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock,
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let (weaker, stronger) = results(&operation);
    let got = runtime
        .dispatch(
            &claim,
            request,
            "execute",
            |_| async { panic!("must use original operation") },
            |_| {
                let store = store.clone();
                let claim = claim.clone();
                let operation = operation.id.clone();
                let weaker = weaker.clone();
                let stronger = stronger.clone();
                let expected_write = expected_write.clone();
                async move {
                    assert_eq!(
                        store.record(&claim, &operation, stronger, 11).await,
                        expected_write,
                    );
                    Ok(Lookup::Found(weaker))
                }
            },
        )
        .await
        .unwrap();
    assert_eq!(got, stronger);
    let saved = store.operation(&run, "write").await.unwrap().unwrap();
    assert_eq!(saved.result, Some(stronger.clone()));
    assert_eq!(saved.unsettled_result, Some(stronger));
}

pub async fn observation_preserves_stronger_boundary<S: ControlStore>(store: Arc<S>) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "observe", account, "judge"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let request = DispatchRequest::new(
        "write",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(10, 10),
    );
    let operation = store.begin(&claim, request.clone(), 0).await.unwrap();
    store.mark_sent(&claim, &operation.id, 0).await.unwrap();
    let weaker = ExternalResult::operation_unknown(
        operation.id.clone(),
        operation.request.attempt,
        OperationBoundary::CommitReplyLost,
    );
    let stronger = ExternalResult::operation_unknown(
        operation.id.clone(),
        operation.request.attempt,
        OperationBoundary::ReceiptUnverified,
    );
    store
        .record(&claim, &operation.id, weaker.clone(), 0)
        .await
        .unwrap();
    store
        .observe_result(&claim, &operation.id, stronger.clone(), 0)
        .await
        .unwrap();
    store
        .observe_result(&claim, &operation.id, weaker, 0)
        .await
        .unwrap();
    let saved = store.operation(&run, "write").await.unwrap().unwrap();
    assert_eq!(saved.unsettled_result, Some(stronger.clone()));
    let runtime = Runtime {
        store,
        model: crate::FakeModel::default(),
        tools: Vec::<crate::BusinessTool>::new(),
        policy: crate::FakePolicy::default(),
        clock: crate::TestClock::default(),
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    assert_eq!(
        runtime
            .dispatch(
                &claim,
                request,
                "execute",
                |_| async { panic!("must use original operation") },
                |_| async { Ok(Lookup::Unavailable(LookupFailure::Transport)) },
            )
            .await
            .unwrap(),
        stronger,
    );
}

/// A later observation replaces the retained one even when they differ only in
/// how a JSON number is written.
pub async fn observation_keeps_number_representation(store: &impl ControlStore) {
    let account = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "observe-number", account, "judge"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let request = DispatchRequest::new(
        "read",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(10, 10),
    );
    let operation = store.begin(&claim, request, 0).await.unwrap();
    store.mark_sent(&claim, &operation.id, 0).await.unwrap();
    for output in [json!(1), json!(1.0)] {
        let result = ExternalResult::Applied {
            output,
            usage: Usage {
                model: "model".into(),
                input: Some(5),
                ..Usage::default()
            },
            external_id: None,
            physical_evidence: None,
        };
        store
            .observe_result(&claim, &operation.id, result.clone(), 0)
            .await
            .unwrap();
        let saved = store.operation(&run, "read").await.unwrap().unwrap();
        assert_eq!(saved.unsettled_result, Some(result));
    }
}
