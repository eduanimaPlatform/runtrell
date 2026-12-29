// SPDX-License-Identifier: Apache-2.0
//! Adapter-independent budget guarantees and selectable policy contracts.
use crate::{BusinessTool, DecisionValidator, FakeModel, FakePolicy, SendBody, TestClock};
use runtrell::test_outcomes::{OutcomeException, expect_operations};
use runtrell::*;
use serde_json::json;
use std::sync::Arc;

pub async fn policies<S: ControlStore>(s: &S) {
    let policy = AccountPolicy {
        tokens: false,
        continue_with_unknown: true,
        finalize_after_stop: true,
        warning_percentages: vec![25, 75],
        quantity_limits: [("jobs".into(), 2)].into(),
        ..AccountPolicy::default()
    };
    let a = s
        .create_account_with_policy("t", Amount::new(0, 100), None, policy)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "policies", a.clone(), "judge");
    spec.budget = ReservationPolicy::EndRun;
    let h = s.start(spec).await.unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let mut req = DispatchRequest::new(
        "unknown",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(0, 60),
    );
    req.quantities.insert("jobs".into(), 1);
    let op = s.begin(&c, req, 0).await.unwrap();
    s.record(&c, &op.id, crate::ambiguous_fixture(), 0)
        .await
        .unwrap();
    let run = s.get(&h).await.unwrap();
    let value = json!({"decision":"done"});
    let receipt = crate::DecisionValidator::default()
        .validate(&run, &value)
        .unwrap();
    let completion = crate::DecisionFinalizer
        .finalize(&run, value, receipt)
        .unwrap();
    assert_eq!(
        s.finalize(&c, completion, 0).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(s.remaining(&c, 0).await.unwrap(), Amount::new(u64::MAX, 40));
    let mut next = DispatchRequest::new(
        "next",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(0, 40),
    );
    next.quantities.insert("jobs".into(), 1);
    let second = s.begin(&c, next, 0).await.unwrap();
    let mut usage = Usage::measured(0, 0, 30);
    usage.quantities.insert("jobs".into(), 1);
    let result = ExternalResult::Applied {
        physical_evidence: None,
        output: json!({}),
        usage,
        external_id: None,
    };
    s.record(&c, &second.id, result.clone(), 0).await.unwrap();
    s.record(&c, &second.id, result, 0).await.unwrap();
    assert_eq!(s.account(&a).await.unwrap().used, Amount::new(0, 30));
    assert_eq!(s.warnings(&c, 0).await.unwrap()[0].cost_percent, Some(25));
    assert!(s.warnings(&c, 0).await.unwrap().is_empty());
    let third = DispatchRequest::new(
        "denied",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(0, 11),
    );
    assert_eq!(s.begin(&c, third, 0).await, Err(Error::ReservationDenied));
    assert!(!s.account(&a).await.unwrap().exhausted);
    assert_eq!(s.account(&a).await.unwrap().reserved, Amount::new(0, 60));
    expect_operations(
        &h,
        [OutcomeException::unresolved(
            "unknown",
            OperationKind::Tool,
            AmbiguityReason::InvocationInterrupted,
        )],
    );
}

pub fn image_price() {
    let p = Price {
        model: "m".into(),
        input: 1,
        cached: 2,
        image_input: 3,
        cached_image_input: 5,
        output: 5,
        image_output: 6,
        reasoning: 7,
    };
    let mut u = Usage::measured(10, 10, 1);
    u.cached = Some(6);
    u.image_input = Some(7);
    u.cached_image_input = Some(4);
    u.image_output = Some(2);
    u.reasoning = Some(3);
    // Reasoning and image output both carry their own rate and their overlap is
    // unreported, so the attempt cannot be priced.
    assert_eq!(p.cost(&u), Err(Error::UsageUnknown));
    u.reasoning = Some(0);
    assert_eq!(p.cost(&u), Ok(1)); // round once across all disjoint lines
    u.cached_image_input = Some(2);
    assert!(matches!(p.cost(&u), Err(Error::Invalid(_))));
    u.cached_image_input = None;
    assert_eq!(p.cost(&u), Err(Error::UsageUnknown));
    assert_eq!(
        p.cost(&Usage::measured(10, 10, 0)),
        Err(Error::UsageUnknown)
    );
    // Equal rates require only measured totals; a known crossing still validates.
    let uniform = Price {
        model: "m".into(),
        input: 1,
        cached: 1,
        image_input: 1,
        cached_image_input: 1,
        output: 1,
        reasoning: 1,
        image_output: 1,
    };
    let mut crossing_only = Usage::measured(10, 10, 1);
    crossing_only.cached_image_input = Some(4);
    assert_eq!(uniform.cost(&crossing_only), Ok(1));
    let physical = ModelLimits {
        model: "m".into(),
        context: 100,
        max_output: 10,
        min_max_output_tokens: 3,
        price: Some(uniform),
        timeout: 1,
    };
    assert_eq!(physical.cap(1, Amount::new(100, 1)).unwrap().0, 10); // no premature input rounding
    assert_eq!(
        physical.cap(1, Amount::new(3, 1)),
        Err(Error::ReservationDenied)
    );
    assert_eq!(Usage::default().amount(), Err(Error::UsageUnknown));
    assert_eq!(Usage::measured(0, 0, 0).amount(), Ok(Amount::default()));
    assert_eq!(Usage::measured(0, 0, 7).amount(), Ok(Amount::new(0, 7)));
}

