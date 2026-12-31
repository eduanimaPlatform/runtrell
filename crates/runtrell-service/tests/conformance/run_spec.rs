// SPDX-License-Identifier: Apache-2.0
use runtrell::{
    CompactionPolicy, CompletionMode, CompletionPolicy, ContinuationPolicy, PhaseConfig,
    ReservationPolicy, RunHandle, RunSpec, SchedulingPolicy, TranscriptPolicy, Trigger,
    attachments::PageRange,
    data::{ArtifactRef, DataClass, FileVersion, Namespace},
    images::{ImageReference, PdfSelectionSource},
};
use serde_json::{Value, json};
use std::num::NonZeroU64;

// Explicit literals keep the SQL inventory test in sync with the runtime types.
pub(super) fn complete(account: String) -> RunSpec {
    let namespace = Namespace {
        owner: RunHandle {
            tenant: "tenant".into(),
            id: "origin".into(),
        },
        agent: "agent".into(),
    };
    let file = FileVersion {
        path: "file".into(),
        revision: 1,
        hash: "digest".into(),
        bytes: 1,
        media_type: Some("image/png".into()),
    };
    let artifact = ArtifactRef {
        owner: namespace.clone(),
        id: "artifact".into(),
        revision: 1,
        hash: "digest".into(),
        bytes: 1,
        manifest: vec![file.clone()],
        retention_until: 1,
        class: DataClass::Intermediate,
        media_type: "image/png".into(),
    };
    let completion = CompletionPolicy {
        mode: CompletionMode::ValidatedAck,
        validation_tool: Some("validate".into()),
        output_schema: Some(json!({"type":"object","example":1.5})),
        provider_format: false,
    };
    RunSpec {
        tenant: "tenant".into(),
        principal: "host".into(),
        request_key: "complete".into(),
        account,
        parent: None,
        session: Some("session".into()),
        context_revision: 0,
        basis_revision: 1,
        config_version: "version".into(),
        input: "input".into(),
        images: vec![
            ImageReference::Artifact(artifact.clone()),
            ImageReference::Workspace {
                namespace: namespace.clone(),
                file: file.clone(),
                mime_type: "image/png".into(),
            },
            ImageReference::PdfSelection {
                source: PdfSelectionSource::Workspace { namespace, file },
                pages: PageRange { first: 1, last: 1 },
                hash: "digest".into(),
                bytes: 1,
            },
            ImageReference::PdfSelection {
                source: PdfSelectionSource::Artifact(artifact),
                pages: PageRange { first: 1, last: 1 },
                hash: "digest".into(),
                bytes: 1,
            },
        ],
        purpose: "judgment".into(),
        deadline: Some(100),
        trigger: Trigger::Api,
        validator: "host".into(),
        validator_version: "version".into(),
        budget: ReservationPolicy::Wait { until: 100 },
        scheduling: SchedulingPolicy {
            priority: 1,
            weight: 1,
        },
        continuation: ContinuationPolicy {
            instruction: "continue".into(),
            max_continuations: Some(1),
        },
        compaction: Some(CompactionPolicy {
            min_remaining_tokens: 1,
            preserve_progress: true,
            max_without_progress: NonZeroU64::new(1),
        }),
        completion: completion.clone(),
        transcript: TranscriptPolicy::PurgeOnFailure,
        phases: ["first", "second"]
            .into_iter()
            .map(|id| PhaseConfig {
                id: id.into(),
                tools: ["tool".into()].into(),
                completion: completion.clone(),
            })
            .collect(),
        max_repeated_reads: NonZeroU64::new(1),
    }
}

pub(super) fn invalid_fields(spec: &Value) -> Vec<(String, Value)> {
    fn visit(value: &Value, path: &str, cases: &mut Vec<(String, Value)>) {
        // An output schema is arbitrary JSON.
        if path.ends_with("/output_schema") {
            return;
        }
        if !path.is_empty() {
            let wrong_type = if value.is_number() {
                json!(1.0)
            } else {
                json!(1)
            };
            cases.push((path.into(), wrong_type));
        }
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    visit(value, &format!("{path}/{key}"), cases);
                }
            }
            Value::Array(items) => {
                for (index, value) in items.iter().enumerate() {
                    visit(value, &format!("{path}/{index}"), cases);
                }
            }
            _ => {}
        }
    }

    let mut cases = Vec::new();
    visit(spec, "", &mut cases);
    cases
}
