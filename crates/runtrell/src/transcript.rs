// SPDX-License-Identifier: Apache-2.0
//! Shared control-store rules for terminal transcript purge.
use crate::*;
use serde_json::{Value, json};

impl TranscriptPolicy {
    #[doc(hidden)]
    pub fn purges_success(self) -> bool {
        self != Self::Retain
    }
}

impl RunSpec {
    #[doc(hidden)]
    pub fn clear_transcript(&mut self) {
        self.input.clear();
        self.images.clear();
        self.continuation.instruction.clear();
        self.completion.output_schema = None;
        for phase in &mut self.phases {
            phase.completion.output_schema = None;
        }
    }
}

impl RunRecord {
    pub fn transcript_purged(&self) -> bool {
        self.purge_marker().is_some()
    }
    fn purge_marker(&self) -> Option<&Value> {
        match &self.state {
            RunState::Terminal(Terminal::Succeeded) if self.spec.transcript.purges_success() => {}
            RunState::Terminal(terminal)
                if !matches!(terminal, Terminal::Succeeded | Terminal::StorageByteLimit)
                    && self.spec.transcript == TranscriptPolicy::PurgeOnTerminal => {}
            _ => return None,
        }
        self.checkpoint.as_ref()?.payload.get("transcript_purge")
    }
    #[doc(hidden)]
    pub fn unsuccessful_purge_candidate(&self) -> bool {
        self.spec.transcript == TranscriptPolicy::PurgeOnTerminal
            && matches!(&self.state, RunState::Terminal(terminal)
                if !matches!(terminal, Terminal::Succeeded | Terminal::StorageByteLimit))
            && self.child_ready()
            && self.pending_phase().is_none()
    }

    #[doc(hidden)]
    pub fn purge_transcript(&mut self, request: String, completion: Option<(&Completion, u64)>) {
        self.spec.clear_transcript();
        if let Some(phase) = &mut self.phase {
            for seal in &mut phase.seals {
                seal.output = Value::Null;
                seal.receipt.diagnostics.clear();
            }
        }
        self.output = None;
        self.receipt = None;
        let mut marker = json!({"request": request});
        if let Some((completion, now)) = completion {
            marker["completion"] = json!(digest(&json!(completion)));
            marker["at"] = json!(now);
        }
        self.checkpoint = Some(Checkpoint {
            schema: 1,
            revision: self.revision,
            cursor: self.checkpoint.as_ref().map_or(0, |cp| cp.cursor),
            messages: vec![],
            payload: json!({"transcript_purge": marker}),
        });
    }

    #[doc(hidden)]
    pub fn matches_purged_request(&self, spec: &RunSpec) -> bool {
        if let Some(original) = self.phase_request_digest() {
            return digest(&json!(spec)) == original;
        }
        self.purge_marker()
            .is_some_and(|marker| marker["request"] == digest(&json!(spec)))
    }
    #[doc(hidden)]
    pub fn matches_completion(&self, completion: &Completion) -> bool {
        self.completion.as_ref() == Some(&completion.id)
            && if let Some(marker) = self.purge_marker() {
                marker["completion"] == digest(&json!(completion))
            } else {
                self.output.as_ref() == Some(&completion.output)
                    && self.receipt.as_ref() == Some(&completion.receipt)
            }
    }
    #[doc(hidden)]
    pub fn confirm_completion(
        &mut self,
        completion: Completion,
        request_digest: Option<String>,
        now: u64,
    ) {
        if let Some(request) = request_digest {
            self.purge_transcript(request, Some((&completion, now)));
        } else {
            self.output = Some(completion.output);
            self.receipt = Some(completion.receipt);
        }
        self.state = RunState::Terminal(Terminal::Succeeded);
        self.completion = Some(completion.id);
        self.revision += 1;
    }
}

impl Operation {
    #[doc(hidden)]
    pub fn transcript_purge_ready(&self) -> bool {
        self.settled
            && !self.unknown_usage
            && (matches!(self.state, OperationState::Applied | OperationState::Failed)
                || self.is_superseded_unknown_model())
    }

    #[doc(hidden)]
    pub fn clear_transcript(&mut self) {
        // A child admission stores only the fingerprint needed for idempotence.
        if self.request.kind != OperationKind::ChildRun {
            self.request.input = Value::Null;
        }
        self.request.recovery_proof = None;
        if let Some(result) = &mut self.result {
            result.clear_transcript(self.request.kind == OperationKind::ChildRun);
        }
        for usage in &mut self.usage_observations {
            usage.clear_transcript();
        }
        if let Some(recovery) = &mut self.recovery {
            recovery.previous.clear_transcript();
            recovery.settled.clear_transcript();
        }
        self.unsettled_result = None;
    }
}

impl ExternalResult {
    #[doc(hidden)]
    pub fn clear_transcript(&mut self, keep_child_identity: bool) {
        match self {
            Self::Applied {
                physical_evidence,
                output,
                usage,
                ..
            } => {
                *physical_evidence = None;
                if !keep_child_identity {
                    *output = Value::Null;
                }
                usage.clear_transcript();
            }
            Self::Failed {
                physical_evidence,
                usage,
                code,
                repair_hint,
                provider_diagnostic,
                ..
            } => {
                *physical_evidence = None;
                code.clear();
                *repair_hint = None;
                *provider_diagnostic = None;
                usage.clear_transcript();
            }
            Self::Ambiguous(_) => self.clear_ambiguity_diagnostic(),
            _ => {}
        }
    }
}

impl Usage {
    #[doc(hidden)]
    pub fn clear_transcript(&mut self) {
        if let Some(svg) = &mut self.svg_usage {
            let reported = &svg.reported;
            svg.reported = if reported.is_object() {
                let mut clean = serde_json::Map::new();
                clean.insert(
                    "model".into(),
                    match (&svg.model, reported.get("model")) {
                        (Some(model), Some(Value::String(actual))) if actual == model => {
                            json!(model)
                        }
                        _ => Value::Bool(false),
                    },
                );
                for field in [
                    "input_tokens",
                    "output_tokens",
                    "reasoning_tokens",
                    "total_tokens",
                ] {
                    let value = match reported.get(field) {
                        None | Some(Value::Null) => Value::Null,
                        Some(value) if value.as_u64().is_some() => value.clone(),
                        _ => Value::Bool(false),
                    };
                    clean.insert(field.into(), value);
                }
                Value::Object(clean)
            } else {
                Value::Null
            };
        }
    }
}