pub async fn settlement_and_finalization<S: ControlStore>(s: &S) {
    for allow in [false, true] {
        let a = s
            .create_account_with_policy(
                "t",
                Amount::new(10, 10),
                None,
                AccountPolicy {
                    finalize_after_stop: allow,
                    ..AccountPolicy::default()
                },
            )
            .await
            .unwrap();
        let h = s
            .start(RunSpec::new(
                "t",
                &format!("finalize-{allow}"),
                a.clone(),
                "judge",
            ))
            .await
            .unwrap();
        let c = s.claim(&h, "w", 0, 100).await.unwrap();
        let op = s
            .begin(
                &c,
                DispatchRequest::new(
                    "last",
                    OperationKind::Tool,
                    "job",
                    json!({}),
                    Amount::new(10, 10),
                ),
                0,
            )
            .await
            .unwrap();
        s.record(
            &c,
            &op.id,
            ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage: Usage::measured(10, 0, 10),
                external_id: None,
            },
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            s.finalization_allowed(&c, 0).await,
            if allow {
                Ok(())
            } else {
                Err(Error::BudgetAtLimit)
            }
        );
        let run = s.get(&h).await.unwrap();
        let value = json!({"decision":"done"});
        let receipt = crate::DecisionValidator::default()
            .validate(&run, &value)
            .unwrap();
        let completion = crate::DecisionFinalizer
            .finalize(&run, value, receipt)
            .unwrap();
        assert_eq!(
            s.finalize(&c, completion, 0).await,
            if allow {
                Ok(())
            } else {
                Err(Error::BudgetAtLimit)
            }
        );
        assert_eq!(
            s.remaining(&c, 0).await,
            if allow {
                Err(Error::Closed)
            } else {
                Err(Error::BudgetAtLimit)
            }
        );
    }
    let a = s
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "price-unknown", a.clone(), "judge"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let mut req = DispatchRequest::new(
        "price",
        OperationKind::Model,
        "m",
        json!({}),
        Amount::new(20, 10),
    );
    req.price = Some(Price {
        model: "m".into(),
        input: 1,
        cached: 2,
        image_input: 3,
        cached_image_input: 5,
        output: 6,
        reasoning: 7,
        image_output: 8,
    });
    let op = s.begin(&c, req, 0).await.unwrap();
    let mut usage = Usage::measured(10, 10, 1);
    usage.model = "m".into();
    let result = |usage| ExternalResult::Applied {
        physical_evidence: None,
        output: json!({}),
        usage,
        external_id: Some("one-bill".into()),
    };
    let mut unmeasured_cost = Usage::measured(0, 0, 0);
    unmeasured_cost.model = "m".into();
    unmeasured_cost.micro_usd = None;
    assert_eq!(
        s.record(&c, &op.id, result(unmeasured_cost), 0).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(
        s.record(&c, &op.id, result(usage.clone()), 0).await,
        Err(Error::UsageUnknown)
    );
    assert!(!s.operation(&h, "price").await.unwrap().unwrap().settled);
    assert_eq!(s.account(&a).await.unwrap().reserved, Amount::new(20, 10));
    usage.cached = Some(6);
    usage.image_input = Some(7);
    usage.cached_image_input = Some(4);
    usage.reasoning = Some(1);
    usage.image_output = Some(2);
    // Overlap between reasoning and image output is unreported; with both billed
    // at their own rates the attempt cannot be priced and stays reserved.
    assert_eq!(
        s.record(&c, &op.id, result(usage.clone()), 0).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(s.account(&a).await.unwrap().reserved, Amount::new(20, 10));
    usage.reasoning = Some(0);
    s.record(&c, &op.id, result(usage.clone()), 0)
        .await
        .unwrap();
    s.record(&c, &op.id, result(usage), 0).await.unwrap();
    assert_eq!(s.account(&a).await.unwrap().used, Amount::new(20, 1));
    assert_eq!(s.account(&a).await.unwrap().unknown, 0);
    // The logical key remains fixed, but each charged failed attempt is a new bill.
    let request = DispatchRequest::new(
        "retry",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(0, 5),
    );
    let first = s.begin(&c, request.clone(), 0).await.unwrap();
    let failed = ExternalResult::Failed {
        repair_hint: None,
        physical_evidence: None,
        code: "busy".into(),
        usage: Usage::measured(0, 0, 3),
        retry_after: Some(1),
        provider_diagnostic: None,
    };
    s.record(&c, &first.id, failed.clone(), 0).await.unwrap();
    s.record(&c, &first.id, failed.clone(), 0).await.unwrap();
    let second = s
        .begin(
            &c,
            DispatchRequest {
                attempt: 2,
                ..request
            },
            0,
        )
        .await
        .unwrap();
    s.record(&c, &second.id, failed, 0).await.unwrap();
    assert_eq!(s.account(&a).await.unwrap().used, Amount::new(20, 7));
}

pub async fn driver_policies<S: ControlStore>(s: std::sync::Arc<S>) {
    for (i, policy) in [
        ReservationPolicy::EndAccount,
        ReservationPolicy::EndRun,
        ReservationPolicy::Shrink {
            min_output_budget_tokens: 1,
        },
        ReservationPolicy::Shrink {
            min_output_budget_tokens: 6,
        },
        ReservationPolicy::Shrink {
            min_output_budget_tokens: 2,
        },
        ReservationPolicy::Wait { until: 10 },
    ]
    .into_iter()
    .enumerate()
    {
        let a = s
            .create_account("t", Amount::new(10, 10), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", &format!("driver-{i}"), a.clone(), "judge");
        spec.budget = policy.clone();
        let h = s.start(spec).await.unwrap();
        let c = s.claim(&h, "w", 0, 100).await.unwrap();
        let model = crate::FakeModel::scripted(vec![crate::FakeModel::decision(
            json!({"decision":"done"}),
        )]);
        let rt = Runtime {
            store: s.clone(),
            model: model.clone(),
            tools: Vec::<crate::BusinessTool>::new(),
            policy: crate::FakePolicy::default(),
            clock: crate::TestClock::default(),
            validator: std::sync::Arc::new(crate::DecisionValidator::default()),
            finalizer: std::sync::Arc::new(crate::DecisionFinalizer),
        };
        let r = rt.drive(&c).await.unwrap();
        match policy {
            ReservationPolicy::Shrink {
                min_output_budget_tokens: 1 | 2,
            } => {
                assert_eq!(r.state, RunState::Terminal(Terminal::Succeeded));
                assert_eq!(model.requests.lock().unwrap()[0].max_output, 5);
                // Actual output is one token, valid even with a quality floor of two.
                assert_eq!(s.account(&a).await.unwrap().used, Amount::new(4, 4));
            }
            ReservationPolicy::Wait { .. } => {
                assert_eq!(r.state, RunState::Waiting("budget".into()));
                // This suite uses default capacity. Every per-run slot must be
                // available while waiting; idempotent reacquisition of the active
                // key alone would not prove that its original slot was released.
                let mut probes = Vec::new();
                for index in 0..Capacity::default().run[&OperationKind::Run] {
                    let key = format!("probe:{}:{}:{index}", c.run.tenant, c.run.id);
                    s.acquire(SlotRequest {
                        provider_quota_group: None,
                        key: key.clone(),
                        tenant: c.run.tenant.clone(),
                        run: c.run.id.clone(),
                        kind: OperationKind::Run,
                    })
                    .await
                    .unwrap();
                    probes.push(key);
                }
                for key in probes {
                    s.release_slot(&key).await.unwrap();
                }
                assert_eq!(s.account(&a).await.unwrap().reserved, Amount::default());
                assert!(s.list_operations(&h).await.unwrap().is_empty());
                rt.clock.set(10);
                assert!(matches!(
                    rt.drive(&c).await.unwrap().state,
                    RunState::Terminal(Terminal::BudgetReached(_))
                ));
                assert!(model.requests.lock().unwrap().is_empty());
            }
            _ => {
                assert!(matches!(
                    r.state,
                    RunState::Terminal(Terminal::BudgetReached(_))
                ));
                assert!(model.requests.lock().unwrap().is_empty());
            }
        }
        assert_eq!(
            s.account(&a).await.unwrap().exhausted,
            policy == ReservationPolicy::EndAccount
        );
    }
}

pub async fn scheduling<S: ControlStore>(s: &S) {
    for (key, tenant, priority, weight) in [
        ("low", "a", 0, 1),
        ("high1", "a", 10, 1),
        ("high2", "a", 10, 1),
        ("other", "b", -1, 1),
    ] {
        s.enqueue(QueueEntry {
            key: key.into(),
            tenant: tenant.into(),
            scheduling: SchedulingPolicy { priority, weight },
            deadline: 100,
        })
        .await
        .unwrap();
    }
    assert_eq!(s.dequeue(0).await.unwrap().unwrap().key, "high1");
    assert_eq!(s.dequeue(0).await.unwrap().unwrap().key, "other");
    // Tenant rotation remains primary; exhausted priority weight admits oldest low entry.
    assert_eq!(s.dequeue(0).await.unwrap().unwrap().key, "low");
    assert_eq!(s.dequeue(0).await.unwrap().unwrap().key, "high2");
}

pub async fn axes<S: ControlStore>(s: &S) {
    for (i, (tokens, cost)) in [(true, false), (false, true), (false, false)]
        .into_iter()
        .enumerate()
    {
        let a = s
            .create_account_with_policy(
                "t",
                Amount::new(10, 10),
                None,
                AccountPolicy {
                    tokens,
                    cost,
                    warning_percentages: vec![],
                    ..AccountPolicy::default()
                },
            )
            .await
            .unwrap();
        let h = s
            .start(RunSpec::new("t", &format!("axes-{i}"), a.clone(), "judge"))
            .await
            .unwrap();
        let c = s.claim(&h, "w", 0, 100).await.unwrap();
        let reserve = Amount::new(if tokens { 5 } else { 20 }, if cost { 5 } else { 20 });
        let op = s
            .begin(
                &c,
                DispatchRequest::new("one", OperationKind::Tool, "job", json!({}), reserve),
                0,
            )
            .await
            .unwrap();
        s.record(
            &c,
            &op.id,
            ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage: Usage::measured(reserve.tokens, 0, reserve.micro_usd),
                external_id: None,
            },
            0,
        )
        .await
        .unwrap();
        assert_eq!(
            s.remaining(&c, 0).await.unwrap(),
            Amount::new(
                if tokens { 5 } else { u64::MAX },
                if cost { 5 } else { u64::MAX }
            )
        );
        assert!(s.warnings(&c, 0).await.unwrap().is_empty());
    }
    let parent = s
        .create_account_with_policy(
            "*",
            Amount::new(0, 0),
            None,
            AccountPolicy {
                tokens: false,
                cost: false,
                quantity_limits: [("jobs".into(), 1)].into(),
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let a = s
        .create_account("t", Amount::new(100, 100), Some(parent.clone()))
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "quantity-parent", a.clone(), "judge"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let mut req = DispatchRequest::new(
        "quantity",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::default(),
    );
    req.quantities.insert("jobs".into(), 2);
    assert_eq!(
        s.begin(&c, req.clone(), 0).await,
        Err(Error::ReservationDenied)
    );
    assert_eq!(
        s.account(&parent)
            .await
            .unwrap()
            .quantity_reserved
            .get("jobs"),
        None
    );
    // Use a fresh request account because the default denial policy stops the first.
    let a = s
        .create_account("t", Amount::new(100, 100), Some(parent.clone()))
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "quantity-success", a, "judge"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    req.quantities.insert("jobs".into(), 1);
    let op = s.begin(&c, req, 0).await.unwrap();
    let incomplete = ExternalResult::Applied {
        physical_evidence: None,
        output: json!({}),
        usage: Usage::measured(0, 0, 0),
        external_id: None,
    };
    assert_eq!(
        s.record(&c, &op.id, incomplete, 0).await,
        Err(Error::UsageUnknown)
    );
    assert_eq!(
        s.account(&parent).await.unwrap().quantity_reserved["jobs"],
        1
    );
    let mut usage = Usage::measured(0, 0, 0);
    usage.quantities.insert("jobs".into(), 1);
    s.record(
        &c,
        &op.id,
        ExternalResult::Applied {
            physical_evidence: None,
            output: json!({}),
            usage,
            external_id: None,
        },
        0,
    )
    .await
    .unwrap();
    assert_eq!(s.account(&parent).await.unwrap().quantity_used["jobs"], 1);
}

struct QuantityJob;
impl Tool for QuantityJob {
    fn descriptor(&self) -> ToolDescriptor {
        let mut d = crate::BusinessTool::new("quantity_job").descriptor();
        d.reserve = Amount::new(0, 7);
        d.quantities.insert("jobs".into(), 1);
        d
    }
    async fn invoke(&self, _: &ToolContext, _: serde_json::Value) -> Result<ExternalResult> {
        let mut usage = Usage::measured(0, 0, 7);
        usage.quantities.insert("jobs".into(), 1);
        Ok(ExternalResult::Applied {
            physical_evidence: None,
            output: json!({}),
            usage,
            external_id: None,
        })
    }
    async fn lookup(&self, _: &ToolContext, _: serde_json::Value) -> Result<Lookup> {
        Ok(Lookup::Unknown)
    }
}

pub async fn quantity_tool<S: ControlStore>(s: std::sync::Arc<S>) {
    let a = s
        .create_account_with_policy(
            "t",
            Amount::new(0, 100),
            None,
            AccountPolicy {
                tokens: false,
                quantity_limits: [("jobs".into(), 2)].into(),
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let h = s
        .start(RunSpec::new("t", "quantity-tool", a.clone(), "judge"))
        .await
        .unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let rt = Runtime {
        store: s.clone(),
        model: crate::FakeModel::scripted(vec![
            crate::FakeModel::calls(vec![ToolCall {
                id: "job".into(),
                name: "quantity_job".into(),
                arguments: json!({}),
            }]),
            crate::FakeModel::decision(json!({"decision":"done"})),
        ]),
        tools: vec![QuantityJob],
        policy: crate::FakePolicy::default(),
        clock: crate::TestClock::default(),
        validator: std::sync::Arc::new(crate::DecisionValidator::default()),
        finalizer: std::sync::Arc::new(crate::DecisionFinalizer),
    };
    assert_eq!(
        rt.drive(&c).await.unwrap().state,
        RunState::Terminal(Terminal::Succeeded)
    );
    let balance = s.account(&a).await.unwrap();
    assert_eq!(balance.used, Amount::new(8, 15));
    assert_eq!(balance.quantity_used["jobs"], 1);
    assert_eq!(balance.quantity_reserved["jobs"], 0);
    let op = s.operation(&h, "tool:1:job").await.unwrap().unwrap();
    assert_eq!(op.request.quantities["jobs"], 1);
}

/// A second Run reserves during selection, before the locked model quote.
pub async fn model_quote_race<S: ControlStore + 'static>(s: std::sync::Arc<S>) {
    use std::sync::Arc;
    struct RacePolicy<S> {
        store: Arc<S>,
        other: Claim,
    }
    impl<S: ControlStore + 'static> Policy for RacePolicy<S> {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn shared_budget_accounts(
            &self,
            _: &RunRecord,
            _: &DispatchRequest,
            _: u64,
        ) -> Result<SharedBudgetSelection> {
            self.store
                .begin(
                    &self.other,
                    DispatchRequest::new(
                        "racer",
                        OperationKind::Tool,
                        "job",
                        json!({}),
                        Amount::new(90, 90),
                    ),
                    0,
                )
                .await?;
            Ok(SharedBudgetSelection::default())
        }
    }
    let a = s
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "quote-race", a.clone(), "judge");
    spec.budget = ReservationPolicy::Shrink {
        min_output_budget_tokens: 1,
    };
    let h = s.start(spec).await.unwrap();
    let c = s.claim(&h, "w", 0, 100).await.unwrap();
    let other = s
        .start(RunSpec::new("t", "quote-racer", a, "judge"))
        .await
        .unwrap();
    let other = s.claim(&other, "other", 0, 100).await.unwrap();
    let inner =
        crate::FakeModel::scripted(vec![crate::FakeModel::decision(json!({"decision":"done"}))]);
    let rt = Runtime {
        store: s.clone(),
        model: inner.clone(),
        tools: Vec::<crate::BusinessTool>::new(),
        policy: RacePolicy {
            store: s.clone(),
            other,
        },
        clock: crate::TestClock::default(),
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    let done = rt.drive(&c).await.unwrap();
    assert_eq!(done.state, RunState::Terminal(Terminal::Succeeded));
    assert_eq!(inner.requests.lock().unwrap().len(), 1);
    assert!(
        s.operation(&rt.policy.other.run, "racer")
            .await
            .unwrap()
            .is_some()
    );
    let ops = s.list_operations(&h).await.unwrap();
    for request in inner.requests.lock().unwrap().iter() {
        let op = ops
            .iter()
            .find(|op| op.request.kind == OperationKind::Model)
            .unwrap();
        assert_eq!(
            op.request.reserve,
            rt.model.limits().estimate(5, request.max_output).unwrap(),
            "sent cap and admitted reservation must have the same quote"
        );
    }
    assert_eq!(ops[0].request.reserve, Amount::new(10, 10));
    expect_operations(
        &rt.policy.other.run,
        [OutcomeException::unsettled(
            "racer",
            OperationKind::Tool,
            OperationState::Intent,
        )],
    );
}

/// Two distinct Runs race for the same set of shared accounts.
pub async fn shared_budget_race<S: ControlStore + 'static>(store: std::sync::Arc<S>) {
    use std::sync::Arc;

    let reserve = Amount::new(7, 7);
    for (axis, limit, jobs) in [
        ("tokens", Amount::new(10, 100), 100),
        ("cost", Amount::new(100, 10), 100),
        ("quantity", Amount::new(100, 100), 1),
    ] {
        let total = store
            .create_account("*", Amount::new(100, 100), None)
            .await
            .unwrap();
        let common = store
            .create_account_with_policy(
                "t",
                limit,
                Some(total.clone()),
                AccountPolicy {
                    quantity_limits: [("jobs".into(), jobs)].into(),
                    ..AccountPolicy::default()
                },
            )
            .await
            .unwrap();
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let mut contenders = Vec::new();
        for side in ["left", "right"] {
            let own = store
                .create_account("t", Amount::new(100, 100), None)
                .await
                .unwrap();
            let run = store
                .start(RunSpec::new(
                    "t",
                    &format!("{axis}-{side}"),
                    own.clone(),
                    "judge",
                ))
                .await
                .unwrap();
            let claim = store.claim(&run, side, 0, 100).await.unwrap();
            let mut request =
                DispatchRequest::new("race", OperationKind::Model, "fake", json!({}), reserve);
            request.quantities.insert("jobs".into(), 1);
            request.shared_budget_accounts = if side == "left" {
                vec![common.clone(), total.clone(), common.clone()]
            } else {
                vec![total.clone(), common.clone()]
            };
            let store = Arc::clone(&store);
            let start = Arc::clone(&start);
            let task = tokio::spawn(async move {
                start.wait().await;
                let result = store.begin(&claim, request, 0).await;
                (claim, result)
            });
            contenders.push((own, run, task));
        }
        let mut winner = None;
        for (own, run, task) in contenders {
            let (claim, result) = task.await.unwrap();
            let balance = store.account(&own).await.unwrap();
            match result {
                Ok(op) => {
                    assert!(winner.replace((claim, run, op)).is_none());
                    assert_eq!(balance.reserved, reserve);
                }
                Err(Error::ReservationDenied) => {
                    assert_eq!(balance.reserved, Amount::default());
                    assert!(store.list_operations(&run).await.unwrap().is_empty());
                }
                Err(error) => panic!("unexpected reservation error: {error:?}"),
            }
        }
        assert_eq!(store.account(&total).await.unwrap().reserved, reserve);
        let shared = store.account(&common).await.unwrap();
        assert_eq!(shared.reserved, reserve);
        assert_eq!(shared.quantity_reserved["jobs"], 1);
        let (claim, run, op) = winner.expect("one reservation should succeed");
        store.cancel(&run, "cancel before dispatch").await.unwrap();
        store.abort_unsent(&claim, &op.id, 0).await.unwrap();
        for id in [&total, &common] {
            assert_eq!(store.account(id).await.unwrap().reserved, Amount::default());
        }
        assert_eq!(
            store.account(&common).await.unwrap().quantity_reserved["jobs"],
            0
        );
    }
}

/// A reopened store preserves the live reservation and a fresh attempt selects its own accounts.
pub async fn shared_budget_attempts<S: ControlStore>(first: S, reopen: impl AsyncFnOnce() -> S) {
    let own = first
        .create_account("t", Amount::new(10, 10), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "shared-budget-attempts", own.clone(), "judge");
    spec.budget = ReservationPolicy::EndRun;
    let run = first.start(spec).await.unwrap();
    // The selected shared account need not exist when the Run starts.
    let old = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let new = first
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let foreign = first
        .create_account("other", Amount::new(100, 100), None)
        .await
        .unwrap();
    let claim = first.claim(&run, "first", 0, 100).await.unwrap();
    let mut request = DispatchRequest::new(
        "paid",
        OperationKind::Model,
        "fake",
        json!({}),
        Amount::new(6, 6),
    );
    request.shared_budget_accounts = vec![old.clone(), foreign.clone()];
    assert_eq!(
        first.begin(&claim, request.clone(), 0).await,
        Err(Error::PermissionDenied)
    );
    for id in [&own, &old, &foreign] {
        assert_eq!(first.account(id).await.unwrap().reserved, Amount::default());
    }
    request.shared_budget_accounts = vec![old.clone()];
    let original = first.begin(&claim, request.clone(), 0).await.unwrap();
    drop(first);
    let reopened = reopen().await;
    request.shared_budget_accounts = vec![new.clone()];
    assert_eq!(
        reopened.begin(&claim, request.clone(), 10).await.unwrap(),
        original
    );
    assert_eq!(
        reopened.account(&old).await.unwrap().reserved,
        Amount::new(6, 6)
    );
    assert_eq!(
        reopened.account(&new).await.unwrap().reserved,
        Amount::default()
    );
    reopened.mark_sent(&claim, &original.id, 10).await.unwrap();
    reopened
        .record(
            &claim,
            &original.id,
            ExternalResult::Failed {
                code: "TRANSIENT".into(),
                repair_hint: None,
                retry_after: Some(1),
                usage: Usage::measured(6, 0, 6),
                provider_diagnostic: None,
                physical_evidence: None,
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        reopened.account(&old).await.unwrap().used,
        Amount::new(6, 6)
    );
    request.attempt = 2;
    assert_eq!(
        reopened.begin(&claim, request.clone(), 11).await,
        Err(Error::ReservationDenied)
    );
    assert_eq!(
        reopened.account(&new).await.unwrap().reserved,
        Amount::default()
    );
    request.reserve = Amount::new(4, 4);
    let replacement = reopened.begin(&claim, request, 11).await.unwrap();
    assert_eq!(
        reopened.account(&own).await.unwrap().reserved,
        Amount::new(4, 4)
    );
    assert_eq!(
        reopened.account(&new).await.unwrap().reserved,
        Amount::new(4, 4)
    );
    reopened.cancel(&run, "cancel replacement").await.unwrap();
    reopened
        .abort_unsent(&claim, &replacement.id, 11)
        .await
        .unwrap();
    for (id, used) in [
        (&own, Amount::new(6, 6)),
        (&old, Amount::new(6, 6)),
        (&new, Amount::default()),
    ] {
        let balance = reopened.account(id).await.unwrap();
        assert_eq!(balance.reserved, Amount::default());
        assert_eq!(balance.used, used);
        assert_eq!(balance.unknown, 0);
    }
}

/// Shrink uses the shared ancestor and a fixed charge is refused immediately.
pub async fn selected_account_shrink<S: ControlStore + 'static>(store: std::sync::Arc<S>) {
    struct Selected(String);
    impl Policy for Selected {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn shared_budget_accounts(
            &self,
            _: &RunRecord,
            _: &DispatchRequest,
            _: u64,
        ) -> Result<SharedBudgetSelection> {
            Ok(SharedBudgetSelection {
                accounts: vec![self.0.clone()],
                window: None,
            })
        }
    }
    let parent = store
        .create_account_with_policy(
            "t",
            Amount::new(12, 100),
            None,
            AccountPolicy {
                quantity_limits: [("jobs".into(), 1)].into(),
                ..AccountPolicy::default()
            },
        )
        .await
        .unwrap();
    let shared = store
        .create_account("t", Amount::new(100, 100), Some(parent.clone()))
        .await
        .unwrap();
    let local = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let mut spec = RunSpec::new("t", "shared-shrink", local, "judge");
    spec.budget = ReservationPolicy::Shrink {
        min_output_budget_tokens: 1,
    };
    let run = store.start(spec).await.unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let model =
        crate::FakeModel::scripted(vec![crate::FakeModel::decision(json!({"decision":"done"}))]);
    let rt = Runtime {
        store: store.clone(),
        model: model.clone(),
        tools: Vec::<crate::BusinessTool>::new(),
        policy: Selected(shared),
        clock: crate::TestClock::default(),
        validator: std::sync::Arc::new(crate::DecisionValidator::default()),
        finalizer: std::sync::Arc::new(crate::DecisionFinalizer),
    };
    let mut fixed = DispatchRequest::new(
        "fixed-quantity",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(1, 1),
    );
    fixed.quantities.insert("jobs".into(), 2);
    let denied = rt
        .dispatch(
            &claim,
            fixed,
            "tool",
            |_| async { panic!("a denied reservation must not send") },
            |_| async { panic!("a new reservation must not look up") },
        )
        .await;
    let done = rt.drive(&claim).await.unwrap();
    assert_eq!(done.state, RunState::Terminal(Terminal::Succeeded));
    assert_eq!(denied, Err(Error::ReservationDenied));
    let op = store.list_operations(&run).await.unwrap().pop().unwrap();
    assert_eq!(op.request.reserve.tokens, 12);
    assert!(op.budget_accounts.contains(&parent));
    assert_eq!(
        model.requests.lock().unwrap()[0].max_output,
        op.request.input["max_output"].as_u64().unwrap()
    );
}

/// Selection follows the store's month even when the worker is still in the prior month.
pub async fn budget_selection_uses_store_month<S: ControlStore + 'static>(
    store: std::sync::Arc<S>,
    current_month: std::ops::Range<u64>,
) {
    use std::sync::Arc;
    struct Select {
        account: String,
        month: std::ops::Range<u64>,
    }
    impl Policy for Select {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn shared_budget_accounts(
            &self,
            _: &RunRecord,
            _: &DispatchRequest,
            now: u64,
        ) -> Result<SharedBudgetSelection> {
            assert!(
                self.month.contains(&now),
                "selection did not use the store month"
            );
            Ok(SharedBudgetSelection {
                accounts: vec![self.account.clone()],
                window: Some(self.month.clone()),
            })
        }
    }
    let local = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let monthly = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "store-month", local, "judge"))
        .await
        .unwrap();
    let worker_now = current_month.start - 1;
    let claim = store.claim(&run, "worker", worker_now, 100).await.unwrap();
    let clock = crate::TestClock::default();
    clock
        .0
        .store(worker_now, std::sync::atomic::Ordering::SeqCst);
    let runtime = Runtime {
        store: store.clone(),
        clock,
        policy: Select {
            account: monthly.clone(),
            month: current_month,
        },
        model: crate::FakeModel::scripted(vec![crate::FakeModel::decision(
            json!({"decision":"done"}),
        )]),
        tools: Vec::<crate::BusinessTool>::new(),
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    assert_eq!(
        runtime.drive(&claim).await.unwrap().state,
        RunState::Terminal(Terminal::Succeeded)
    );
    let operations = store.list_operations(&run).await.unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].created_at, worker_now);
    assert!(operations[0].budget_accounts.contains(&monthly));
    assert!(operations[0].settled);
    let charged = store.account(&monthly).await.unwrap();
    assert_eq!(charged.used, Amount::new(4, 4));
    assert_eq!(charged.reserved, Amount::default());
    runtime.reconcile(&claim).await.unwrap();
    assert_eq!(store.account(&monthly).await.unwrap(), charged);
}

