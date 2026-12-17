// SPDX-License-Identifier: Apache-2.0
use runtrell::{assembly::*, data::ValidatorKey, memory::MemoryStore, *};
use runtrell_testkit::{DecisionFinalizer, DecisionValidator, FakeModel, block_on, runtime};
use serde_json::{Value, json};
use std::sync::Arc;

struct CandidateReview {
    candidate_hash: String,
    verdict: Value,
}

impl Validator for CandidateReview {
    fn validate(&self, run: &RunRecord, candidate: &Value) -> Result<ValidationReceipt> {
        let mut receipt = DecisionValidator::default().validate(run, candidate)?;
        receipt.validator = "quality-review".into();
        receipt.hash.clone_from(&self.candidate_hash);
        receipt.passed = self.verdict["decision"] == "supported";
        Ok(receipt)
    }
}

#[test]
fn machine_schema_and_host_rubric_review_bind_the_same_candidate() {
    block_on(async {
        let store = Arc::new(MemoryStore::default());
        let account = store
            .create_account("tenant", Amount::new(100, 100), None)
            .await
            .unwrap();
        let candidate = json!({"decision":"keep"});
        let changed = json!({"decision":"discard"});
        let schema = DecisionValidator::default().schema;
        let rubric = "Accept only a decision supported by the supplied evidence.";
        let prompt =
            json!({"rubric": rubric, "candidate": candidate, "evidence": "verified baseline"})
                .to_string();

        let target = store
            .start(RunSpec::new(
                "tenant",
                "candidate",
                account.clone(),
                "evaluate",
            ))
            .await
            .unwrap();
        let claim = store
            .claim(&target, "candidate-worker", 0, 100)
            .await
            .unwrap();
        let record = store.get(&target).await.unwrap();
        for (key, verdict) in [
            ("review-reject", "unsupported"),
            ("review-accept", "supported"),
        ] {
            let review_run = store
                .start(RunSpec::new("tenant", key, account.clone(), &prompt))
                .await
                .unwrap();
            let review_claim = store.claim(&review_run, "reviewer", 0, 100).await.unwrap();
            let model =
                FakeModel::scripted(vec![FakeModel::decision(json!({"decision": verdict}))]);
            let rt = runtime(store.clone(), model.clone(), vec![]);
            let review = rt.drive(&review_claim).await.unwrap();
            assert_eq!(review.state, RunState::Terminal(Terminal::Succeeded));
            {
                let requests = model.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                assert!(
                    requests[0]
                        .messages
                        .iter()
                        .any(|message| message.text == prompt)
                );
                assert!(requests[0].tools.is_empty());
            }
            let ops = store.list_operations(&review_run).await.unwrap();
            let [op] = ops.as_slice() else {
                panic!("expected one reviewer operation")
            };
            assert_eq!(op.request.kind, OperationKind::Model);
            assert!(op.request.reserve.tokens > 0);
            assert_eq!(op.send_count, 1);
            assert!(op.settled);

            let chain = ValidationChain {
                validators: vec![VersionedValidator {
                    key: ValidatorKey::new("quality-review", "1"),
                    validator: Arc::new(CandidateReview {
                        candidate_hash: digest(&candidate),
                        verdict: review.output.unwrap(),
                    }),
                }],
                schema: schema.clone(),
                repair: RepairPolicy::default(),
            };
            assert!(
                !chain
                    .validate(&record, &json!({"decision": 1}))
                    .unwrap()
                    .passed
            );
            assert_eq!(chain.validate(&record, &changed), Err(Error::Conflict));
            let receipt = chain.validate(&record, &candidate).unwrap();
            assert_eq!(receipt.hash, digest(&candidate));
            assert_eq!(receipt.passed, verdict == "supported");
            if receipt.passed {
                let mut completion = DecisionFinalizer
                    .finalize(&record, candidate.clone(), receipt)
                    .unwrap();
                completion.output = changed.clone();
                assert_eq!(
                    store.finalize(&claim, completion.clone(), 0).await,
                    Err(Error::Conflict)
                );
                completion.output = candidate.clone();
                store.finalize(&claim, completion, 0).await.unwrap();
            } else {
                assert!(
                    DecisionFinalizer
                        .finalize(&record, candidate.clone(), receipt)
                        .is_err()
                );
                assert!(store.get(&target).await.unwrap().output.is_none());
            }
        }
        assert_eq!(store.get(&target).await.unwrap().output, Some(candidate));
        let snapshot = store.account(&account).await.unwrap();
        assert_eq!(snapshot.used, Amount::new(8, 8));
        assert_eq!(snapshot.reserved, Amount::default());
    });
}
