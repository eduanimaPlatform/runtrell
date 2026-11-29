// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]
//! Optional, single-send ModelPort implementations. See docs/design/providers.md.
//!
//! Managed OpenAI Responses input-count failures use `INPUT_TOKEN_COUNT_UNAVAILABLE`.
//! The attempt settles at zero with a pre-send diagnostic containing the count
//! endpoint's HTTP status and safe error identifiers, or a local failure class
//! in `provider_code`. The send certainty applies to inference.
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
use runtrell::attachments::AttachmentResolver;
pub use runtrell::models;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
mod connect;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
pub use connect::*;
use runtrell::ModelLimits;
pub use runtrell::images::{ImageLimits, ImageSizePolicy};
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
use runtrell::{RetryPolicy, RunHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
use std::sync::Arc;

/// Kept out of Debug, Display and all adapter error messages.
#[derive(Clone)]
pub struct ApiKey(String, Option<OpenRouterPayer>);
impl ApiKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into(), None)
    }

    /// Attest the billing configuration of the workspace owning this key.
    pub fn openrouter(value: impl Into<String>, payer: OpenRouterPayer) -> Self {
        Self(value.into(), Some(payer))
    }
}
/// Billing configuration the host has restricted the credential to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenRouterPayer {
    /// No BYOK credentials can serve this binding in the key's workspace.
    Credits,
    /// Fallback is disabled for the upstream credential, which uses the public SKU and rates.
    Byok,
}
impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _ = (&self.0, self.1);
        f.write_str("ApiKey([REDACTED])")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterSupport {
    pub input: bool,
    pub cached: bool,
    pub output: bool,
    pub reasoning: bool,
    pub image_input: bool,
    pub image_output: bool,
    pub cached_image_input: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub limits: ModelLimits,
    pub json_schema: bool,
    pub tool_calling: bool,
    pub parallel_tool_calls: bool,
    pub images: ImageCapabilities,
    pub documents: DocumentCapabilities,
    pub counters: CounterSupport,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageCapabilities {
    pub input: bool,
    pub generation: bool,
    pub reference_edit: bool,
    pub mask_edit: bool,
    #[serde(default)]
    pub svg_generation: bool,
    #[serde(default)]
    pub svg_model_selection: bool,
    /// Exact host-declared size support for each enabled action and selected model.
    #[serde(default)]
    pub generation_size: Option<ImageSizePolicy>,
    #[serde(default)]
    pub reference_edit_size: Option<ImageSizePolicy>,
    #[serde(default)]
    pub svg_generation_size: Option<ImageSizePolicy>,
    /// Host-verified author-model rates; never inferred from the image model price.
    #[serde(default)]
    pub svg_author_prices: Vec<runtrell::SvgAuthorPrice>,
    /// Exact response model names the host declares as the same billed model as
    /// `limits.model` (provider snapshot or alias names). A response naming any other
    /// model is not priced.
    #[serde(default)]
    pub response_model_aliases: Vec<String>,
}
impl ImageCapabilities {
    pub fn size_policy(&self, action: runtrell::images::ImageAction) -> Option<ImageSizePolicy> {
        match action {
            runtrell::images::ImageAction::Generate => self.generation_size.clone(),
            runtrell::images::ImageAction::Edit => self.reference_edit_size.clone(),
            runtrell::images::ImageAction::SvgGenerate => self.svg_generation_size.clone(),
            runtrell::images::ImageAction::MaskEdit => None,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentTransports {
    pub url: bool,
    pub inline_bytes: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentCapabilities {
    pub pdf: DocumentTransports,
    pub image: DocumentTransports,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentLimits {
    pub max_inputs: usize,
    pub max_total_bytes: u64,
}
impl Default for DocumentLimits {
    fn default() -> Self {
        Self {
            max_inputs: 4,
            max_total_bytes: 8 * 1024 * 1024,
        }
    }
}
/// Counter relationships are runtime Usage invariants, independent of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageRelation {
    SubsetOfInput,
    SubsetOfOutput,
    IntersectionOfCachedAndImageInput,
}
impl Capabilities {
    pub fn usage_relations(&self) -> [(&'static str, UsageRelation); 5] {
        [
            ("cached", UsageRelation::SubsetOfInput),
            ("image_input", UsageRelation::SubsetOfInput),
            ("reasoning", UsageRelation::SubsetOfOutput),
            ("image_output", UsageRelation::SubsetOfOutput),
            (
                "cached_image_input",
                UsageRelation::IntersectionOfCachedAndImageInput,
            ),
        ]
    }
    pub fn result_lookup(&self) -> Option<&'static str> {
        None
    }
    pub fn idempotency_scope(&self) -> Option<&'static str> {
        None
    }
}

#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
#[derive(Clone)]
pub(crate) struct Config {
    pub endpoint: String,
    #[cfg(test)]
    pub key: ApiKey,
    pub capabilities: Capabilities,
    /// Pinned model retry bounds. The host includes this in its Run configuration identity.
    pub retry_policy: RetryPolicy,
    pub run: RunHandle,
    pub session: Option<String>,
    pub input_token_upper_bound: u64,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub image_limits: ImageLimits,
    pub document_limits: DocumentLimits,
    pub attachment_resolver: Option<Arc<dyn AttachmentResolver>>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestOptions {
    pub json_schema: Option<Value>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Completed,
    MaxTokens,
    ContentFilter,
    ToolCall,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    Absent,
    Partial,
    TotalsReported,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Authentication,
    InvalidRequest,
    RateLimit,
    Retryable,
    SpendingLimit,
    Unclassified,
    Redirect,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub class: ErrorClass,
    pub status: u16,
    pub retry_after: Option<String>,
}

#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
mod adapter;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
mod documents;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
pub use adapter::*;
#[cfg(feature = "gemini")]
mod images;
#[cfg(feature = "gemini")]
pub use images::GeminiImages;
#[cfg(feature = "openai")]
mod openai_images;
#[cfg(feature = "openai")]
pub use openai_images::OpenAiImages;
#[cfg(feature = "openai")]
mod openai_images_usage;
#[cfg(all(test, feature = "openai"))]
pub(crate) use openai_images_usage::recovery_for_stored_usage as recovery_for_stored_openai_images_usage;
#[cfg(any(feature = "openai", feature = "gemini", feature = "openrouter"))]
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("endpoint", &"[PROVIDER ENDPOINT]")
            .field("run", &self.run)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn api_key_debug_redacts_even_in_containers_and_clones() {
        let key = ApiKey::new("FAKE-SECRET-NEVER-PRINT");
        let output = format!("{:?}", Some(vec![key.clone(), key]));
        assert!(!output.contains("FAKE-SECRET-NEVER-PRINT"));
        assert!(output.contains("[REDACTED]"));
    }
}

#[cfg(test)]
#[path = "../tests/http.rs"]
mod http_fixtures;
#[cfg(all(test, feature = "openai"))]
#[path = "../tests/openai_images_usage.rs"]
mod images_usage_fixtures;