pub async fn slow_shared_account_selection<S: ControlStore + 'static>(
    store: std::sync::Arc<S>,
    valid_window: std::ops::Range<u64>,
) {
    struct Select {
        clock: crate::TestClock,
        prior: String,
        current: String,
        valid_window: std::ops::Range<u64>,
    }
    impl Policy for Select {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        async fn shared_budget_accounts(
            &self,
            _: &RunRecord,
            _: &DispatchRequest,
            _: u64,
        ) -> Result<SharedBudgetSelection> {
            if self.clock.now() < 10 {
                tokio::task::yield_now().await;
                self.clock.0.store(10, std::sync::atomic::Ordering::SeqCst);
                Ok(SharedBudgetSelection {
                    accounts: vec![self.prior.clone()],
                    window: Some(0..10),
                })
            } else {
                Ok(SharedBudgetSelection {
                    accounts: vec![self.current.clone()],
                    window: Some(self.valid_window.clone()),
                })
            }
        }
    }
    let local = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let prior = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let current = store
        .create_account("t", Amount::new(100, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new("t", "slow-selection", local, "judge"))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 100).await.unwrap();
    let clock = crate::TestClock::default();
    let rt = Runtime {
        store: store.clone(),
        clock: clock.clone(),
        policy: Select {
            clock,
            prior: prior.clone(),
            current: current.clone(),
            valid_window,
        },
        model: crate::FakeModel::scripted(vec![crate::FakeModel::decision(
            json!({"decision":"done"}),
        )]),
        tools: Vec::<crate::BusinessTool>::new(),
        validator: std::sync::Arc::new(crate::DecisionValidator::default()),
        finalizer: std::sync::Arc::new(crate::DecisionFinalizer),
    };
    assert_eq!(
        rt.drive(&claim).await.unwrap().state,
        RunState::Terminal(Terminal::Succeeded)
    );
    let operations = store.list_operations(&run).await.unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].created_at, 10);
    assert!(operations[0].budget_accounts.contains(&current));
    assert_eq!(store.account(&prior).await.unwrap().used, Amount::default());
    assert!(store.account(&current).await.unwrap().used.tokens > 0);
}

/// Builds a large contract future outside the caller's frame, which debug
/// builds would otherwise grow by each of them.
#[inline(never)]
fn boxed<F: std::future::Future>(contract: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(contract())
}

/// The provider binds recovery to the exact admitted model request across takeover.
pub async fn request_bound_recovery<S: ControlStore + 'static>(
    store: std::sync::Arc<S>,
    successor: std::sync::Arc<S>,
    valid_window: std::ops::Range<u64>,
) {
    use std::sync::{Arc, atomic::Ordering};

    struct Select {
        clock: crate::TestClock,
        prior: String,
        current: String,
        valid_window: std::ops::Range<u64>,
    }
    impl Policy for Select {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }

        async fn shared_budget_accounts(
            &self,
            _: &RunRecord,
            _: &DispatchRequest,
            _: u64,
        ) -> Result<SharedBudgetSelection> {
            let (account, window) = if self.clock.now() == 0 {
                self.clock.0.store(10, Ordering::SeqCst);
                (&self.prior, 0..10)
            } else {
                (&self.current, self.valid_window.clone())
            };
            Ok(SharedBudgetSelection {
                accounts: vec![account.clone()],
                window: Some(window),
            })
        }
    }

    struct Model<'a, S> {
        store: &'a S,
        interrupted: tokio::sync::Notify,
        recovering: bool,
        pause_preparation: bool,
        pause_request: bool,
        fail_preparation: bool,
    }
    fn bytes(request: &ModelRequest) -> Vec<u8> {
        serde_json::to_vec(&json!(request)).unwrap()
    }
    impl<S: ControlStore> ModelPort for Model<'_, S> {
        fn limits(&self) -> ModelLimits {
            crate::FakeModel::default().limits()
        }

        fn input_upper_bound(&self, _: &PreparedModelRequest) -> Result<u64> {
            Ok(5)
        }

        fn retry_policy(&self) -> RetryPolicy {
            RetryPolicy {
                max_elapsed: 100,
                ..RetryPolicy::default()
            }
        }

        async fn prepare_request(
            &self,
            _: &RunRecord,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest> {
            if self.pause_request {
                self.interrupted.notify_one();
                std::future::pending().await
            } else {
                PreparedModelRequest::text(request)
            }
        }

        fn recovery(&self) -> Option<(String, u64)> {
            None
        }

        fn requires_recovery_preparation(&self) -> bool {
            true
        }

        async fn prepare_recovery(
            &self,
            _: &PreparationContext,
            request: &serde_json::Value,
        ) -> Result<Option<RecoveryProof>> {
            assert!(!self.recovering, "takeover must use the saved proof");
            if self.fail_preparation {
                // A final refusal; a storage failure would only release the attempt.
                return Err(Error::Invalid("unprepared".into()));
            }
            if self.pause_preparation {
                self.interrupted.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(Some(RecoveryProof {
                bytes: serde_json::to_vec(request).unwrap(),
                generation: "request-bound".into(),
                expires_at: 1000,
            }))
        }

        async fn invoke(
            &self,
            c: &ToolContext,
            request: PreparedModelRequest,
        ) -> Result<ExternalResult> {
            assert!(!self.recovering, "takeover must look up the first send");
            let proof = c.recovery_proof.as_ref().unwrap();
            let prepared: serde_json::Value = serde_json::from_slice(&proof.bytes).unwrap();
            assert_eq!(prepared["max_output"], request.request().max_output);
            assert_eq!(
                proof.bytes,
                bytes(request.request()),
                "send request must match prepared proof"
            );
            let op = self
                .store
                .list_operations(&c.claim.run)
                .await?
                .into_iter()
                .find(|op| op.id == c.operation)
                .unwrap();
            assert_eq!(op.request.recovery_proof.as_ref(), Some(proof));
            assert_eq!(serde_json::to_vec(&op.request.input).unwrap(), proof.bytes);
            self.interrupted.notify_one();
            std::future::pending().await
        }

        async fn lookup(&self, c: &ToolContext, request: PreparedModelRequest) -> Result<Lookup> {
            assert!(self.recovering);
            assert_eq!(
                c.recovery_proof.as_ref().unwrap().bytes,
                bytes(request.request())
            );
            let mut usage = Usage::measured(3, 1, 4);
            usage.model = "fake".into();
            usage.cached = Some(0);
            Ok(Lookup::Found(ExternalResult::Applied {
                output: json!(crate::FakeModel::decision(json!({"decision":"done"}))),
                usage,
                external_id: None,
                physical_evidence: None,
            }))
        }
    }

    for (budget, limit, expected_cap) in [
        (
            ReservationPolicy::Shrink {
                min_output_budget_tokens: 1,
            },
            12,
            7,
        ),
        (
            ReservationPolicy::Shrink {
                min_output_budget_tokens: 1,
            },
            100,
            16,
        ),
        (ReservationPolicy::EndAccount, 100, 16),
        (ReservationPolicy::EndRun, 100, 16),
        (ReservationPolicy::Wait { until: 500 }, 100, 16),
    ] {
        let local = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let prior = store
            .create_account("t", Amount::new(6, 100), None)
            .await
            .unwrap();
        let current = store
            .create_account("t", Amount::new(limit, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new(
            "t",
            &format!("request-bound-{budget:?}-{limit}"),
            local,
            "judge",
        );
        spec.budget = budget;
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "first", 0, 100).await.unwrap();
        let clock = crate::TestClock::default();
        let during_preparation = limit == 12;
        for &pause_preparation in if during_preparation {
            &[true, false][..]
        } else {
            &[false][..]
        } {
            let active = if clock.now() == 0 { &store } else { &successor };
            let rt = Runtime {
                store: active.clone(),
                model: Model {
                    store: active.as_ref(),
                    interrupted: tokio::sync::Notify::new(),
                    recovering: false,
                    pause_preparation,
                    pause_request: false,
                    fail_preparation: false,
                },
                tools: Vec::<crate::BusinessTool>::new(),
                policy: Select {
                    clock: clock.clone(),
                    prior: prior.clone(),
                    current: current.clone(),
                    valid_window: valid_window.clone(),
                },
                clock: clock.clone(),
                validator: Arc::new(crate::DecisionValidator::default()),
                finalizer: Arc::new(crate::DecisionFinalizer),
            };
            tokio::select! {
                () = rt.model.interrupted.notified() => {}
                result = rt.drive(&claim) => panic!("expected an interruption, got {result:?}"),
            }
            if pause_preparation {
                let op = successor
                    .list_operations(&run)
                    .await
                    .unwrap()
                    .pop()
                    .unwrap();
                assert!(op.is_unsent_intent());
                assert!(op.request.recovery_proof.is_none());
                assert_eq!(op.request.input["max_output"], expected_cap);
                assert_eq!(
                    successor.account(&current).await.unwrap().reserved,
                    op.request.reserve
                );
                clock.set(11);
                rt.reconcile(&claim).await.unwrap();
            }
        }
        let op = successor
            .list_operations(&run)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(op.request.input["max_output"], expected_cap);
        assert_eq!(op.request.shared_budget_accounts, vec![current.clone()]);
        assert_eq!(
            successor.account(&prior).await.unwrap().reserved,
            Amount::default()
        );
        assert_eq!(op.send_count, 1);
        let takeover_at = claim.lease_until + 1;
        clock.0.store(takeover_at, Ordering::SeqCst);
        let claim = successor
            .claim(&run, "after-send", takeover_at, 100)
            .await
            .unwrap();
        let rt = Runtime {
            store: successor.clone(),
            model: Model {
                store: successor.as_ref(),
                interrupted: tokio::sync::Notify::new(),
                recovering: true,
                pause_preparation: false,
                pause_request: false,
                fail_preparation: false,
            },
            tools: Vec::<crate::BusinessTool>::new(),
            policy: Select {
                clock: clock.clone(),
                prior: current,
                current: prior,
                valid_window: valid_window.clone(),
            },
            clock,
            validator: Arc::new(crate::DecisionValidator::default()),
            finalizer: Arc::new(crate::DecisionFinalizer),
        };
        assert_eq!(
            rt.drive(&claim).await.unwrap().state,
            RunState::Terminal(Terminal::Succeeded)
        );
        let ops = successor.list_operations(&run).await.unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].send_count, 1);
    }

    for (case, deadline) in [("deadline", Some(50)), ("cancel", None), ("failure", None)] {
        let account = store
            .create_account("t", Amount::new(12, 100), None)
            .await
            .unwrap();
        let local = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let clock = crate::TestClock::default();
        clock.set(10);
        let mut spec = RunSpec::new(
            "t",
            &format!("interrupted-preparation-{case}"),
            local.clone(),
            "judge",
        );
        spec.deadline = deadline;
        spec.budget = ReservationPolicy::Shrink {
            min_output_budget_tokens: 1,
        };
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "first", 10, 1000).await.unwrap();
        let rt = Runtime {
            store: store.clone(),
            model: Model {
                store: store.as_ref(),
                interrupted: tokio::sync::Notify::new(),
                recovering: false,
                pause_preparation: case != "failure",
                pause_request: false,
                fail_preparation: case == "failure",
            },
            tools: Vec::<crate::BusinessTool>::new(),
            policy: Select {
                clock: clock.clone(),
                prior: account.clone(),
                current: account.clone(),
                valid_window: valid_window.clone(),
            },
            clock: clock.clone(),
            validator: Arc::new(crate::DecisionValidator::default()),
            finalizer: Arc::new(crate::DecisionFinalizer),
        };
        let driven = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(rt.drive(&claim), async {
                if case == "failure" {
                    return;
                }
                rt.model.interrupted.notified().await;
                assert_eq!(
                    successor.account(&account).await.unwrap().reserved.tokens,
                    12
                );
                if let Some(deadline) = deadline {
                    clock.set(deadline);
                } else {
                    successor.cancel(&run, "requested").await.unwrap();
                }
            })
        })
        .await
        .expect("preparation must stop")
        .0
        .unwrap();
        match case {
            "deadline" => assert_eq!(driven.state, RunState::Terminal(Terminal::DeadlineReached)),
            "cancel" => assert_eq!(
                driven.state,
                RunState::Terminal(Terminal::Cancelled("requested".into()))
            ),
            _ => assert!(matches!(
                driven.state,
                RunState::Terminal(Terminal::Failed(_))
            )),
        }
        let ops = successor.list_operations(&run).await.unwrap();
        assert_eq!(ops.len(), 1);
        assert!(ops[0].settled);
        assert_eq!(ops[0].send_count, 0);
        let balance = successor.account(&account).await.unwrap();
        assert_eq!(balance.reserved, Amount::default());
        assert_eq!(balance.used, Amount::default());

        let mut spec = RunSpec::new(
            "t",
            &format!("after-interrupted-preparation-{case}"),
            local,
            "judge",
        );
        spec.budget = ReservationPolicy::EndRun;
        let second = successor.start(spec).await.unwrap();
        let claim = successor
            .claim(&second, "second", clock.now(), 1000)
            .await
            .unwrap();
        let mut request = DispatchRequest::new(
            "next",
            OperationKind::Model,
            "fake",
            json!({}),
            Amount::new(12, 1),
        );
        request.shared_budget_accounts = vec![account.clone()];
        let next = successor.begin(&claim, request, clock.now()).await.unwrap();
        assert_eq!(
            successor.account(&account).await.unwrap().reserved.tokens,
            12
        );
        successor.cancel(&second, "test complete").await.unwrap();
        successor
            .abort_unsent(&claim, &next.id, clock.now())
            .await
            .unwrap();
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Stage {
        Recovery,
        Approval,
        Debugger,
        RunEntry,
        Adapter,
        Context,
        Body,
        InputAuthorization,
        ModelRequest,
    }

    struct WaitContext(Arc<tokio::sync::Notify>);
    impl data::ContextStore for WaitContext {
        async fn context(&self, _: &data::Access) -> Result<data::ContextState> {
            self.0.notify_one();
            std::future::pending().await
        }

        async fn append_context(
            &self,
            _: &data::Access,
            _: data::ContextItem,
        ) -> Result<data::ContextState> {
            panic!("expired context read must not append")
        }

        async fn commit_compaction(
            &self,
            _: &data::Access,
            _: &data::ContextState,
            _: &str,
            _: bool,
        ) -> Result<data::ContextState> {
            panic!("expired context read must not commit")
        }
    }

    struct WaitPolicy {
        stage: Stage,
        entered: Arc<tokio::sync::Notify>,
        debugger: Option<Arc<dap::Control>>,
        stop: DispatchStop,
    }
    impl Policy for WaitPolicy {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }

        fn approval_routes(&self, _: &RunRecord, _: &Operation, _: &str) -> Vec<ApprovalRoute> {
            if self.stage == Stage::Approval {
                vec![ApprovalRoute {
                    name: "reviewer".into(),
                    timeout_ms: 1000,
                    escalate_on_timeout: false,
                }]
            } else {
                vec![]
            }
        }

        async fn review(&self, _: ApprovalRequest) -> Option<ApprovalDecision> {
            self.entered.notify_one();
            std::future::pending().await
        }

        fn debugger(&self) -> Option<&dap::Control> {
            self.debugger.as_deref()
        }

        fn dispatch_stop(&self) -> Option<DispatchStop> {
            Some(self.stop.clone())
        }
    }

    struct WaitTool(Arc<tokio::sync::Notify>, bool);
    impl Tool for WaitTool {
        fn descriptor(&self) -> ToolDescriptor {
            let mut tool = crate::BusinessTool::new("test-adapter").descriptor();
            tool.retry.max_elapsed = 100;
            tool
        }

        async fn authorize_input(&self, _: &RunRecord, _: &serde_json::Value) -> Result<()> {
            if self.1 {
                self.0.notify_one();
                std::future::pending().await
            } else {
                Ok(())
            }
        }

        fn requires_dispatch_preparation(&self) -> bool {
            true
        }

        async fn prepare_dispatch(&self, _: &ToolContext, _: &serde_json::Value) -> Result<()> {
            self.0.notify_one();
            std::future::pending().await
        }

        async fn invoke(&self, _: &ToolContext, _: serde_json::Value) -> Result<ExternalResult> {
            panic!("expired attempt must never send")
        }

        async fn lookup(&self, _: &ToolContext, _: serde_json::Value) -> Result<Lookup> {
            panic!("never-sent attempt must not need lookup")
        }
    }

    // The debugger must be attached to its own launch. Observe its actual
    // stopped event before advancing the shared test clock.
    async fn dap_receive(
        stream: &mut tokio::io::BufReader<tokio::io::DuplexStream>,
    ) -> serde_json::Value {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut header = String::new();
            stream.read_line(&mut header).await.unwrap();
            let length = header
                .trim()
                .strip_prefix("Content-Length: ")
                .unwrap()
                .parse()
                .unwrap();
            header.clear();
            stream.read_line(&mut header).await.unwrap();
            assert_eq!(header, "\r\n");
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        })
        .await
        .expect("DAP response")
    }

    const LIMIT: u64 = 100;
    const START: u64 = 10;
    boxed(|| compaction_limit_failure(store.clone(), successor.as_ref())).await;
    boxed(|| body_admission_contract(store.as_ref(), successor.as_ref())).await;
    boxed(|| replay_admission_contract(store.as_ref(), successor.as_ref())).await;
    boxed(|| worker_handover_contract(store.clone(), successor.clone())).await;
    boxed(|| readmission_contract(store.clone(), successor.clone())).await;
    boxed(|| release_limit_contract(store.as_ref())).await;
    let stages = [
        Stage::Adapter,
        Stage::Recovery,
        Stage::Approval,
        Stage::Debugger,
        Stage::RunEntry,
        Stage::Context,
        Stage::Body,
        Stage::InputAuthorization,
        Stage::ModelRequest,
    ];
    let deadlines = [
        (
            "run",
            LIMIT,
            false,
            200,
            300,
            Error::Deadline,
            "DEADLINE_BEFORE_SEND",
        ),
        (
            "retry",
            200,
            true,
            300,
            400,
            Error::Invalid("RETRY_EXHAUSTED: total elapsed".into()),
            "RETRY_EXHAUSTED: total elapsed",
        ),
        (
            "claim",
            200,
            false,
            LIMIT,
            300,
            Error::OwnershipLost,
            "CLAIM_EXPIRED_BEFORE_SEND",
        ),
        (
            "attempt",
            200,
            false,
            300,
            LIMIT - START,
            Error::Invalid("dispatch preparation deadline".into()),
            "dispatch preparation deadline",
        ),
        (
            "renewed",
            300,
            false,
            LIMIT,
            2 * LIMIT - START,
            Error::Invalid("dispatch preparation deadline".into()),
            "dispatch preparation deadline",
        ),
        (
            "stop",
            200,
            false,
            300,
            300,
            Error::WorkerStopping,
            "WORKER_STOPPED_BEFORE_SEND",
        ),
    ];
    for ((source, run_end, retry, lease_end, timeout, expected, code), stage) in deadlines
        .into_iter()
        .flat_map(|deadline| stages.map(|stage| (deadline.clone(), stage)))
    {
        let name = format!("{source}-{stage:?}");
        let end = if source == "renewed" {
            2 * LIMIT
        } else {
            LIMIT
        };
        let local = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let account = store
            .create_account("t", Amount::new(12, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new(
            "t",
            &format!("dispatch-limit-{name}"),
            local.clone(),
            "judge",
        );
        spec.deadline = Some(run_end);
        spec.budget = ReservationPolicy::EndRun;
        let debugger = matches!(stage, Stage::Debugger | Stage::RunEntry)
            .then(|| dap::Control::new(std::time::Duration::from_secs(30)));
        let mut dap_session = None;
        let run = if let Some(debugger) = &debugger {
            use tokio::io::{AsyncWriteExt, BufReader};

            let (server, client) = tokio::io::duplex(8192);
            let (reader, writer) = tokio::io::split(server);
            let task = tokio::spawn(dap::serve(
                BufReader::new(reader),
                writer,
                store.clone(),
                debugger.clone(),
                spec,
            ));
            let mut client = BufReader::new(client);
            for (i, command) in ["initialize", "launch", "configurationDone"]
                .into_iter()
                .enumerate()
            {
                let body = json!({"seq":i+1,"type":"request","command":command,"arguments":{}})
                    .to_string();
                client
                    .write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes())
                    .await
                    .unwrap();
                let response = dap_receive(&mut client).await;
                if command == "launch" {
                    assert_eq!(response["event"], "initialized", "{response}");
                } else {
                    assert_eq!(response["success"], true, "{response}");
                }
            }
            let response = dap_receive(&mut client).await;
            assert_eq!(response["success"], true);
            let entry = store.dequeue(START).await.unwrap().unwrap();
            dap_session = Some((client, task));
            RunHandle {
                tenant: entry.tenant,
                id: entry.key.split_once(':').unwrap().1.into(),
            }
        } else {
            store.start(spec).await.unwrap()
        };

        // FakeModel's retry policy below is shared with the other proof cases.
        // Place the first attempt so its absolute retry window ends at LIMIT.
        let first_at = if retry { 0 } else { START };
        let claim = store
            .claim(&run, "first", first_at, lease_end - first_at)
            .await
            .unwrap();
        let kind = match stage {
            Stage::Adapter | Stage::Debugger | Stage::RunEntry | Stage::InputAuthorization => {
                OperationKind::Tool
            }
            Stage::Approval | Stage::Recovery | Stage::Body | Stage::ModelRequest => {
                OperationKind::Model
            }
            Stage::Context => OperationKind::Compaction,
        };
        let entered = Arc::new(tokio::sync::Notify::new());
        let tool = WaitTool(entered.clone(), stage == Stage::InputAuthorization);
        let model_input = json!(ModelRequest {
            model: "fake".into(),
            tools: vec![tool.descriptor()],
            attachments: vec![],
            images: vec![],
            max_output: 10,
            messages: vec![],
            metadata: json!(null),
        });
        if stage == Stage::InputAuthorization {
            let seed = store
                .begin(
                    &claim,
                    DispatchRequest::new(
                        "model:1",
                        OperationKind::Model,
                        "fake",
                        model_input.clone(),
                        Amount::default(),
                    ),
                    START,
                )
                .await
                .unwrap();
            store.mark_sent(&claim, &seed.id, START).await.unwrap();
            store
                .record(
                    &claim,
                    &seed.id,
                    ExternalResult::Applied {
                        output: json!(crate::FakeModel::calls(vec![ToolCall {
                            id: "job".into(),
                            name: "test-adapter".into(),
                            arguments: json!({}),
                        }])),
                        usage: Usage::measured(0, 0, 0),
                        physical_evidence: None,
                        external_id: None,
                    },
                    START,
                )
                .await
                .unwrap();
        }
        let (key, target, input) = match stage {
            Stage::InputAuthorization => ("tool:1:job", "test-adapter", json!({})),
            Stage::ModelRequest => ("model:1", "fake", model_input),
            _ => ("wait", "test-adapter", json!({})),
        };
        let mut request = DispatchRequest::new(key, kind, target, input, Amount::new(12, 1));
        let pricing = (stage == Stage::Body).then(|| {
            models::resolve("openai/gpt-6-luna", models::OperationKind::Completion)
                .unwrap()
                .pricing()
        });
        request.pricing = pricing.clone().map(Box::new);
        request.timeout = Some(timeout);
        request.shared_budget_accounts = vec![account.clone()];
        if retry {
            let first = store
                .begin(&claim, request.clone(), first_at)
                .await
                .unwrap();
            store.mark_sent(&claim, &first.id, first_at).await.unwrap();
            store
                .record(
                    &claim,
                    &first.id,
                    ExternalResult::Failed {
                        code: "TRANSIENT".into(),
                        usage: Usage::non_billable(NonBillableReason::NotSent),
                        retry_after: Some(1),
                        repair_hint: None,
                        physical_evidence: None,
                        provider_diagnostic: None,
                    },
                    first_at,
                )
                .await
                .unwrap();
            request.attempt = 2;
        }
        let admitted_id = if stage == Stage::Adapter {
            None
        } else {
            Some(
                store
                    .begin(&claim, request.clone(), START)
                    .await
                    .unwrap()
                    .id,
            )
        };
        let clock = crate::TestClock::default();
        clock.set(START);
        let stop = DispatchStop::default();
        let rt = Runtime {
            store: store.clone(),
            model: Model {
                store: store.as_ref(),
                interrupted: tokio::sync::Notify::new(),
                recovering: false,
                pause_preparation: stage == Stage::Recovery,
                pause_request: stage == Stage::ModelRequest,
                fail_preparation: false,
            },
            tools: vec![tool],
            policy: WaitPolicy {
                stage,
                entered: entered.clone(),
                debugger,
                stop: stop.clone(),
            },
            clock: clock.clone(),
            validator: Arc::new(crate::DecisionValidator::default()),
            finalizer: Arc::new(crate::DecisionFinalizer),
        };
        let dispatch = async {
            if matches!(
                stage,
                Stage::RunEntry | Stage::InputAuthorization | Stage::ModelRequest
            ) {
                let run = rt.drive_claimed(&claim, &|| false).await?;
                if expected == Error::WorkerStopping {
                    assert!(!matches!(run.state, RunState::Terminal(_)), "{name}");
                } else {
                    assert_eq!(
                        run.state,
                        RunState::Terminal(if expected == Error::Deadline {
                            Terminal::DeadlineReached
                        } else {
                            Terminal::Failed(expected.to_string())
                        }),
                        "{name}"
                    );
                }
                Err(expected.clone())
            } else if stage == Stage::Context {
                let access = data::Access::owner(data::Namespace {
                    owner: run.clone(),
                    agent: "main".into(),
                });
                rt.compact_context(&claim, &WaitContext(entered.clone()), &access, &request.key)
                    .await?;
                panic!("expired context read must not send");
            } else {
                let pricing = pricing.as_ref();
                let body_entered = &entered;
                rt.dispatch(
                    &claim,
                    request.clone(),
                    "test",
                    move |context| async move {
                        let pricing = pricing.expect("test body stage");
                        let send = context.managed_send.as_ref().unwrap();
                        send.authorize_tracked(&context, pricing, Amount::default())?;
                        body_entered.notify_one();
                        std::future::pending().await
                    },
                    |_| async { panic!("never-sent attempt must not need lookup") },
                )
                .await
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::pin!(dispatch);
            tokio::select! {
                biased;
                () = async {
                if let Some((client, _)) = &mut dap_session {
                    let stopped = dap_receive(client).await;
                    assert_eq!(stopped["event"], "stopped", "{stopped}");
                } else if matches!(stage, Stage::Recovery | Stage::ModelRequest) {
                    rt.model.interrupted.notified().await;
                } else {
                    entered.notified().await;
                }
                } => {}
                result = &mut dispatch => panic!("{name} dispatch ended before its host wait: {result:?}"),
            }
            tokio::join!(dispatch, async {
                assert_eq!(
                    successor.account(&account).await.unwrap().reserved.tokens,
                    12,
                    "{name}"
                );
                if source == "renewed" {
                    store.renew(&claim, LIMIT - 1, 2 * LIMIT).await.unwrap();
                    clock.set(LIMIT);
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    assert_eq!(
                        successor.account(&account).await.unwrap().reserved.tokens,
                        12
                    );
                }
                if source == "stop" {
                    stop.request();
                } else {
                    clock.set(end);
                }
            })
        })
        .await
        .unwrap_or_else(|_| panic!("{name} wait must end at {LIMIT}"));
        assert_eq!(result, Err(expected), "{name}");
        let saved = successor.operation(&run, key).await.unwrap().unwrap();
        if let Some(id) = admitted_id {
            assert_eq!(saved.id, id);
        }
        assert!(saved.settled, "{name}");
        assert_eq!(saved.send_count, u32::from(stage == Stage::Body), "{name}");
        assert!(
            matches!(saved.result, Some(ExternalResult::Failed { code: saved, .. }) if saved == code),
            "{name}"
        );
        let balance = successor.account(&account).await.unwrap();
        assert_eq!(balance.reserved, Amount::default(), "{name}");
        assert_eq!(balance.used, Amount::default(), "{name}");

        let next = successor
            .start(RunSpec::new(
                "t",
                &format!("after-limit-{name}"),
                local,
                "judge",
            ))
            .await
            .unwrap();
        let next_claim = successor.claim(&next, "second", end, 1000).await.unwrap();
        request.attempt = 1;
        let next_op = successor.begin(&next_claim, request, end).await.unwrap();
        assert_eq!(
            successor.account(&account).await.unwrap().reserved.tokens,
            12
        );
        successor
            .abort_unsent(&next_claim, &next_op.id, end)
            .await
            .unwrap();
        for handle in [&run, &next] {
            successor
                .release_slot(&format!("active:{}:{}", handle.tenant, handle.id))
                .await
                .unwrap();
        }
        if let Some((_, task)) = dap_session {
            task.abort();
        }
    }
}

/// Frees the Run slots of fixtures that leave their Runs unfinished.
async fn release_runs<S: ControlStore>(store: &S, runs: &[&RunHandle]) {
    for run in runs {
        store
            .release_slot(&format!("active:{}:{}", run.tenant, run.id))
            .await
            .unwrap();
    }
}

/// The same gate and expiry transaction protect both send/expiry orderings.
async fn body_admission_contract<S: ControlStore>(store: &S, successor: &S) {
    for mode in [
        "body-first",
        "expiry-first",
        "at-deadline",
        "drop-after-mark",
        "takeover",
    ] {
        let account = store
            .create_account("t", Amount::new(12, 100), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new(
            "t",
            &format!("body-admission-{mode}"),
            account.clone(),
            "test",
        );
        spec.deadline = Some(100);
        let handle = store.start(spec).await.unwrap();
        let lease = if matches!(mode, "drop-after-mark" | "takeover") {
            50
        } else {
            150
        };
        let claim = store.claim(&handle, "worker", 10, lease).await.unwrap();
        let request = DispatchRequest::new(
            "send",
            OperationKind::Model,
            "test",
            json!({}),
            Amount::new(12, 1),
        );
        let attempt = store.begin(&claim, request.clone(), 10).await.unwrap();
        store
            .mark_pending_send(&claim, &attempt.id, None, 11, None)
            .await
            .unwrap();
        match mode {
            "body-first" => {
                store
                    .begin_body(&claim, &attempt.id, &|| Ok(99))
                    .await
                    .unwrap();
                successor.settle_expired(&handle, 100).await.unwrap();
                assert!(
                    store
                        .abort_unsent_at_limit(
                            &claim,
                            &attempt.id,
                            100,
                            CloseReason::Limit("DEADLINE_BEFORE_SEND".into()),
                        )
                        .await
                        .is_err()
                );
                assert_eq!(
                    successor.account(&account).await.unwrap().reserved.tokens,
                    12
                );
                store
                    .record(
                        &claim,
                        &attempt.id,
                        ExternalResult::Applied {
                            output: json!(null),
                            usage: Usage::measured(0, 0, 0),
                            external_id: None,
                            physical_evidence: None,
                        },
                        100,
                    )
                    .await
                    .unwrap();
                release_runs(successor, &[&handle]).await;
                continue;
            }
            "expiry-first" => successor.settle_expired(&handle, 100).await.unwrap(),
            "takeover" => {
                successor.claim(&handle, "next", 60, 100).await.unwrap();
            }
            "drop-after-mark" => {}
            _ => assert_eq!(
                store.begin_body(&claim, &attempt.id, &|| Ok(100)).await,
                Err(Error::Deadline)
            ),
        }
        let next = successor
            .start(RunSpec::new(
                "t",
                &format!("after-body-admission-{mode}"),
                account.clone(),
                "test",
            ))
            .await
            .unwrap();
        let next_claim = successor
            .claim(&next, "replacement", 100, 200)
            .await
            .unwrap();
        let replacement = successor.begin(&next_claim, request, 100).await.unwrap();
        assert!(
            store
                .begin_body(&claim, &attempt.id, &|| Ok(100))
                .await
                .is_err()
        );
        let saved = successor.operation(&handle, "send").await.unwrap().unwrap();
        assert!(saved.settled);
        assert_eq!(saved.send_count, 1);
        assert_eq!(
            successor.account(&account).await.unwrap().used,
            Amount::default()
        );
        successor
            .abort_unsent(&next_claim, &replacement.id, 100)
            .await
            .unwrap();
        release_runs(successor, &[&handle, &next]).await;
    }
}

/// A replay after proof of non-execution is unsent until the gate releases it.
async fn replay_admission_contract<S: ControlStore>(store: &S, successor: &S) {
    for mode in [
        "takeover-after-proof",
        "takeover-after-resend",
        "takeover-with-unknown-mark",
        "proof-ends",
        "saved-proof-ends",
    ] {
        let account = store
            .create_account("t", Amount::new(12, 100), None)
            .await
            .unwrap();
        let handle = store
            .start(RunSpec::new(
                "t",
                &format!("replay-admission-{mode}"),
                account.clone(),
                "test",
            ))
            .await
            .unwrap();
        let proof_ends = mode.ends_with("proof-ends");
        let lease = if proof_ends { 500 } else { 50 };
        let claim = store.claim(&handle, "worker", 10, lease).await.unwrap();
        let mut request = DispatchRequest::new(
            "send",
            OperationKind::Model,
            "test",
            json!({}),
            Amount::new(12, 1),
        );
        request.scope = Some("scope".into());
        request.recovery_until = Some(80);
        let attempt = store.begin(&claim, request, 10).await.unwrap();
        if mode == "saved-proof-ends" {
            let proof = RecoveryProof {
                bytes: b"{}".to_vec(),
                generation: "scope".into(),
                expires_at: 80,
            };
            store
                .save_model_recovery_proof(&claim, &attempt.id, proof, 10)
                .await
                .unwrap();
        } else {
            store.mark_sent(&claim, &attempt.id, 11).await.unwrap();
            if mode == "takeover-with-unknown-mark" {
                store
                    .record(
                        &claim,
                        &attempt.id,
                        ExternalResult::ambiguous(
                            AmbiguityEvidence::DispatchRecorded,
                            AmbiguityReason::RecoveryUnconfirmed,
                        ),
                        12,
                    )
                    .await
                    .unwrap();
                assert_eq!(successor.account(&account).await.unwrap().unknown, 1);
            }
            store
                .proven_unsent(&claim, &attempt.id, "scope", 12)
                .await
                .unwrap();
        }
        let sent = u32::from(mode != "saved-proof-ends")
            + u32::from(mode != "takeover-after-proof" && mode != "takeover-with-unknown-mark");
        if proof_ends {
            store
                .mark_pending_send(&claim, &attempt.id, None, 70, None)
                .await
                .unwrap();
            assert_eq!(
                store.begin_body(&claim, &attempt.id, &|| Ok(80)).await,
                Err(Error::Invalid("RECOVERY_PROOF_EXPIRED".into())),
                "{mode}"
            );
        } else {
            if mode == "takeover-after-resend" {
                store
                    .mark_pending_send(&claim, &attempt.id, None, 13, None)
                    .await
                    .unwrap();
            }
            successor.claim(&handle, "next", 60, 100).await.unwrap();
        }
        let saved = successor.operation(&handle, "send").await.unwrap().unwrap();
        assert!(saved.settled, "{mode}");
        assert!(!saved.unknown_usage, "{mode}");
        assert_eq!(saved.send_count, sent, "{mode}");
        let balance = successor.account(&account).await.unwrap();
        assert_eq!(balance.reserved, Amount::default(), "{mode}");
        assert_eq!(balance.used, Amount::default(), "{mode}");
        assert_eq!(balance.unknown, 0, "{mode}");
        release_runs(successor, &[&handle]).await;
    }
}

/// Every way a worker can lose an unreleased attempt, at the waits of a drive
/// before the body, and a store that fails once at each call of such a wait: a
/// later owner finishes the Run with one released body and the same attempt.
/// The store allows one Model and one Tool send permit.
async fn worker_handover_contract<S: ControlStore>(
    store: std::sync::Arc<S>,
    successor: std::sync::Arc<S>,
) {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Point {
        Approval,
        Preparation,
        Body,
        Proof,
        /// A proof prepared before the reservation: there is no attempt yet.
        EarlyProof,
        /// Input authorization of a saved attempt, resumed by its own claim.
        Resume,
        None,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Loss {
        Stop,
        Crash,
        Handoff,
        NoSendSlot,
        /// A crash, after which preparing the model request fails once.
        CrashThenPrepare,
        /// The given store call fails after this many successful ones.
        Fault(&'static str, u32),
    }
    struct Wait {
        point: Point,
        armed: AtomicBool,
        full: AtomicBool,
        defer: AtomicBool,
        fail_prepare: AtomicBool,
        entered: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    impl Wait {
        async fn at(&self, point: Point) {
            // Resume first needs an attempt that its dropped drive left behind.
            if point == Point::Preparation && self.defer.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                std::future::pending::<()>().await;
            }
            if point == self.point && self.armed.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.resume.notified().await;
            }
        }
    }
    /// One released body of the adapter under test or of the other port.
    async fn send(
        context: &ToolContext,
        binding: &models::ResolvedModel,
        wait: Option<&Wait>,
    ) -> Result<Usage> {
        let grant = context.managed_send.as_ref().unwrap();
        grant.authorize_tracked(context, &binding.pricing(), Amount::default())?;
        if let Some(wait) = wait {
            wait.at(Point::Body).await;
        }
        grant.begin_body().await?;
        let mut usage = Usage::measured(3, 1, 4);
        usage.model = binding.wire_model().into();
        usage.cached = Some(0);
        usage.quantities.insert(models::CACHE_WRITE.into(), 0);
        binding.pricing().record_cost(&mut usage);
        Ok(usage)
    }
    struct Model {
        binding: models::ResolvedModel,
        kind: OperationKind,
        wait: Arc<Wait>,
        bodies: Arc<AtomicU64>,
        called: Arc<AtomicBool>,
    }
    impl ModelPort for Model {
        fn limits(&self) -> ModelLimits {
            ModelLimits {
                model: self.binding.id().into(),
                price: None,
                ..crate::FakeModel::default().limits()
            }
        }
        fn pricing_snapshot(&self, _: &str) -> Option<models::PricingSnapshot> {
            Some(self.binding.pricing())
        }
        fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64> {
            crate::FakeModel::default().input_upper_bound(request)
        }
        async fn prepare_request(
            &self,
            _: &RunRecord,
            request: ModelRequest,
        ) -> Result<PreparedModelRequest> {
            if self.wait.fail_prepare.swap(false, Ordering::SeqCst) {
                return Err(Error::TransientStorage);
            }
            PreparedModelRequest::text(request)
        }
        fn recovery(&self) -> Option<(String, u64)> {
            matches!(self.wait.point, Point::Proof | Point::EarlyProof)
                .then(|| ("scope".into(), 100_000))
        }
        fn requires_recovery_preparation(&self) -> bool {
            matches!(self.wait.point, Point::Proof | Point::EarlyProof)
        }
        async fn prepare_recovery(
            &self,
            _: &PreparationContext,
            _: &serde_json::Value,
        ) -> Result<Option<RecoveryProof>> {
            self.wait.at(self.wait.point).await;
            Ok(Some(RecoveryProof {
                bytes: b"{}".to_vec(),
                generation: "scope".into(),
                expires_at: 500_000,
            }))
        }
        async fn invoke(
            &self,
            context: &ToolContext,
            _: PreparedModelRequest,
        ) -> Result<ExternalResult> {
            let target = self.kind == OperationKind::Model;
            let usage = send(context, &self.binding, target.then_some(&*self.wait)).await?;
            if target {
                self.bodies.fetch_add(1, Ordering::SeqCst);
            }
            let reply = if target || self.called.swap(true, Ordering::SeqCst) {
                crate::FakeModel::decision(json!({"decision":"keep"}))
            } else {
                crate::FakeModel::calls(vec![ToolCall {
                    id: "job".into(),
                    name: "job".into(),
                    arguments: json!({}),
                }])
            };
            Ok(ExternalResult::Applied {
                physical_evidence: None,
                output: serde_json::to_value(reply).unwrap(),
                usage,
                external_id: None,
            })
        }
        async fn lookup(&self, _: &ToolContext, _: PreparedModelRequest) -> Result<Lookup> {
            panic!("an unsent attempt must not need lookup")
        }
    }
    struct Job {
        binding: models::ResolvedModel,
        wait: Arc<Wait>,
        bodies: Arc<AtomicU64>,
    }
    impl Tool for Job {
        fn descriptor(&self) -> ToolDescriptor {
            let mut tool = crate::BusinessTool::new("job").descriptor();
            tool.timeout = 100_000;
            tool.retry.max_elapsed = 100_000;
            tool.reserve = Amount::new(100, 1_000);
            tool
        }
        fn pricing_snapshot(&self) -> Option<models::PricingSnapshot> {
            Some(self.binding.pricing())
        }
        async fn authorize_input(&self, _: &RunRecord, _: &serde_json::Value) -> Result<()> {
            self.wait.at(Point::Resume).await;
            Ok(())
        }
        fn requires_dispatch_preparation(&self) -> bool {
            true
        }
        async fn prepare_dispatch(&self, _: &ToolContext, _: &serde_json::Value) -> Result<()> {
            self.wait.at(Point::Preparation).await;
            // Stands in for a preparation that finds no free send permit.
            if self.wait.full.swap(false, Ordering::SeqCst) {
                return Err(Error::Backpressure);
            }
            Ok(())
        }
        async fn invoke(
            &self,
            context: &ToolContext,
            _: serde_json::Value,
        ) -> Result<ExternalResult> {
            let usage = send(context, &self.binding, Some(&self.wait)).await?;
            self.bodies.fetch_add(1, Ordering::SeqCst);
            Ok(ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage,
                external_id: None,
            })
        }
        async fn lookup(&self, _: &ToolContext, _: serde_json::Value) -> Result<Lookup> {
            panic!("an unsent attempt must not need lookup")
        }
    }
    struct Handover {
        kind: OperationKind,
        wait: Arc<Wait>,
        stop: DispatchStop,
    }
    impl Policy for Handover {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn dispatch_stop(&self) -> Option<DispatchStop> {
            Some(self.stop.clone())
        }
        fn approval_routes(&self, _: &RunRecord, op: &Operation, _: &str) -> Vec<ApprovalRoute> {
            let reviewed = matches!(self.wait.point, Point::Approval | Point::None);
            if reviewed && op.request.kind == self.kind {
                vec![ApprovalRoute {
                    name: "reviewer".into(),
                    timeout_ms: 100_000,
                    escalate_on_timeout: false,
                }]
            } else {
                vec![]
            }
        }
        async fn review(&self, _: ApprovalRequest) -> Option<ApprovalDecision> {
            self.wait.at(Point::Approval).await;
            Some(ApprovalDecision::AllowOnce)
        }
    }

    let binding = models::resolve("openai/gpt-6-luna", models::OperationKind::Completion).unwrap();
    let mut cases = vec![];
    for kind in [OperationKind::Model, OperationKind::Tool] {
        for point in [
            Point::Approval,
            Point::Preparation,
            Point::Body,
            Point::Proof,
            Point::EarlyProof,
            Point::Resume,
        ] {
            for loss in [Loss::Stop, Loss::Crash, Loss::Handoff, Loss::NoSendSlot] {
                // Only Tools prepare a dispatch or authorize input here, and a
                // Tool proof is prepared before there is an attempt to lose. A
                // first send holds its permit from reservation, so only the
                // dispatch preparation can report that none is free.
                let absent = match point {
                    Point::Preparation | Point::Resume => kind == OperationKind::Model,
                    Point::Proof | Point::EarlyProof => kind == OperationKind::Tool,
                    _ => false,
                };
                if !absent && (loss != Loss::NoSendSlot || point == Point::Preparation) {
                    cases.push((kind, point, loss));
                }
            }
        }
        if kind == OperationKind::Model {
            cases.push((kind, Point::Body, Loss::CrashThenPrepare));
        }
        for call in ["check", "mark_pending_send", "approval"] {
            // The calls of one Run; the loop below stops at the first unused one.
            cases.extend((0..64).map(|skip| (kind, Point::None, Loss::Fault(call, skip))));
        }
    }
    let mut exhausted = std::collections::BTreeSet::new();
    for (kind, point, loss) in cases {
        if let Loss::Fault(call, _) = loss
            && exhausted.contains(&format!("{kind:?}{call}"))
        {
            continue;
        }
        let name = format!("handover-{kind:?}-{point:?}-{loss:?}");
        let account = store
            .create_account("t", Amount::new(1_000_000, 1_000_000), None)
            .await
            .unwrap();
        let mut spec = RunSpec::new("t", &name, account.clone(), "finish");
        if point == Point::Proof {
            // Shrink finalizes the input at reservation, so the proof follows it.
            spec.budget = ReservationPolicy::Shrink {
                min_output_budget_tokens: 1,
            };
        }
        let run = store.start(spec).await.unwrap();
        let claim = store.claim(&run, "first", 0, 1_000).await.unwrap();
        let wait = Arc::new(Wait {
            point,
            armed: AtomicBool::new(!matches!(point, Point::Resume | Point::None)),
            full: AtomicBool::new(false),
            defer: AtomicBool::new(point == Point::Resume),
            fail_prepare: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            resume: tokio::sync::Notify::new(),
        });
        let bodies = Arc::new(AtomicU64::new(0));
        let called = Arc::new(AtomicBool::new(false));
        let clock = crate::TestClock::default();
        let runtime = |store: Arc<S>, stop: DispatchStop| Runtime {
            store: Arc::new(crate::faulty::Faulty::new(store)),
            model: Model {
                binding: binding.clone(),
                kind,
                wait: wait.clone(),
                bodies: bodies.clone(),
                called: called.clone(),
            },
            tools: vec![Job {
                binding: binding.clone(),
                wait: wait.clone(),
                bodies: bodies.clone(),
            }],
            policy: Handover {
                kind,
                wait: wait.clone(),
                stop,
            },
            clock: clock.clone(),
            validator: Arc::new(crate::DecisionValidator::default()),
            finalizer: Arc::new(crate::DecisionFinalizer),
        };
        let stop = DispatchStop::default();
        let first = runtime(store.clone(), stop.clone());
        if point == Point::Resume {
            tokio::select! {
                biased;
                () = wait.entered.notified() => {}
                result = first.drive_claimed(&claim, &|| false) => panic!("{name}: {result:?}"),
            }
            wait.armed.store(true, Ordering::SeqCst);
        }
        let next = if let Loss::Fault(call, skip) = loss {
            *first.store.fault.lock().unwrap() = Some((call, skip));
            let result = first.drive_claimed(&claim, &|| false).await;
            if first.store.fault.lock().unwrap().is_some() {
                exhausted.insert(format!("{kind:?}{call}"));
            }
            match result {
                Ok(done) if done.state == RunState::Terminal(Terminal::Succeeded) => {
                    release_runs(successor.as_ref(), &[&run]).await;
                    continue;
                }
                Ok(done) => assert!(
                    !matches!(done.state, RunState::Terminal(_)),
                    "{name}: {done:?}"
                ),
                Err(error) => assert_eq!(error, Error::TransientStorage, "{name}"),
            }
            None
        } else {
            let drive = first.drive_claimed(&claim, &|| false);
            tokio::pin!(drive);
            tokio::select! {
                biased;
                () = wait.entered.notified() => {}
                result = &mut drive => panic!("{name} never waited: {result:?}"),
            }
            match loss {
                Loss::Stop => {
                    stop.request();
                    drive.await.unwrap();
                    None
                }
                // Dropped at the end of this block, without any further step.
                Loss::Crash | Loss::CrashThenPrepare => None,
                Loss::Handoff => {
                    clock.set(1_000);
                    let next = successor.claim(&run, "second", 1_000, 1_000).await.unwrap();
                    assert!(drive.await.is_err(), "{name}");
                    Some(next)
                }
                Loss::NoSendSlot => {
                    wait.full.store(true, Ordering::SeqCst);
                    wait.resume.notify_one();
                    drive.await.unwrap();
                    None
                }
                Loss::Fault(..) => unreachable!("handled above"),
            }
        };
        clock.set(1_000);
        let next = match next {
            Some(next) => next,
            None => successor.claim(&run, "second", 1_000, 1_000).await.unwrap(),
        };
        let expected = match loss {
            Loss::Stop => Some("WORKER_STOPPED_BEFORE_SEND"),
            Loss::Crash | Loss::CrashThenPrepare | Loss::Handoff => {
                Some("CLAIM_EXPIRED_BEFORE_SEND")
            }
            Loss::NoSendSlot => Some("NO_SEND_SLOT_BEFORE_SEND"),
            Loss::Fault(..) => None,
        };
        let mut lost = None;
        if let Some(expected) = expected.filter(|_| point != Point::EarlyProof) {
            let released: Vec<_> = successor
                .list_operations(&run)
                .await
                .unwrap()
                .into_iter()
                .filter(Operation::released_by_worker)
                .collect();
            let [released] = released.as_slice() else {
                panic!("{name}: {released:?}");
            };
            assert!(
                matches!(&released.result, Some(ExternalResult::Failed { code, .. }) if code == expected),
                "{name}: {released:?}"
            );
            lost = Some(released.id.clone());
        }
        let last = runtime(successor.clone(), DispatchStop::default());
        if loss == Loss::CrashThenPrepare && kind == OperationKind::Model {
            wait.fail_prepare.store(true, Ordering::SeqCst);
            assert_eq!(
                last.drive_claimed(&next, &|| false).await,
                Err(Error::TransientStorage),
                "{name}"
            );
        }
        let done = last.drive_claimed(&next, &|| false).await.unwrap();
        assert_eq!(
            done.state,
            RunState::Terminal(Terminal::Succeeded),
            "{name}"
        );
        assert_eq!(bodies.load(Ordering::SeqCst), 1, "{name}");
        let operations = successor.list_operations(&run).await.unwrap();
        assert!(operations.iter().all(|op| op.settled), "{name}");
        let mut attempts: Vec<_> = operations
            .iter()
            .filter(|op| op.request.kind == kind)
            .collect();
        let [sent] = attempts.as_slice() else {
            panic!("{name}: {attempts:?}");
        };
        assert_eq!(sent.request.attempt, 1, "{name}");
        assert!(lost.is_none_or(|id| id == sent.id), "{name}");
        assert_eq!(sent.state, OperationState::Applied, "{name}");
        attempts.clear();
        let balance = successor.account(&account).await.unwrap();
        assert_eq!(balance.reserved, Amount::default(), "{name}");
        assert_eq!(balance.unknown, 0, "{name}");
        // One settlement per released body: a Tool Run also has two model turns.
        let sends = if kind == OperationKind::Tool { 3 } else { 1 };
        assert_eq!(balance.used.tokens, 4 * sends, "{name}");
        successor
            .release_slot(&format!("active:{}:{}", run.tenant, run.id))
            .await
            .unwrap();
    }
}

/// Releases of one attempt are bounded: the one after the last is final.
async fn release_limit_contract<S: ControlStore>(store: &S) {
    let account = store
        .create_account("t", Amount::new(12, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "release-limit",
            account.clone(),
            "finish",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 0, 1_000).await.unwrap();
    let request = DispatchRequest::new(
        "call",
        OperationKind::Tool,
        "job",
        json!({}),
        Amount::new(12, 1),
    );
    for release in 0..=MAX_RELEASES {
        let op = store.begin(&claim, request.clone(), 1).await.unwrap();
        assert_eq!(op.releases, release);
        store
            .abort_unsent_at_limit(&claim, &op.id, 1, CloseReason::WorkerStopped)
            .await
            .unwrap();
        let closed = store.operation(&run, "call").await.unwrap().unwrap();
        assert_eq!(closed.released_by_worker(), release < MAX_RELEASES);
    }
    let last = store.begin(&claim, request, 1).await.unwrap();
    assert!(
        matches!(&last.result, Some(ExternalResult::Failed { code, .. }) if code == "RELEASE_LIMIT"),
        "{last:?}"
    );
    assert_eq!(
        store.account(&account).await.unwrap().reserved,
        Amount::default()
    );
    store
        .release_slot(&format!("active:{}:{}", run.tenant, run.id))
        .await
        .unwrap();
}

/// The public call admits a released attempt again under its own number, and
/// nothing the former owner still does reaches the new admission.
async fn readmission_contract<S: ControlStore>(
    store: std::sync::Arc<S>,
    successor: std::sync::Arc<S>,
) {
    use std::sync::Arc;

    struct Stop(DispatchStop);
    impl Policy for Stop {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
        fn dispatch_stop(&self) -> Option<DispatchStop> {
            Some(self.0.clone())
        }
    }
    let applied = || ExternalResult::Applied {
        physical_evidence: None,
        output: json!({}),
        usage: Usage::measured(0, 0, 0),
        external_id: None,
    };
    let runtime = |store: Arc<S>, stop: DispatchStop, clock: crate::TestClock| Runtime {
        store,
        model: crate::FakeModel::default(),
        tools: Vec::<crate::BusinessTool>::new(),
        policy: Stop(stop),
        clock,
        validator: Arc::new(crate::DecisionValidator::default()),
        finalizer: Arc::new(crate::DecisionFinalizer),
    };
    for (kind, crash, admit_first) in [
        (OperationKind::Tool, false, false),
        (OperationKind::Tool, true, false),
        (OperationKind::Tool, true, true),
        (OperationKind::Sandbox, false, false),
        (OperationKind::Sandbox, true, true),
    ] {
        let name = format!("readmission-{kind:?}-{crash}-{admit_first}");
        let account = store
            .create_account("t", Amount::new(100, 100), None)
            .await
            .unwrap();
        let run = store
            .start(RunSpec::new("t", &name, account.clone(), "finish"))
            .await
            .unwrap();
        let clock = crate::TestClock::default();
        let old = store.claim(&run, "first", 0, 1_000).await.unwrap();
        let mut request = DispatchRequest::new("call", kind, "job", json!({}), Amount::new(12, 1));
        // A recovery period that has passed by the time the attempt continues.
        request.recovery_until = Some(900);
        if crash {
            let op = store.begin(&old, request.clone(), 0).await.unwrap();
            store
                .mark_pending_send(&old, &op.id, None, 0, None)
                .await
                .unwrap();
        } else {
            let stop = DispatchStop::default();
            stop.request();
            let stopped = runtime(store.clone(), stop, clock.clone())
                .dispatch(
                    &old,
                    request.clone(),
                    "test",
                    |_| async { panic!("a stopped worker must not send") },
                    |_| async { panic!("an unsent attempt must not need lookup") },
                )
                .await;
            assert_eq!(stopped, Err(Error::WorkerStopping), "{name}");
        }
        clock.set(1_000);
        let next = successor.claim(&run, "second", 1_000, 1_000).await.unwrap();
        let released = successor.operation(&run, "call").await.unwrap().unwrap();
        assert!(released.released_by_worker(), "{name}: {released:?}");
        if admit_first {
            let mut again = released.request.clone();
            again.recovery_until = Some(1_900);
            let admitted = successor.begin(&next, again, 1_000).await.unwrap();
            assert_eq!(admitted.id, released.id, "{name}");
            assert!(admitted.is_unsent_intent(), "{name}: {admitted:?}");
            assert!(
                store
                    .begin_body(&old, &released.id, &|| Ok(1_000))
                    .await
                    .is_err(),
                "{name}"
            );
            assert!(
                store
                    .record(&old, &released.id, applied(), 1_000)
                    .await
                    .is_err(),
                "{name}"
            );
            assert!(
                store
                    .abort_unsent_at_limit(&old, &released.id, 1_000, CloseReason::WorkerStopped)
                    .await
                    .is_err(),
                "{name}"
            );
            assert_eq!(
                successor.account(&account).await.unwrap().reserved.tokens,
                12,
                "{name}"
            );
        }
        let result = runtime(successor.clone(), DispatchStop::default(), clock.clone())
            .dispatch(
                &next,
                request,
                "test",
                |_| async { Ok(applied()) },
                |_| async { panic!("an unsent attempt must not need lookup") },
            )
            .await;
        assert_eq!(result, Ok(applied()), "{name}");
        let operations = successor.list_operations(&run).await.unwrap();
        let [sent] = operations.as_slice() else {
            panic!("{name}: {operations:?}");
        };
        assert_eq!(
            (sent.id.as_str(), sent.request.attempt),
            (released.id.as_str(), 1)
        );
        assert!(sent.settled, "{name}");
        assert_eq!(
            successor.account(&account).await.unwrap().reserved,
            Amount::default(),
            "{name}"
        );
    }
}

async fn compaction_limit_failure<S: ControlStore>(store: std::sync::Arc<S>, successor: &S) {
    use crate::{
        BusinessTool, DecisionFinalizer, DecisionValidator, FakeModel, FakePolicy, TestClock,
    };
    use runtrell::data::{Access, DataStore, Namespace, StoragePolicy};
    use std::sync::Arc;

    let account = store
        .create_account("t", Amount::new(12, 100), None)
        .await
        .unwrap();
    let run = store
        .start(RunSpec::new(
            "t",
            "compaction-limit-error",
            account.clone(),
            "test",
        ))
        .await
        .unwrap();
    let claim = store.claim(&run, "worker", 10, 100).await.unwrap();
    let revision = store.get(&run).await.unwrap().revision;
    store
        .checkpoint(
            &claim,
            revision,
            Checkpoint {
                schema: 1,
                revision,
                payload: json!({"repair_policy": {"max_elapsed": 1}}),
                messages: vec![],
                cursor: 0,
            },
            10,
        )
        .await
        .unwrap();
    let request = DispatchRequest::new(
        "summary",
        OperationKind::Compaction,
        "fake",
        json!(null),
        Amount::new(12, 1),
    );
    store.begin(&claim, request.clone(), 10).await.unwrap();
    let clock = TestClock::default();
    clock.set(10);
    let rt = Runtime {
        store,
        model: FakeModel::default(),
        tools: Vec::<BusinessTool>::new(),
        policy: FakePolicy::default(),
        clock,
        validator: Arc::new(DecisionValidator::default()),
        finalizer: Arc::new(DecisionFinalizer),
    };
    let data = DataStore::memory(StoragePolicy::default());
    let access = Access::owner(Namespace {
        owner: run.clone(),
        agent: "main".into(),
    });
    assert!(matches!(
        rt.compact_context(&claim, &data, &access, "summary").await,
        Err(Error::Unsupported(_))
    ));
    let saved = successor.operation(&run, "summary").await.unwrap().unwrap();
    assert!(saved.settled);
    assert_eq!(saved.send_count, 0);
    let balance = successor.account(&account).await.unwrap();
    assert_eq!(balance.reserved, Amount::default());
    assert_eq!(balance.used, Amount::default());

    let next = successor
        .start(RunSpec::new(
            "t",
            "after-compaction-limit-error",
            account,
            "test",
        ))
        .await
        .unwrap();
    let next_claim = successor
        .claim(&next, "replacement", 10, 100)
        .await
        .unwrap();
    let next = successor.begin(&next_claim, request, 10).await.unwrap();
    successor
        .abort_unsent(&next_claim, &next.id, 10)
        .await
        .unwrap();
}

struct CompletionRace<S> {
    store: Arc<S>,
    claim: Claim,
    operation: String,
    result: ExternalResult,
    settle_in_finalizer: bool,
    finalizer_started: std::sync::atomic::AtomicBool,
}

impl<S: ControlStore> CompletionRace<S> {
    fn settle(&self) -> Result<()> {
        let recorded = tokio::runtime::Handle::current().block_on(self.store.record(
            &self.claim,
            &self.operation,
            self.result.clone(),
            0,
        ));
        if matches!(
            self.result.usage_outcome(),
            UsageOutcome::Unresolved {
                reason: UsageIssue::Missing,
                ..
            }
        ) {
            assert_eq!(recorded, Err(Error::UsageUnknown));
            return Ok(());
        }
        recorded
    }
}

impl<S: ControlStore> Validator for CompletionRace<S> {
    fn validate(
        &self,
        run: &RunRecord,
        candidate: &serde_json::Value,
    ) -> Result<ValidationReceipt> {
        if !self.settle_in_finalizer {
            self.settle()?;
        }
        DecisionValidator::default().validate(run, candidate)
    }
}

impl<S: ControlStore> Finalizer for CompletionRace<S> {
    fn finalize(
        &self,
        run: &RunRecord,
        candidate: serde_json::Value,
        receipt: ValidationReceipt,
    ) -> Result<Completion> {
        self.finalizer_started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            self.settle_in_finalizer,
            "finalizer started after the ancestor stopped admitting completion"
        );
        self.settle()?;
        crate::DecisionFinalizer.finalize(run, candidate, receipt)
    }
}

pub async fn rechecks_ancestor_after_validation_before_finalizer<S: ControlStore + 'static>(
    store: Arc<S>,
) {
    for settle_in_finalizer in [false, true] {
        for (case, usage) in [
            ("tokens", Usage::measured(96, 0, 1)),
            ("cost", Usage::measured(1, 0, 96)),
            ("unknown", Usage::default()),
        ] {
            let label = format!("{case}-{settle_in_finalizer}");
            let parent = store
                .create_account("tenant", Amount::new(100, 100), None)
                .await
                .unwrap();
            let child = store
                .create_account("tenant", Amount::new(100, 100), Some(parent.clone()))
                .await
                .unwrap();
            let running = store
                .start(RunSpec::new("tenant", &label, child, "judge"))
                .await
                .unwrap();
            let claim = store.claim(&running, "worker", 0, 100).await.unwrap();
            let sibling = store
                .start(RunSpec::new(
                    "tenant",
                    &format!("{label}-sibling"),
                    parent.clone(),
                    "judge",
                ))
                .await
                .unwrap();
            let sibling = store.claim(&sibling, "sibling", 0, 100).await.unwrap();
            let request = DispatchRequest::new(
                "settlement",
                OperationKind::Tool,
                "tool",
                json!({}),
                Amount::new(75, 75),
            );
            let op = store.begin(&sibling, request, 0).await.unwrap();
            if case == "unknown" {
                expect_operations(
                    &sibling.run,
                    [OutcomeException {
                        operator_action: true,
                        ..OutcomeException::unresolved_usage(
                            "settlement",
                            OperationKind::Tool,
                            OperationState::Applied,
                            UsageIssue::Missing,
                        )
                    }],
                );
            }
            let result = ExternalResult::Applied {
                physical_evidence: None,
                output: json!({}),
                usage,
                external_id: None,
            };
            let race = Arc::new(CompletionRace {
                store: store.clone(),
                claim: sibling,
                operation: op.id,
                result,
                settle_in_finalizer,
                finalizer_started: std::sync::atomic::AtomicBool::new(false),
            });
            let rt = Runtime {
                store: store.clone(),
                model: FakeModel::scripted(vec![FakeModel::decision(json!({"decision":"done"}))]),
                tools: Vec::<BusinessTool>::new(),
                policy: FakePolicy::default(),
                clock: TestClock::default(),
                validator: race.clone(),
                finalizer: race.clone(),
            };
            let record = rt.drive(&claim).await.unwrap();
            assert_eq!(
                race.finalizer_started
                    .load(std::sync::atomic::Ordering::SeqCst),
                settle_in_finalizer
            );
            assert!(record.completion.is_none());
            let parent_account = store.account(&parent).await.unwrap();
            assert_eq!(
                parent_account.used,
                match case {
                    "tokens" => Amount::new(100, 5),
                    "cost" => Amount::new(5, 100),
                    _ => Amount::new(4, 4),
                }
            );
            assert_eq!(
                parent_account.admission(true),
                Err(if case == "unknown" {
                    Error::UsageUnknown
                } else {
                    Error::BudgetAtLimit
                }),
            );
            assert!(!matches!(
                record.state,
                RunState::Terminal(Terminal::Succeeded)
            ));
        }
    }
}
