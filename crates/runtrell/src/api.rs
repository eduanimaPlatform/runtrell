// SPDX-License-Identifier: Apache-2.0

use crate::{
    AccountPolicy, OwnerCommand, OwnerReceipt, PhaseConfig, PhaseInput, PhaseSeal, PhaseState,
    PreparedModelRequest, ReservationPolicy, SchedulingPolicy, SettlementRecord,
    SettlementRecovery,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("conflicting digest or revision")]
    Conflict,
    #[error("run is not under an operator hold")]
    NotHeld,
    #[error("owner generation or lease lost")]
    OwnershipLost,
    #[error("run closed")]
    Closed,
    #[error("deadline reached")]
    Deadline,
    #[error("budget at limit")]
    BudgetAtLimit,
    #[error("cannot safely reserve next call")]
    ReservationDenied,
    #[error("shared budget selection no longer covers the reservation time")]
    SelectBudgetAgain,
    #[error("no progress: {0:?}")]
    NoProgress(ProgressStop),
    #[error("usage unavailable")]
    UsageUnknown,
    #[error("price not configured")]
    PriceNotConfigured,
    #[error("permission denied")]
    PermissionDenied,
    #[error("unsupported capability: {0}")]
    Unsupported(String),
    #[error("finite queue or slots full")]
    Backpressure,
    #[error("queue wait timed out")]
    QueueTimeout,
    #[error("machine wait: {0}")]
    Pending(String),
    /// The next eligible retry time in Unix milliseconds.
    #[error("retry backoff until {until}")]
    RetryBackoff { until: u64 },
    #[error("worker is stopping")]
    WorkerStopping,
    #[error("request exceeds its byte limit")]
    RequestByteLimit,
    /// The persistence backend rejected a body write because its byte limit was reached.
    #[error("storage byte limit exceeded")]
    StorageByteLimit,
    #[error("not found")]
    NotFound,
    #[error("invalid input: {0}")]
    Invalid(String),
    /// Only input errors that the calling agent can correct. Host configuration
    /// and storage failures must not enter the repair loop.
    #[error("invalid tool input at {path}: {hint}")]
    InvalidToolInput { path: String, hint: String },
    /// A permanent or unclassified storage failure.
    #[error("storage failed")]
    Storage,
    /// A temporary storage failure. Retry only operations that are safe to replay.
    #[error("storage temporarily unavailable")]
    TransientStorage,
}
impl Error {
    /// Whether this failure before the body says nothing final about the request
    /// or the Run, so that the attempt is only released by its worker.
    ///
    /// Final are refusals, invalid input, cancellation, a terminal Run, and the
    /// deadline, retry, budget and recovery proof limits. A storage byte limit
    /// interrupts dispatch so the driver can end the Run with a body-free write.
    #[must_use]
    pub fn interrupts_dispatch(&self) -> bool {
        match self {
            Self::PermissionDenied
            | Self::Invalid(_)
            | Self::InvalidToolInput { .. }
            | Self::Unsupported(_)
            | Self::RequestByteLimit
            | Self::Closed
            | Self::Deadline
            | Self::BudgetAtLimit
            | Self::ReservationDenied
            | Self::PriceNotConfigured
            | Self::NoProgress(_)
            | Self::UsageUnknown => false,
            Self::Conflict
            | Self::NotHeld
            | Self::OwnershipLost
            | Self::SelectBudgetAgain
            | Self::Backpressure
            | Self::QueueTimeout
            | Self::Pending(_)
            | Self::RetryBackoff { .. }
            | Self::WorkerStopping
            | Self::NotFound
            | Self::Storage
            | Self::StorageByteLimit
            | Self::TransientStorage => true,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    pub tokens: u64,
    pub micro_usd: u64,
}
impl Amount {
    pub const fn new(tokens: u64, micro_usd: u64) -> Self {
        Self { tokens, micro_usd }
    }
    pub fn checked_add(self, rhs: Self) -> Result<Self> {
        Ok(Self::new(
            self.tokens
                .checked_add(rhs.tokens)
                .ok_or(Error::ReservationDenied)?,
            self.micro_usd
                .checked_add(rhs.micro_usd)
                .ok_or(Error::ReservationDenied)?,
        ))
    }
    pub fn subtract(self, rhs: Self) -> Self {
        let micro_usd = self.micro_usd - rhs.micro_usd;
        Self::new(self.tokens - rhs.tokens, micro_usd)
    }
    pub fn reaches(self, limit: Self) -> bool {
        self.tokens >= limit.tokens || self.micro_usd >= limit.micro_usd
    }
    pub fn exceeds(self, limit: Self) -> bool {
        self.tokens > limit.tokens || self.micro_usd > limit.micro_usd
    }
}
/// Safe fixed reason code, pointer-sized so `Usage` (copied through every async frame) stays small.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
#[allow(clippy::box_collection)] // deliberate: a thin pointer keeps `Usage` small
pub struct UnknownReason(Box<String>);
impl From<&str> for UnknownReason {
    fn from(value: &str) -> Self {
        Self(Box::new(value.to_owned()))
    }
}
impl std::ops::Deref for UnknownReason {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Total input tokens, including cached and image input.
    pub input: Option<u64>,
    /// Total output tokens, including reasoning and image output.
    pub output: Option<u64>,
    /// All cached input tokens, image tokens included. `None` is unknown, never 0.
    pub cached: Option<u64>,
    pub reasoning: Option<u64>,
    /// All image input tokens, cached ones included.
    pub image_input: Option<u64>,
    pub image_output: Option<u64>,
    /// Input tokens that are both cached and image tokens (the intersection).
    pub cached_image_input: Option<u64>,
    pub quantities: BTreeMap<String, u64>,
    pub micro_usd: Option<u64>,
    pub model: String,
    /// Separate SVG author bill. Image counters and `micro_usd` above exclude it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svg_usage: Option<Box<SvgUsage>>,
    /// Informational primary model price components; never used by `amount` or settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_evidence: Option<Box<PriceEvidence>>,
    /// Safe, fixed reason code (uppercase ASCII, no payload text) saying why a counter
    /// or the cost is unknown for a response that otherwise arrived. Adapters set it
    /// only when they deliberately keep a value unknown; it never turns unknown into 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_reason: Option<UnknownReason>,
    /// Proof that this attempt incurred no provider or tool charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_billable: Option<NonBillableReason>,
    /// A typed explanation when reported counters cannot be settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<UsageIssue>,
    /// Billing evidence supplied by a trusted verifier for this provider receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_allowance: Option<Box<crate::models::ProviderAllowanceEvidence>>,
    /// Confirmed provider expiry of the resource named by the Applied external ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_expires_at_ms: Option<u64>,
}
/// Independently computable primary model bill components. Each is rounded up
/// separately and must not be summed to infer the complete bill, which rounds once.
/// `None` means the component could not be proved from the reported counters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceEvidence {
    pub price: Price,
    pub input_micro_usd: Option<u64>,
    pub output_micro_usd: Option<u64>,
}
impl Usage {
    pub fn non_billable(reason: NonBillableReason) -> Self {
        Self {
            non_billable: Some(reason),
            ..Self::measured(0, 0, 0)
        }
    }

    pub fn outcome(&self) -> UsageOutcome<'_> {
        if let Some(reason) = self.non_billable
            && self.amount() == Ok(Amount::default())
        {
            return UsageOutcome::NonBillable(reason);
        }
        if self.amount().is_ok() {
            return UsageOutcome::Measured(self);
        }
        UsageOutcome::Unresolved {
            reason: self
                .issue
                .unwrap_or_else(|| match (self.input, self.output) {
                    (None, None) => UsageIssue::Missing,
                    (Some(_), Some(_)) if self.micro_usd.is_none() => {
                        UsageIssue::PricingUnavailable
                    }
                    (Some(_), Some(_)) => UsageIssue::Invalid,
                    _ => UsageIssue::Incomplete,
                }),
            reported: Some(self),
        }
    }

    pub fn measured(input: u64, output: u64, cost: u64) -> Self {
        Self {
            input: Some(input),
            output: Some(output),
            micro_usd: Some(cost),
            ..Self::default()
        }
    }
    pub fn validate_subsets(&self, i: u64, o: u64) -> Result<()> {
        let c = self.cached.unwrap_or(0);
        let image = self.image_input.unwrap_or(0);
        let cross = self.cached_image_input.unwrap_or(0);
        if c > i
            || image > i
            || self.reasoning.unwrap_or(0) > o
            || self.image_output.unwrap_or(0) > o
            || self.cached_image_input.is_some_and(|_| {
                cross > self.cached.unwrap_or(i).min(self.image_input.unwrap_or(i))
                    || u128::from(c) + u128::from(image) > u128::from(i) + u128::from(cross)
            })
        {
            return Err(Error::Invalid("usage subset".into()));
        }
        Ok(())
    }
    pub fn amount(&self) -> Result<Amount> {
        if self.issue.is_some() {
            return Err(Error::UsageUnknown);
        }
        let image_cost = self.micro_usd.ok_or(Error::UsageUnknown)?;
        let svg_cost = match &self.svg_usage {
            None => 0,
            Some(svg) => svg.cost()?,
        };
        Ok(Amount::new(
            self.total()?,
            image_cost
                .checked_add(svg_cost)
                .ok_or(Error::UsageUnknown)?,
        ))
    }
    /// Input + output, counting subsets only once; independent of measured cost.
    /// Missing totals or overflow are unknown, never measured zero.
    pub fn total(&self) -> Result<u64> {
        let i = self.input.ok_or(Error::UsageUnknown)?;
        let o = self.output.ok_or(Error::UsageUnknown)?;
        self.validate_subsets(i, o)?;
        i.checked_add(o)
            .and_then(|t| {
                t.checked_add(
                    self.svg_usage
                        .as_ref()
                        .map_or(Ok(0), |svg| svg.token_total())
                        .ok()?,
                )
            })
            .ok_or(Error::UsageUnknown)
    }
}

/// Separately reported author counters, with the entire original JSON retained even
/// when malformed or unpriced, until explicit Run erasure removes opaque payload
/// fields while preserving accounting validity. `total` and `reasoning` are never
/// additional charges.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvgUsage {
    pub model: Option<String>,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub total: Option<u64>,
    pub reported: Value,
    pub micro_usd: Option<u64>,
    pub price: Option<SvgAuthorPrice>,
    pub unknown_reason: Option<UnknownReason>,
}
impl SvgUsage {
    pub fn cost(&self) -> Result<u64> {
        let cost = self.price.as_ref().ok_or(Error::UsageUnknown)?.cost(self)?;
        if self.micro_usd != Some(cost) {
            return Err(Error::UsageUnknown);
        }
        Ok(cost)
    }
    pub(crate) fn refines(&self, old: &Self) -> bool {
        self.reported == old.reported
            && self.model == old.model
            && self.input == old.input
            && self.output == old.output
            && self.reasoning == old.reasoning
            && self.total == old.total
            && old.micro_usd.is_none_or(|c| self.micro_usd == Some(c))
            && old
                .price
                .as_ref()
                .is_none_or(|p| self.price.as_ref() == Some(p))
    }
    pub fn token_total(&self) -> Result<u64> {
        // Recovery may add a verified rate, but cannot reinterpret malformed or
        // missing original counters as measured values.
        if !self.reported.is_object()
            || self.model.as_deref().is_none_or(str::is_empty)
            || self.reported["model"].as_str() != self.model.as_deref()
            || [
                ("input_tokens", self.input),
                ("output_tokens", self.output),
                ("reasoning_tokens", self.reasoning),
                ("total_tokens", self.total),
            ]
            .into_iter()
            .any(|(key, normalized)| match self.reported.get(key) {
                None | Some(Value::Null) => normalized.is_some(),
                Some(value) => value.as_u64().is_none() || value.as_u64() != normalized,
            })
        {
            return Err(Error::UsageUnknown);
        }
        let total = self
            .input
            .ok_or(Error::UsageUnknown)?
            .checked_add(self.output.ok_or(Error::UsageUnknown)?)
            .ok_or(Error::UsageUnknown)?;
        if self.total.is_some_and(|t| t != total) {
            return Err(Error::UsageUnknown);
        }
        Ok(total)
    }
}
/// Host catalog assertion: rates verified for this exact author model and tier,
/// in micro-USD per million tokens. Pricing requires verified inclusion semantics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvgAuthorPrice {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub reasoning_in_output: bool,
}
impl SvgAuthorPrice {
    pub fn cost(&self, usage: &SvgUsage) -> Result<u64> {
        if usage.model.as_deref() != Some(self.model.as_str()) || !self.reasoning_in_output {
            return Err(Error::UsageUnknown);
        }
        usage.token_total()?;
        let input = usage.input.ok_or(Error::UsageUnknown)?;
        let output = usage.output.ok_or(Error::UsageUnknown)?;
        if usage.reasoning.is_some_and(|r| r > output) {
            return Err(Error::UsageUnknown);
        }
        let n = u128::from(input) * u128::from(self.input);
        let n = n
            .checked_add(u128::from(output) * u128::from(self.output))
            .ok_or(Error::UsageUnknown)?;
        u64::try_from(n.div_ceil(1_000_000)).map_err(|_| Error::UsageUnknown)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
/// Rates in integer micro-USD per million tokens. The input side is a four-way partition of
/// disjoint lines, so each token is billed once and every rate is independent:
/// `input` (neither cached nor image), `cached` (cached, not image), `image_input` (image,
/// not cached) and `cached_image_input` (both). With `Usage` totals `i`, `cached`, `image`
/// and intersection `x`: ordinary = i - cached - image + x; cached-only = cached - x;
/// image-only = image - x; both = x. A counter that can change the bill must be known
/// or `cost` refuses with `UsageUnknown`.
pub struct Price {
    pub model: String,
    /// Input tokens that are neither cached nor image tokens.
    pub input: u64,
    /// Cached input tokens that are not image tokens.
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
    /// Image input tokens that are not cached.
    pub image_input: u64,
    pub image_output: u64,
    /// Input tokens that are both cached and image tokens.
    pub cached_image_input: u64,
}
impl Price {
    /// Computes each side independently using the same partition rules as `cost`.
    /// A missing or ambiguous counter affects only its own side. This is audit
    /// evidence, not a charge or a replacement for the complete `cost` result.
    pub fn cost_breakdown(&self, usage: &Usage) -> Result<PriceEvidence> {
        if self.model != usage.model {
            return Err(Error::Invalid("price model mismatch".into()));
        }
        if let (Some(i), Some(o)) = (usage.input, usage.output) {
            usage.validate_subsets(i, o)?;
        } else {
            if let Some(i) = usage.input {
                usage.validate_subsets(i, usage.output.unwrap_or(u64::MAX))?;
            }
            if let Some(o) = usage.output {
                usage.validate_subsets(usage.input.unwrap_or(u64::MAX), o)?;
            }
        }
        let mut input = usage.clone();
        input.output = Some(0);
        input.reasoning = Some(0);
        input.image_output = Some(0);
        let mut output = usage.clone();
        output.input = Some(0);
        output.cached = Some(0);
        output.image_input = Some(0);
        output.cached_image_input = Some(0);
        Ok(PriceEvidence {
            price: self.clone(),
            input_micro_usd: usage.input.and_then(|_| self.cost(&input).ok()),
            output_micro_usd: usage.output.and_then(|_| self.cost(&output).ok()),
        })
    }
    /// Conservative reservation for an input upper bound and output allowance.
    /// Host-supplied category rates are integer micro-USD per million tokens.
    /// Rounds up once for this bill; overflow rejects the reservation.
    pub fn estimate(&self, input_upper_bound: u64, output_allowance: u64) -> Result<Amount> {
        let (input_rate, output_rate) = self.maximum_rates();
        let numerator = (u128::from(input_upper_bound) * u128::from(input_rate))
            .checked_add(u128::from(output_allowance) * u128::from(output_rate))
            .ok_or(Error::ReservationDenied)?;
        Ok(Amount::new(
            input_upper_bound
                .checked_add(output_allowance)
                .ok_or(Error::ReservationDenied)?,
            u64::try_from(numerator.div_ceil(1_000_000)).map_err(|_| Error::ReservationDenied)?,
        ))
    }
    fn maximum_rates(&self) -> (u64, u64) {
        (
            self.input
                .max(self.cached)
                .max(self.image_input)
                .max(self.cached_image_input),
            self.output.max(self.reasoning).max(self.image_output),
        )
    }
    /// Integer micro-USD per million tokens, rounded up once per billed attempt.
    pub fn cost(&self, u: &Usage) -> Result<u64> {
        let i = u.input.ok_or(Error::UsageUnknown)?;
        let o = u.output.ok_or(Error::UsageUnknown)?;
        u.validate_subsets(i, o)?;
        // A missing category may be ignored only when it cannot affect price.
        let c = known_subset(
            u.cached,
            i,
            self.cached != self.input
                || (u.image_input != Some(0) && self.cached_image_input != self.image_input),
        )?
        .max(u.cached_image_input.unwrap_or(0));
        let image = known_subset(
            u.image_input,
            i,
            self.image_input != self.input
                || (u.cached != Some(0) && self.cached_image_input != self.cached),
        )?
        .max(u.cached_image_input.unwrap_or(0));
        let cross = known_subset(
            u.cached_image_input,
            c.min(image),
            i128::from(self.input) + i128::from(self.cached_image_input)
                != i128::from(self.cached) + i128::from(self.image_input),
        )?;
        let cross = if u.cached_image_input.is_none() {
            cross.max(c.saturating_sub(i - image))
        } else {
            cross
        };
        let mut r = known_subset(u.reasoning, o, self.reasoning != self.output)?;
        let mut image_out = known_subset(u.image_output, o, self.image_output != self.output)?;
        // Reasoning and image output are each a subset of output, but providers do
        // not promise they are disjoint and no overlap count is reported. A
        // category billed at the plain output rate cannot change the cost, so it
        // is folded into ordinary output; if both carry their own rate and both
        // are nonzero, the overlap decides the price and settlement is refused.
        if self.reasoning == self.output {
            r = 0;
        }
        if self.image_output == self.output {
            image_out = 0;
        }
        if r > 0 && image_out > 0 {
            return Err(Error::UsageUnknown);
        }
        // Inclusion/exclusion can have a signed coefficient; all final lines are nonnegative.
        let ordinary = i
            .checked_sub(c)
            .and_then(|n| n.checked_sub(image.saturating_sub(cross)))
            .ok_or_else(|| Error::Invalid("usage intersection".into()))?;
        let n = [
            (ordinary, self.input),
            (c - cross, self.cached),
            (image - cross, self.image_input),
            (cross, self.cached_image_input),
            (o - r - image_out, self.output),
            (r, self.reasoning),
            (image_out, self.image_output),
        ]
        .into_iter()
        .try_fold(0u128, |total, (tokens, rate)| {
            total
                .checked_add(u128::from(tokens) * u128::from(rate))
                .ok_or(Error::ReservationDenied)
        })?;
        u64::try_from(n.div_ceil(1_000_000)).map_err(|_| Error::ReservationDenied)
    }
}
fn known_subset(value: Option<u64>, total: u64, required: bool) -> Result<u64> {
    value
        .or_else(|| (total == 0 || !required).then_some(0))
        .ok_or(Error::UsageUnknown)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimits {
    pub model: String,
    pub context: u64,
    pub max_output: u64,
    /// Technical minimum accepted max-output request parameter, not a guarantee
    /// of generated tokens. The host quality floor belongs to ReservationPolicy.
    pub min_max_output_tokens: u64,
    pub price: Option<Price>,
    /// Per-invocation timeout in milliseconds.
    pub timeout: u64,
}
impl ModelLimits {
    fn validated_price(&self) -> Result<&Price> {
        if self.context == 0
            || self.min_max_output_tokens == 0
            || self.max_output < self.min_max_output_tokens
            || self.context < self.max_output
        {
            return Err(Error::Invalid("model request bounds".into()));
        }
        let p = self.price.as_ref().ok_or(Error::PriceNotConfigured)?;
        if p.model != self.model {
            return Err(Error::PriceNotConfigured);
        }
        Ok(p)
    }
    /// Quote an explicit request without shrinking. Input is a host-supplied upper
    /// bound; output is a reserved allowance, not a promised generation length.
    pub fn estimate(&self, input_upper_bound: u64, output_allowance: u64) -> Result<Amount> {
        let p = self.validated_price()?;
        if output_allowance < self.min_max_output_tokens
            || output_allowance > self.max_output
            || input_upper_bound
                .checked_add(output_allowance)
                .is_none_or(|n| n > self.context)
        {
            return Err(Error::ReservationDenied);
        }
        p.estimate(input_upper_bound, output_allowance)
    }
    pub fn cap(&self, input: u64, remaining: Amount) -> Result<(u64, Amount)> {
        let p = self.validated_price()?;
        let (input_rate, output_rate) = p.maximum_rates();
        let input_cost = u128::from(input) * u128::from(input_rate);
        let money = (u128::from(remaining.micro_usd) * 1_000_000)
            .checked_sub(input_cost)
            .ok_or(Error::ReservationDenied)?;
        let money_cap = if output_rate == 0 {
            u64::MAX
        } else {
            u64::try_from(money / u128::from(output_rate)).unwrap_or(u64::MAX)
        };
        let cap = self
            .max_output
            .min(self.context.saturating_sub(input))
            .min(remaining.tokens.saturating_sub(input))
            .min(money_cap);
        if cap == 0 || cap < self.min_max_output_tokens {
            return Err(Error::ReservationDenied);
        }
        Ok((cap, self.estimate(input, cap)?))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunHandle {
    pub tenant: String,
    pub id: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    pub tenant: String,
    pub principal: String,
    pub request_key: String,
    pub account: String,
    pub parent: Option<RunHandle>,
    pub session: Option<String>,
    pub context_revision: u64,
    pub basis_revision: u64,
    pub config_version: String,
    pub input: String,
    pub images: Vec<crate::images::ImageReference>,
    pub purpose: String,
    /// Absolute Run deadline in Unix milliseconds (Clock epoch); `None` is unbounded.
    pub deadline: Option<u64>,
    pub trigger: Trigger,
    pub validator: String,
    pub validator_version: String,
    pub budget: ReservationPolicy,
    pub scheduling: SchedulingPolicy,
    pub continuation: ContinuationPolicy,
    pub compaction: Option<CompactionPolicy>,
    #[serde(default)]
    pub completion: CompletionPolicy,
    #[serde(default)]
    pub transcript: TranscriptPolicy,
    /// Ordered phase configuration. An empty list uses a single conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<PhaseConfig>,
    /// Maximum consecutive reads of already covered ranges, excluding recovery reads.
    #[serde(default)]
    pub max_repeated_reads: Option<std::num::NonZeroU64>,
}
impl RunSpec {
    pub fn new(tenant: &str, key: &str, account: String, input: &str) -> Self {
        Self {
            tenant: tenant.into(),
            principal: "host".into(),
            request_key: key.into(),
            account,
            parent: None,
            session: None,
            context_revision: 0,
            basis_revision: 0,
            config_version: "1".into(),
            input: input.into(),
            images: vec![],
            purpose: "judgment".into(),
            deadline: None,
            trigger: Trigger::Api,
            validator: "host".into(),
            validator_version: "1".into(),
            budget: ReservationPolicy::default(),
            scheduling: SchedulingPolicy::default(),
            continuation: ContinuationPolicy::default(),
            compaction: None,
            completion: CompletionPolicy::default(),
            transcript: TranscriptPolicy::default(),
            phases: vec![],
            max_repeated_reads: None,
        }
    }
}
/// Successful token-limited responses start new, separately reserved turns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuationPolicy {
    pub instruction: String,
    pub max_continuations: Option<u64>,
}
impl Default for ContinuationPolicy {
    fn default() -> Self {
        Self {
            instruction: "Continue from the previous response and complete the task.".into(),
            max_continuations: None,
        }
    }
}
/// Compact before a new model turn when context headroom falls below this value.
/// The host selects the summary model through ModelPort::compaction_limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionPolicy {
    pub min_remaining_tokens: u64,
    /// Preserve typed observations and unresolved diagnostics in the next request.
    #[serde(default)]
    pub preserve_progress: bool,
    /// Maximum completed compactions without new typed progress.
    #[serde(default)]
    pub max_without_progress: Option<std::num::NonZeroU64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionPolicy {
    pub mode: CompletionMode,
    /// Name of an optional trusted tool returning ValidationFeedback.
    pub validation_tool: Option<String>,
    pub output_schema: Option<Value>,
    /// Request the configured output schema on supported tool-free model requests.
    pub provider_format: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionMode {
    #[default]
    FinalSubmission,
    ValidatedAck,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptPolicy {
    #[default]
    Retain,
    PurgeOnSuccess,
    /// Purge eligible unsuccessful terminal Runs and retain successful transcripts.
    PurgeOnFailure,
    /// Also purge unsuccessful terminal Runs whose transcript is no longer needed.
    PurgeOnTerminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairTarget {
    OutputFormat,
    Workspace,
}

/// Result contract of the configured validation tool. The tool
/// must capture the same state version used to evaluate its receipt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValidationFeedback {
    pub candidate: Value,
    pub receipt: ValidationReceipt,
    pub basis: String,
    pub repair_target: RepairTarget,
}

/// Evidence produced by a trusted adapter for a successfully applied operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolProgress {
    Read {
        namespace: crate::data::Namespace,
        path: String,
        revision: u64,
        start: u64,
        end: u64,
    },
    Write {
        namespace: crate::data::Namespace,
        path: String,
        revision: Option<u64>,
        hash: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trigger {
    Api,
    Event,
    Schedule,
    CaseAppend,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Terminal {
    Succeeded,
    Failed(String),
    StorageByteLimit,
    Cancelled(String),
    DeadlineReached,
    BudgetReached(String),
    OutcomeUnknown(String),
    Stalled(ProgressStop),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProgressStop {
    Validation { codes: Vec<String> },
    RepeatedRead,
    Compaction,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Queued,
    Running,
    Waiting(String),
    Finalizing,
    Terminal(Terminal),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
    NotRequired,
    Pending,
    Confirmed,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delivery {
    None,
    Accepted(String),
    Confirmed(String),
    Superseded(String),
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub run: RunHandle,
    pub worker: String,
    pub generation: u64,
    /// Absolute lease expiry in Unix milliseconds. Renewal may extend it.
    pub lease_until: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenewOutcome {
    /// The current owner's lease remains held at the returned expiry.
    Renewed(Claim),
    /// This claim sealed an intermediate phase and released its lease.
    Released,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub text: String,
    pub call_id: Option<String>,
    pub tool: Option<String>,
    pub data: Value,
}
impl Message {
    pub fn text(role: &str, text: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            text: text.into(),
            call_id: None,
            tool: None,
            data: Value::Null,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub schema: u32,
    pub revision: u64,
    pub payload: Value,
    pub messages: Vec<Message>,
    pub cursor: u64,
}
/// Earliest next claim and the current backoff for terminal settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementRetry {
    /// Earliest Unix millisecond timestamp for another claim.
    pub next_at: u64,
    /// Interval from the last settlement claim, in milliseconds.
    pub delay_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TranscriptPurge {
    pub request: String,
    pub completion: Option<String>,
    pub at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub handle: RunHandle,
    pub spec: RunSpec,
    pub schema: u32,
    pub revision: u64,
    pub sequence: u64,
    pub owner: Option<Claim>,
    pub generation: u64,
    pub state: RunState,
    pub checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_purge: Option<TranscriptPurge>,
    pub cancel: Option<String>,
    pub stop: Progress,
    pub cleanup: Progress,
    pub settlement: Progress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement_retry: Option<SettlementRetry>,
    pub delivery: Delivery,
    pub output: Option<Value>,
    pub receipt: Option<ValidationReceipt>,
    pub completion: Option<String>,
    #[serde(default)]
    pub phase: Option<PhaseState>,
}
/// Host-facing status derived from the persisted cancellation and stop receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancellationStatus {
    Accepted,
    StopConfirmed,
}

impl RunRecord {
    /// Advance the retry schedule while committing a fresh claim. Stores must
    /// do this atomically with the owner generation update.
    pub fn schedule_terminal_settlement_retry(&mut self, now: u64) -> Result<()> {
        if !matches!(self.state, RunState::Terminal(_))
            || !matches!(self.settlement, Progress::Pending | Progress::Unknown)
        {
            return Ok(());
        }
        if self
            .settlement_retry
            .is_some_and(|retry| retry.next_at > now)
        {
            return Err(Error::Pending("terminal settlement".into()));
        }
        let delay_ms = self
            .settlement_retry
            .map_or(4_000, |retry| retry.delay_ms.saturating_mul(2).min(120_000));
        self.settlement_retry = Some(SettlementRetry {
            next_at: now.saturating_add(delay_ms),
            delay_ms,
        });
        Ok(())
    }

    pub fn cancellation_status(&self) -> Option<CancellationStatus> {
        self.cancel.as_ref()?;
        Some(
            if matches!(self.stop, Progress::Confirmed | Progress::NotRequired) {
                CancellationStatus::StopConfirmed
            } else {
                CancellationStatus::Accepted
            },
        )
    }

    /// State identity supplied by the trusted validator before an ACK turn.
    /// A host finalizer can compare it with the version it is about to adopt.
    pub fn validated_ack_basis(&self) -> Option<&str> {
        self.checkpoint.as_ref()?.payload["validated_ack"]["basis"].as_str()
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub tenant: String,
    pub parent: Option<String>,
    pub limit: Amount,
    pub reserved: Amount,
    pub used: Amount,
    pub unknown: u64,
    pub exhausted: bool,
    pub warnings: [u8; 2],
    pub policy: AccountPolicy,
    pub quantity_reserved: BTreeMap<String, u64>,
    pub quantity_used: BTreeMap<String, u64>,
    pub quantity_warnings: BTreeMap<String, u8>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OperationKind {
    Run,
    Model,
    Tool,
    Compaction,
    ChildRun,
    Retry,
    Sandbox,
}
impl OperationKind {
    #[doc(hidden)]
    pub fn uses_send_slot(self) -> bool {
        matches!(
            self,
            Self::Model | Self::Tool | Self::Compaction | Self::Retry
        )
    }
}
/// Opaque adapter proof, pinned atomically with the operation intent and reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryProof {
    pub bytes: Vec<u8>,
    pub generation: String,
    /// Absolute Clock timestamp in Unix milliseconds. A later preparation must never extend an old reservation.
    pub expires_at: u64,
}
impl RecoveryProof {
    pub fn validate(&self, now: u64) -> Result<()> {
        if self.bytes.is_empty()
            || self.bytes.len() > 65_536
            || self.generation.is_empty()
            || self.generation.len() > 256
            || self.expires_at <= now
        {
            return Err(Error::Invalid("recovery proof bounds/expiry".into()));
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct PreparationContext {
    pub claim: Claim,
    pub principal: String,
    pub key: String,
    pub attempt: u32,
    pub target: String,
}
/// Physical sends reported by an adapter; distinct from logical usage_observations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalSendObservation {
    pub sequence: u32,
    pub bytes: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceCompleteness {
    Complete,
    Truncated,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalSendEvidence {
    pub observations: Vec<PhysicalSendObservation>,
    pub completeness: EvidenceCompleteness,
}
impl PhysicalSendEvidence {
    pub fn validate(&self) -> Result<()> {
        if self.observations.len() > 256
            || self
                .observations
                .iter()
                .map(|o| o.bytes.len())
                .sum::<usize>()
                > 65_536
            || self
                .observations
                .windows(2)
                .any(|p| p[0].sequence >= p[1].sequence)
        {
            return Err(Error::Invalid("physical send evidence bounds/order".into()));
        }
        Ok(())
    }
}
/// A single billable extension of a previously settled provider lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceExtension {
    pub source_operation: String,
    pub resource_id: String,
    pub previous_expiry_ms: u64,
    pub expires_at_ms: u64,
}

/// Host-selected shared accounts and their optional common validity window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedBudgetSelection {
    pub accounts: Vec<String>,
    /// Half-open interval in Unix milliseconds on the reservation store's clock.
    pub window: Option<std::ops::Range<u64>>,
}

pub(crate) struct ModelReservationQuote {
    pub(crate) input_upper_bound: u64,
    pub(crate) limits: ModelLimits,
}

/// Inputs used only when admitting a new reservation.
pub struct ReservationOptions<'a> {
    pub(crate) now: &'a (dyn Fn() -> u64 + Sync),
    pub(crate) window: Option<std::ops::Range<u64>>,
    pub(crate) model_quote: Option<&'a ModelReservationQuote>,
    pub(crate) preparation_limit: Option<(u64, &'static str)>,
}

impl<'a> ReservationOptions<'a> {
    /// Creates options for a reservation with a fixed quote.
    pub fn new(now: &'a (dyn Fn() -> u64 + Sync), window: Option<std::ops::Range<u64>>) -> Self {
        Self {
            now,
            window,
            model_quote: None,
            preparation_limit: None,
        }
    }

    #[doc(hidden)]
    pub fn body_admission(&self, claim: &Claim) -> BodyAdmission {
        BodyAdmission {
            generation: claim.generation,
            limit: self
                .preparation_limit
                .map(|(at, code)| (at, code.to_owned())),
        }
    }

    /// Samples the nonblocking runtime clock in Unix milliseconds.
    pub fn now(&self) -> u64 {
        (self.now)()
    }

    #[doc(hidden)]
    pub fn preparation_limit(
        &self,
        request: &DispatchRequest,
        replaying: bool,
    ) -> Option<(u64, &'static str)> {
        request
            .preparation_limit(replaying)
            .into_iter()
            .chain(self.preparation_limit)
            .min_by_key(|(at, _)| *at)
    }

    /// Checks a replay against the stored quote and account selection.
    pub fn matches_admission(&self, operation: &Operation, request: DispatchRequest) -> bool {
        operation.matches_admission(request, self.model_quote.is_some())
    }

    /// Finalizes a dynamic model quote against the locked reservation accounts.
    pub fn quote_model(
        &self,
        accounts: &std::collections::BTreeMap<String, Account>,
        ids: &[String],
        policy: &ReservationPolicy,
        request: &mut DispatchRequest,
    ) -> Result<()> {
        if let Some(quote) = self.model_quote {
            crate::budget::quote_model_reservation(accounts, ids, policy, quote, request)?;
        }
        Ok(())
    }

    /// Returns the half-open window for the selected shared budget accounts.
    pub fn selection_window(&self) -> Option<&std::ops::Range<u64>> {
        self.window.as_ref()
    }

    /// Checks the selection window against the reservation store's clock.
    pub fn validate_time(&self, now: u64) -> Result<()> {
        if self
            .window
            .as_ref()
            .is_some_and(|window| !window.contains(&now))
        {
            return Err(Error::SelectBudgetAgain);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchRequest {
    /// Additional budget accounts selected by the host for this attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_budget_accounts: Vec<String>,
    /// Host-assigned, non-secret identifier for shared provider concurrency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_quota_group: Option<String>,
    pub recovery_proof: Option<RecoveryProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ResourceExtension>,
    pub key: String,
    pub kind: OperationKind,
    pub target: String,
    pub version: String,
    pub account_binding: String,
    pub input: Value,
    pub reserve: Amount,
    pub quantities: BTreeMap<String, u64>,
    pub price: Option<Price>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<Box<crate::models::PricingSnapshot>>,
    pub scope: Option<String>,
    /// Absolute Unix milliseconds until which recovery may replay or look up this operation.
    pub recovery_until: Option<u64>,
    pub attempt: u32,
    /// A separately reserved model attempt following a durably ambiguous send.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outcome_retry: bool,
    /// Operation timeout in milliseconds, added to `Clock::now()` to form the
    /// operation deadline; `None` leaves only the Run deadline.
    pub timeout: Option<u64>,
}
impl DispatchRequest {
    pub(crate) fn set_recovery_proof(&mut self, proof: RecoveryProof, now: u64) -> Result<()> {
        proof.validate(now)?;
        self.recovery_until = Some(
            self.recovery_until
                .map_or(proof.expires_at, |old| old.min(proof.expires_at)),
        );
        self.recovery_proof = Some(proof);
        Ok(())
    }
    /// Prepared operations replay against the pinned proof generation. Tool scope
    /// remains the independently pinned descriptor digest.
    pub fn replay_scope(&self) -> Option<&str> {
        self.recovery_proof
            .as_ref()
            .map(|proof| proof.generation.as_str())
            .or(self.scope.as_deref())
    }
    pub fn new(
        key: &str,
        kind: OperationKind,
        target: &str,
        input: Value,
        reserve: Amount,
    ) -> Self {
        Self {
            shared_budget_accounts: Vec::new(),
            provider_quota_group: None,
            recovery_proof: None,
            extension: None,
            key: key.into(),
            kind,
            target: target.into(),
            version: "1".into(),
            account_binding: "host".into(),
            input,
            reserve,
            quantities: BTreeMap::new(),
            price: None,
            pricing: None,
            scope: None,
            recovery_until: None,
            attempt: 1,
            outcome_retry: false,
            timeout: Some(30_000),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationState {
    Intent,
    Sent,
    Accepted,
    Applied,
    Failed,
    /// The response body could not be stored, but its usage was settled.
    StorageByteLimit,
    Unknown,
}
/// Sanitized provider failure evidence. Values originate only from a bounded allowlist;
/// hosts should not put raw provider messages, headers, URLs or response bodies here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailurePhase {
    PreSend,
    Send,
    ResponseRead,
    ResponseByteLimit,
    ResponseDecode,
    HttpError,
    /// Definitive HTTP rejection while retrieving an accepted background request.
    PollHttpError,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSendCertainty {
    DefinitelyNotSent,
    Sent,
    Unknown,
}
/// One provider-supplied identifier. Invalid or oversized values are omitted,
/// never truncated into a potentially misleading identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SafeProviderField(String);
impl TryFrom<String> for SafeProviderField {
    type Error = &'static str;
    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'[' | b']'))
        {
            return Err("unsafe provider diagnostic field");
        }
        Ok(Self(value))
    }
}
impl From<SafeProviderField> for String {
    fn from(value: SafeProviderField) -> Self {
        value.0
    }
}
impl std::ops::Deref for SafeProviderField {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDiagnostic {
    pub phase: ProviderFailurePhase,
    pub send_certainty: ProviderSendCertainty,
    /// Actual transport status, distinct from any effective classification status.
    pub http_status: Option<u16>,
    pub provider_type: Option<SafeProviderField>,
    pub provider_code: Option<SafeProviderField>,
    pub provider_param: Option<SafeProviderField>,
    /// A validated provider request ID from the response, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<SafeProviderField>,
}
/// Evidence available when an operation's effect cannot be determined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AmbiguityEvidence {
    Provider(ProviderDiagnostic),
    InvocationStarted,
    DispatchRecorded,
    ReceiptWriteAttempted,
    ReceiptObserved,
    /// An observation tied to the durable identity of the original attempt.
    OperationBoundary {
        operation: String,
        attempt: u32,
        boundary: OperationBoundary,
    },
}

/// The boundary at which an operation's effect became uncertain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationBoundary {
    /// Commit was issued or observed, and its reply was lost.
    CommitReplyLost,
    /// An observed receipt could not be validated against the operation.
    ReceiptUnverified,
    /// A successor found a released send with no recorded result or no-send proof.
    DispatchInterrupted,
}

/// Why the effect is unresolved. Usage has its own classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AmbiguityReason {
    InteractiveInputRequired,
    TransportAfterPossibleWrite,
    ResponseLost,
    ResponseDecode,
    ResponseByteLimit,
    ResponseIdentityUnverified,
    InvocationInterrupted,
    ReceiptCommitUnconfirmed,
    RecoveryUnconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbiguousOutcome {
    evidence: AmbiguityEvidence,
    reason: AmbiguityReason,
}

impl AmbiguousOutcome {
    pub fn evidence(&self) -> &AmbiguityEvidence {
        &self.evidence
    }

    pub fn reason(&self) -> AmbiguityReason {
        self.reason
    }

    pub fn operation_boundary(&self) -> Option<OperationBoundary> {
        match self.evidence {
            AmbiguityEvidence::OperationBoundary { boundary, .. } => Some(boundary),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NonBillableReason {
    NotSent,
    RetryableNotSent,
    RejectedBeforeExecution,
    /// Closed before the body for a reason of the worker, not of the request.
    /// Only the store sets this. The next dispatch admits the same attempt
    /// again.
    WorkerReleased,
}

/// How often one attempt may be released by its worker and admitted again. The
/// next such close is final, with the code `RELEASE_LIMIT`.
pub const MAX_RELEASES: u32 = 32;

/// Why an attempt is closed before its body is released.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// The worker is stopping.
    WorkerStopped,
    /// The claim that held the attempt expired or passed to another owner.
    ClaimLost,
    /// No send permit was free.
    NoSendSlot,
    /// Another failure around the worker stopped it before the send, such as a
    /// temporary storage failure. See [`Error::interrupts_dispatch`].
    Interrupted,
    /// The Run was cancelled.
    Cancelled,
    /// A fixed limit of the Run or the attempt passed; carries its result code.
    Limit(String),
    /// A tool rejected its input during preparation.
    ToolPreparationRejected(&'static str),
    /// The attempt is no longer permitted.
    PermissionDenied,
    /// The Run has ended.
    RunEnded,
    /// No specific cause: the result follows from the stored attempt and Run.
    Abandoned,
}
impl CloseReason {
    /// Whether the worker, not the request or the Run, caused the close.
    pub fn belongs_to_worker(&self) -> bool {
        match self {
            Self::WorkerStopped | Self::ClaimLost | Self::NoSendSlot | Self::Interrupted => true,
            Self::Cancelled
            | Self::Limit(_)
            | Self::ToolPreparationRejected(_)
            | Self::PermissionDenied
            | Self::RunEnded
            | Self::Abandoned => false,
        }
    }

    /// The error of a body gate that closed the attempt for this reason.
    #[doc(hidden)]
    pub fn gate_error(&self) -> Error {
        match self {
            Self::WorkerStopped => Error::WorkerStopping,
            Self::ClaimLost => Error::OwnershipLost,
            Self::NoSendSlot => Error::Backpressure,
            Self::Interrupted => Error::TransientStorage,
            Self::Cancelled => Error::Closed,
            Self::Limit(code) if code == "DEADLINE_BEFORE_SEND" => Error::Deadline,
            Self::Limit(code) => Error::Invalid(code.clone()),
            Self::ToolPreparationRejected(code) => Error::Invalid((*code).into()),
            Self::PermissionDenied => Error::PermissionDenied,
            Self::RunEnded | Self::Abandoned => {
                Error::Invalid("DISPATCH_PREPARATION_FAILED".into())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageIssue {
    Missing,
    Incomplete,
    Invalid,
    PricingUnavailable,
    OutcomeUnresolved,
    SettlementUnverified,
    ArithmeticOverflow,
    ModelBindingMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageOutcome<'a> {
    Measured(&'a Usage),
    NonBillable(NonBillableReason),
    Pending,
    Unresolved {
        reason: UsageIssue,
        reported: Option<&'a Usage>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExternalResult {
    Applied {
        physical_evidence: Option<PhysicalSendEvidence>,
        output: Value,
        usage: Usage,
        external_id: Option<String>,
    },
    Accepted {
        external_id: String,
    },
    Failed {
        physical_evidence: Option<PhysicalSendEvidence>,
        code: String,
        usage: Usage,
        /// Minimum delay before the next attempt, in milliseconds.
        retry_after: Option<u64>,
        /// Opt in to a new model turn after a known, safely correctable failure.
        /// Both code and hint must be safe to disclose; never include payloads,
        /// secrets, storage/permission errors or uncertain side effects.
        /// None is fatal. Automatic retry_after takes precedence when present.
        repair_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_diagnostic: Option<ProviderDiagnostic>,
    },
    Ambiguous(AmbiguousOutcome),
}
/// A result observed outside the Run's current claim fence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LateResult {
    pub operation: String,
    pub generation: u64,
    pub worker: String,
    pub observed_at: u64,
    pub result: ExternalResult,
    /// Opaque identity for rejecting this specific observation.
    pub digest: String,
}

impl ExternalResult {
    pub(crate) fn rejected_before_execution(code: &str, repair_hint: Option<String>) -> Self {
        Self::Failed {
            physical_evidence: None,
            code: code.into(),
            usage: Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
            retry_after: None,
            repair_hint,
            provider_diagnostic: None,
        }
    }

    fn evidence_rank(&self) -> u8 {
        match self {
            Self::Applied { .. } | Self::Failed { .. } => 5,
            Self::Ambiguous(outcome) => match outcome.operation_boundary() {
                Some(OperationBoundary::ReceiptUnverified) => 3,
                Some(OperationBoundary::CommitReplyLost) => 2,
                Some(OperationBoundary::DispatchInterrupted) => 1,
                None if outcome.reason() == AmbiguityReason::InteractiveInputRequired => 4,
                None => 0,
            },
            Self::Accepted { .. } => 0,
        }
    }

    pub fn ambiguous(evidence: AmbiguityEvidence, reason: AmbiguityReason) -> Self {
        Self::Ambiguous(AmbiguousOutcome { evidence, reason })
    }

    /// Report a concrete uncertainty boundary for the original operation and attempt.
    pub fn operation_unknown(operation: String, attempt: u32, boundary: OperationBoundary) -> Self {
        let evidence = AmbiguityEvidence::OperationBoundary {
            operation,
            attempt,
            boundary,
        };
        match boundary {
            OperationBoundary::CommitReplyLost => {
                Self::ambiguous(evidence, AmbiguityReason::ReceiptCommitUnconfirmed)
            }
            OperationBoundary::ReceiptUnverified => {
                Self::ambiguous(evidence, AmbiguityReason::ResponseIdentityUnverified)
            }
            OperationBoundary::DispatchInterrupted => {
                Self::ambiguous(evidence, AmbiguityReason::InvocationInterrupted)
            }
        }
    }

    pub fn ambiguity(&self) -> Option<&AmbiguousOutcome> {
        match self {
            Self::Ambiguous(outcome) => Some(outcome),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn clear_ambiguity_diagnostic(&mut self) {
        if let Self::Ambiguous(outcome) = self
            && let AmbiguityEvidence::Provider(diagnostic) = &mut outcome.evidence
        {
            diagnostic.provider_type = None;
            diagnostic.provider_code = None;
            diagnostic.provider_param = None;
            diagnostic.request_id = None;
        }
    }

    pub fn usage_outcome(&self) -> UsageOutcome<'_> {
        match self {
            Self::Accepted { .. } => UsageOutcome::Pending,
            Self::Ambiguous(_) => UsageOutcome::Unresolved {
                reason: UsageIssue::OutcomeUnresolved,
                reported: None,
            },
            Self::Applied { usage, .. } | Self::Failed { usage, .. } => usage.outcome(),
        }
    }

    pub fn retryable_not_sent() -> Self {
        Self::Failed {
            physical_evidence: None,
            code: "REQUEST_NOT_SENT".into(),
            usage: Usage::non_billable(NonBillableReason::RetryableNotSent),
            retry_after: None,
            repair_hint: None,
            provider_diagnostic: None,
        }
    }

    pub fn provider_diagnostic(&self) -> Option<&ProviderDiagnostic> {
        match self {
            Self::Failed {
                provider_diagnostic,
                ..
            } => provider_diagnostic.as_ref(),
            Self::Ambiguous(outcome) => match outcome.evidence() {
                AmbiguityEvidence::Provider(diagnostic) => Some(diagnostic),
                _ => None,
            },
            _ => None,
        }
    }
    /// Only a store writes the release of an attempt by its worker.
    #[doc(hidden)]
    pub fn validate_adapter_claims(&self) -> Result<()> {
        match self {
            Self::Applied { usage, .. } | Self::Failed { usage, .. }
                if usage.non_billable == Some(NonBillableReason::WorkerReleased) =>
            {
                Err(Error::Invalid("reserved non-billable reason".into()))
            }
            _ => Ok(()),
        }
    }

    pub fn validate_evidence(&self) -> Result<()> {
        match self {
            Self::Applied {
                physical_evidence: Some(e),
                ..
            }
            | Self::Failed {
                physical_evidence: Some(e),
                ..
            } => e.validate(),
            _ => Ok(()),
        }
    }
}
/// Ownership and fixed preparation limits of an attempt awaiting body release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyAdmission {
    pub generation: u64,
    pub limit: Option<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Operation {
    #[serde(default)]
    pub approvals: Vec<crate::ApprovalEntry>,
    pub id: String,
    pub run: RunHandle,
    /// Retired by an intermediate boundary. Only accounting evidence remains.
    #[serde(default)]
    pub retired: bool,
    /// The logical model turn has a separately reserved replacement. This
    /// attempt still retains its reservation and may receive settlement evidence.
    #[serde(default)]
    pub superseded_by_outcome_retry: bool,
    /// How often this attempt was released by its worker and admitted again.
    #[serde(default)]
    pub releases: u32,
    pub request: DispatchRequest,
    /// The distinct account IDs charged by this reservation, in ID order.
    pub budget_accounts: Vec<String>,
    pub state: OperationState,
    pub result: Option<ExternalResult>,
    /// Whether the outcome carries only store-generated settlement metadata.
    #[doc(hidden)]
    #[serde(default)]
    pub result_metadata_only: bool,
    /// Usage observed before an adapter saves its response body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_receipt: Option<Box<Usage>>,
    pub settled: bool,
    pub unknown_usage: bool,
    pub send_generation: Option<u64>,
    /// Worker that committed the latest send admission, for delayed usage receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_worker: Option<String>,
    pub send_count: u32,
    #[serde(default)]
    pub body_admission: Option<BodyAdmission>,
    pub replay_proof_generation: Option<u64>,
    /// Unix milliseconds (Clock epoch).
    pub created_at: u64,
    /// Unix milliseconds (Clock epoch).
    pub finished_at: Option<u64>,
    pub usage_observations: Vec<Usage>,
    pub unsettled_result: Option<ExternalResult>,
    /// External job ID returned when this attempt was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_external_id: Option<String>,
    /// Most recent lookup failure, recorded separately from the invocation receipt.
    #[serde(default)]
    pub lookup_failure: Option<LookupFailure>,
    /// Present only when the owner settled this operation through
    /// [`OperationStore::settle_recovered`]; keeps the old usage, the price basis and
    /// the new usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<Box<SettlementRecord>>,
}
impl Operation {
    #[doc(hidden)]
    pub fn sent_by(&self, claim: &Claim) -> bool {
        self.run == claim.run
            && self.send_generation == Some(claim.generation)
            && self.send_worker.as_deref() == Some(claim.worker.as_str())
    }

    /// Save only accounting fields. Receipt replays must agree.
    #[doc(hidden)]
    pub fn observe_usage_receipt(&mut self, mut usage: Usage) -> Result<()> {
        if self.retired || self.settled {
            return Err(Error::Closed);
        }
        if self.before_body() || self.send_count == 0 {
            return Err(Error::Conflict);
        }
        usage.clear_transcript();
        if self
            .usage_receipt
            .as_deref()
            .is_some_and(|saved| saved != &usage)
        {
            return Err(Error::Conflict);
        }
        self.usage_receipt = Some(Box::new(usage));
        Ok(())
    }

    /// Settlement evidence when the response body could not be committed.
    #[doc(hidden)]
    pub fn storage_limit_result(&self) -> Result<Option<ExternalResult>> {
        let Some(usage) = self.usage_receipt.as_deref().filter(|_| !self.settled) else {
            return Ok(None);
        };
        let result = ExternalResult::Failed {
            physical_evidence: None,
            code: "STORAGE_BYTE_LIMIT".into(),
            usage: usage.clone(),
            retry_after: None,
            repair_hint: None,
            provider_diagnostic: None,
        };
        result.validate_adapter_claims()?;
        Ok(Some(result))
    }

    /// Reject boundary evidence for a different attempt or an unreleased send.
    #[doc(hidden)]
    pub fn validate_result_binding(&self, result: &ExternalResult) -> Result<()> {
        self.validate_boundary_binding(result, || {
            self.send_count > 0 && self.body_admission.is_none() && !self.before_body()
        })
    }

    /// Bind a late observation to its attempt even if a successor is preparing another send.
    #[doc(hidden)]
    pub fn validate_late_result_binding(
        &self,
        result: &ExternalResult,
        generation: u64,
    ) -> Result<()> {
        if self
            .body_admission
            .as_ref()
            .is_some_and(|admission| generation < admission.generation)
        {
            // Only a pending send has already incremented the send count.
            let pending = u32::from(self.state == OperationState::Sent);
            return self.validate_boundary_binding(result, || self.send_count > pending);
        }
        self.validate_result_binding(result)
    }

    fn validate_boundary_binding(
        &self,
        result: &ExternalResult,
        body_released: impl FnOnce() -> bool,
    ) -> Result<()> {
        if let Some(outcome) = result.ambiguity()
            && let AmbiguityEvidence::OperationBoundary {
                operation,
                attempt,
                boundary,
            } = outcome.evidence()
            && (operation != &self.id
                || *attempt != self.request.attempt
                || !body_released()
                || match boundary {
                    OperationBoundary::CommitReplyLost => {
                        outcome.reason() != AmbiguityReason::ReceiptCommitUnconfirmed
                    }
                    OperationBoundary::ReceiptUnverified => {
                        outcome.reason() != AmbiguityReason::ResponseIdentityUnverified
                    }
                    OperationBoundary::DispatchInterrupted => {
                        outcome.reason() != AmbiguityReason::InvocationInterrupted
                    }
                })
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// The strongest saved result for this attempt.
    #[doc(hidden)]
    pub fn preferred_result(&self) -> Option<&ExternalResult> {
        [self.result.as_ref(), self.unsettled_result.as_ref()]
            .into_iter()
            .flatten()
            .reduce(|recorded, observed| {
                let recorded_rank = recorded.evidence_rank();
                let observed_rank = observed.evidence_rank();
                if observed_rank > recorded_rank
                    || (observed_rank == recorded_rank
                        && matches!(
                            observed,
                            ExternalResult::Applied { .. } | ExternalResult::Failed { .. }
                        ))
                {
                    observed
                } else {
                    recorded
                }
            })
    }

    /// A confirmed effect can acquire corrected usage without changing its disposition.
    #[doc(hidden)]
    pub fn can_adopt_result(&self, result: &ExternalResult) -> bool {
        self.preferred_result().is_none_or(|saved| match saved {
            ExternalResult::Applied { .. } => matches!(result, ExternalResult::Applied { .. }),
            ExternalResult::Failed { .. } => matches!(result, ExternalResult::Failed { .. }),
            _ => result.evidence_rank() >= saved.evidence_rank(),
        })
    }

    /// An acceptance can supply a tool receipt ID while boundary evidence remains preferred.
    pub(crate) fn additional_acceptance<'a>(&self, result: &'a ExternalResult) -> Option<&'a str> {
        if let ExternalResult::Accepted { external_id } = result
            && self.request.kind == OperationKind::Tool
            && !self.settled
            && self.accepted_external_id.is_none()
            && self
                .preferred_result()
                .and_then(ExternalResult::ambiguity)
                .and_then(AmbiguousOutcome::operation_boundary)
                .is_some()
        {
            Some(external_id)
        } else {
            None
        }
    }

    /// Save a tool receipt alongside stronger evidence without changing settlement.
    #[doc(hidden)]
    pub fn retain_additional_acceptance<'a>(
        &mut self,
        result: &'a ExternalResult,
    ) -> Result<Option<&'a str>> {
        let external_id = self.additional_acceptance(result);
        if let Some(external_id) = external_id {
            self.validate_result_send()?;
            self.accepted_external_id = Some(external_id.to_owned());
        }
        Ok(external_id)
    }

    /// Validate and select a result under the store's current attempt write lock.
    #[doc(hidden)]
    pub fn accepts_result_update(&self, result: &ExternalResult) -> Result<bool> {
        self.validate_result_binding(result)?;
        if self.settled {
            return if self.result.as_ref() == Some(result) {
                Ok(false)
            } else {
                Err(Error::Conflict)
            };
        }
        if self
            .saved_settlement_result()?
            .is_some_and(|saved| saved != result)
        {
            return Err(Error::Conflict);
        }
        let adopt = self.can_adopt_result(result);
        if !adopt
            && result
                .ambiguity()
                .and_then(AmbiguousOutcome::operation_boundary)
                .is_some()
            && matches!(
                self.preferred_result(),
                Some(ExternalResult::Applied { .. } | ExternalResult::Failed { .. })
            )
        {
            return Err(Error::Conflict);
        }
        Ok(adopt)
    }

    /// Retain evidence from an adopted result while settlement is outstanding.
    #[doc(hidden)]
    pub fn retain_unsettled_result(&mut self, result: ExternalResult) {
        if let ExternalResult::Accepted { external_id } = &result {
            self.accepted_external_id = Some(external_id.clone());
        }
        // A later generic result can describe the latest lookup while the first
        // observation still carries its transport diagnostic.
        if matches!(
            result,
            ExternalResult::Applied { .. } | ExternalResult::Failed { .. }
        ) || self
            .unsettled_result
            .as_ref()
            .is_none_or(|saved| result.evidence_rank() > saved.evidence_rank())
        {
            self.unsettled_result = Some(result);
        }
    }

    /// Whether the body of the present send has not been released, so that the
    /// attempt can be closed at zero usage. An intent has no present send: it
    /// is new, or its earlier send was proven not to have run.
    pub fn before_body(&self) -> bool {
        !self.retired
            && !self.settled
            && self.request.kind != OperationKind::ChildRun
            && matches!(self.saved_settlement_result(), Ok(None))
            && match self.state {
                OperationState::Intent => true,
                OperationState::Sent => self.body_admission.is_some(),
                _ => false,
            }
    }

    #[doc(hidden)]
    pub fn preparation_limit(&self, run: &RunRecord) -> Option<(u64, &str)> {
        [
            run.spec.deadline.map(|at| (at, "DEADLINE_BEFORE_SEND")),
            self.body_admission
                .as_ref()
                .and_then(|a| a.limit.as_ref())
                .map(|(at, code)| (*at, code.as_str())),
            self.request.timeout.map(|timeout| {
                (
                    self.created_at.saturating_add(timeout),
                    if timeout == 0 {
                        "REQUEST_NOT_SENT"
                    } else {
                        "dispatch preparation deadline"
                    },
                )
            }),
            self.request
                .preparation_limit(self.replay_proof_generation.is_some()),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(at, _)| *at)
    }

    #[doc(hidden)]
    pub fn expired_before_body(&self, run: &RunRecord, now: u64) -> Option<CloseReason> {
        if !self.before_body() {
            return None;
        }
        self.body_admission_failure(run, now)
    }

    /// Recheck the current Run and claim against the fixed attempt bounds.
    #[doc(hidden)]
    pub fn body_admission_failure(&self, run: &RunRecord, now: u64) -> Option<CloseReason> {
        if run.cancel.is_some() {
            return Some(CloseReason::Cancelled);
        }
        let claim_end = self.body_admission.as_ref().map(|admission| {
            run.owner
                .as_ref()
                .filter(|owner| owner.generation == admission.generation)
                .map_or(0, |owner| owner.lease_until)
        });
        let fixed = self.preparation_limit(run);
        let reason = match (claim_end, fixed) {
            (Some(end), _) if now >= end && fixed.is_none_or(|(at, _)| end < at) => {
                Some(CloseReason::ClaimLost)
            }
            (_, Some((at, code))) if now >= at => Some(CloseReason::Limit(code.into())),
            _ => None,
        };
        reason
            .or_else(|| matches!(run.state, RunState::Terminal(_)).then_some(CloseReason::RunEnded))
    }

    /// Close the reservation and write a zero-usage outcome under the store's transaction.
    #[doc(hidden)]
    pub fn settle_before_body(
        &mut self,
        run: &RunRecord,
        accounts: &mut std::collections::BTreeMap<String, Account>,
        now: u64,
        reason: &CloseReason,
    ) -> Result<ExternalResult> {
        let old = &*self;
        let r = run;
        let expired_extension = old.request.extension_expired(now);
        let retry = old.request.attempt > 1
            && matches!(
                old.request.kind,
                OperationKind::Model | OperationKind::Compaction
            );
        let cancelled_before_send = r.cancel.is_some();
        let approval_rejected = old.approval_rejected()
            || !old.approvals.is_empty() && r.spec.deadline.is_some_and(|end| now >= end);
        let terminal_unprepared =
            matches!(r.state, RunState::Terminal(_)) && old.is_unprepared_model_intent();
        if !old.before_body() {
            return Err(Error::Conflict);
        }
        let mut usage = Usage::measured(0, 0, 0);
        usage.model = old
            .request
            .price
            .as_ref()
            .map_or_else(String::new, |p| p.model.clone());
        usage.cached = Some(0);
        usage.reasoning = Some(0);
        usage.image_input = Some(0);
        usage.image_output = Some(0);
        usage.cached_image_input = Some(0);
        usage.quantities = old
            .request
            .quantities
            .keys()
            .map(|k| (k.clone(), 0))
            .collect();
        // A rejected approval stays final whatever happens to the worker.
        let reason = if reason.belongs_to_worker() && approval_rejected {
            &CloseReason::Abandoned
        } else {
            reason
        };
        // A worker that keeps failing before the body must not repeat for ever.
        let exhausted = CloseReason::Limit("RELEASE_LIMIT".into());
        let reason = if reason.belongs_to_worker() && old.releases >= MAX_RELEASES {
            &exhausted
        } else {
            reason
        };
        if reason.belongs_to_worker() && !cancelled_before_send {
            usage.non_billable = Some(NonBillableReason::WorkerReleased);
        }
        let not_sent = matches!(reason, CloseReason::Limit(code) if code == "REQUEST_NOT_SENT");
        let result = if not_sent && !cancelled_before_send {
            ExternalResult::retryable_not_sent()
        } else if let CloseReason::ToolPreparationRejected(code) = reason
            && !cancelled_before_send
        {
            if old.request.kind != OperationKind::Tool || old.send_count != 0 {
                return Err(Error::Conflict);
            }
            ExternalResult::rejected_before_execution(
                code,
                Some("Choose a supported input within the tool's limits.".into()),
            )
        } else {
            let code = match reason {
                _ if cancelled_before_send => "CANCELLED_BEFORE_SEND",
                CloseReason::WorkerStopped => "WORKER_STOPPED_BEFORE_SEND",
                CloseReason::ClaimLost => "CLAIM_EXPIRED_BEFORE_SEND",
                CloseReason::NoSendSlot => "NO_SEND_SLOT_BEFORE_SEND",
                CloseReason::Interrupted => "INTERRUPTED_BEFORE_SEND",
                CloseReason::Cancelled => "CANCELLED_BEFORE_SEND",
                CloseReason::Limit(code) => code,
                CloseReason::ToolPreparationRejected(code) => code,
                CloseReason::PermissionDenied => "PERMISSION_DENIED",
                CloseReason::RunEnded => "DISPATCH_PREPARATION_FAILED",
                CloseReason::Abandoned if approval_rejected => "PERMISSION_DENIED",
                CloseReason::Abandoned if expired_extension => "RESOURCE_LEASE_EXPIRED",
                CloseReason::Abandoned if terminal_unprepared => "RECOVERY_PROOF_NOT_PREPARED",
                CloseReason::Abandoned if r.spec.deadline.is_some_and(|end| now >= end) => {
                    "DEADLINE_BEFORE_SEND"
                }
                CloseReason::Abandoned if retry => "RETRY_EXHAUSTED: total elapsed",
                CloseReason::Abandoned => "DISPATCH_PREPARATION_FAILED",
            };
            ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: code.into(),
                usage,
                retry_after: None,
                provider_diagnostic: None,
            }
        };
        for account in &old.budget_accounts {
            let a = accounts.get_mut(account).ok_or(Error::NotFound)?;
            a.reserved = a.reserved.subtract(old.request.reserve);
            for (key, count) in &old.request.quantities {
                let reserved = a.quantity_reserved.get_mut(key).ok_or(Error::Conflict)?;
                *reserved = reserved.checked_sub(*count).ok_or(Error::Conflict)?;
            }
        }
        if old.unknown_usage {
            // The proof that the earlier send did not run also ends its unknown mark.
            for account in &old.budget_accounts {
                let a = accounts.get_mut(account).ok_or(Error::NotFound)?;
                a.unknown = a.unknown.checked_sub(1).ok_or(Error::Conflict)?;
            }
        }
        self.close_unsent_approval(now);
        self.unknown_usage = false;
        self.unsettled_result = None;
        self.usage_observations.clear();
        self.state = OperationState::Failed;
        self.result = Some(result.clone());
        self.result_metadata_only = true;
        self.usage_receipt = None;
        self.settled = true;
        self.finished_at = Some(now);
        self.body_admission = None;
        Ok(result)
    }

    /// Whether the store closed this attempt unsent for a reason of the worker.
    pub fn released_by_worker(&self) -> bool {
        self.settled
            && matches!(
                &self.result,
                Some(ExternalResult::Failed { usage, .. })
                    if usage.non_billable == Some(NonBillableReason::WorkerReleased)
            )
    }

    /// Tests the identity of an existing reservation independently of a new account selection.
    #[doc(hidden)]
    pub fn matches_reservation(&self, mut request: DispatchRequest) -> bool {
        if self.request.shared_budget_accounts != request.shared_budget_accounts {
            request
                .shared_budget_accounts
                .clone_from(&self.request.shared_budget_accounts);
        }
        self.request == request
    }

    /// Matches an existing intent whose cap and reserve were computed during admission.
    pub(crate) fn matches_admission(&self, mut request: DispatchRequest, quoted: bool) -> bool {
        if quoted {
            let Some(cap) = self.request.input.get("max_output") else {
                return false;
            };
            let Some(input) = request.input.as_object_mut() else {
                return false;
            };
            input.insert("max_output".into(), cap.clone());
            request.reserve = self.request.reserve;
        }
        self.matches_reservation(request)
    }

    /// Whether `request` admits this attempt, released by its worker, again.
    /// Only the recovery period, its proof and the shared accounts may differ.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_readmission(&self, request: &DispatchRequest) -> bool {
        let mut stored = self.request.clone();
        stored.recovery_proof.clone_from(&request.recovery_proof);
        stored.recovery_until = request.recovery_until;
        stored
            .shared_budget_accounts
            .clone_from(&request.shared_budget_accounts);
        stored == *request
    }

    /// Approval history of an attempt admitted again. What the release closed is
    /// superseded, so a reviewer is asked afresh; refusals are never released.
    #[doc(hidden)]
    #[must_use]
    pub fn readmitted_approvals(&self) -> Vec<crate::ApprovalEntry> {
        let mut approvals = self.approvals.clone();
        if let Some(entry) = approvals.last_mut()
            && (entry.invalidated
                || matches!(
                    entry.decision,
                    Some(crate::ApprovalDecision::Cancelled | crate::ApprovalDecision::Expired)
                ))
        {
            entry.decision = Some(crate::ApprovalDecision::Superseded);
            entry.invalidated = false;
        }
        approvals
    }

    /// Validates the predecessor of a new attempt inside the reservation transaction.
    #[doc(hidden)]
    pub fn validate_successor(&self, request: &DispatchRequest) -> Result<()> {
        let original = &self.request;
        if original.outcome_retry
            || self.superseded_by_outcome_retry
            || original.kind != request.kind
            || original.target != request.target
            || original.version != request.version
            || original.account_binding != request.account_binding
            || original.provider_quota_group != request.provider_quota_group
        {
            return Err(Error::Conflict);
        }
        if request.outcome_retry {
            if !matches!(
                original.kind,
                OperationKind::Model | OperationKind::Compaction
            ) || self.state != OperationState::Unknown
                || self.send_count == 0
                || self.settled
                || !self.unknown_usage
                || !matches!(self.result, Some(ExternalResult::Ambiguous(_)))
                || matches!(
                    self.unsettled_result,
                    Some(ExternalResult::Applied { .. } | ExternalResult::Failed { .. })
                )
                || original.input != request.input
                || original.reserve != request.reserve
                || original.quantities != request.quantities
                || original.price != request.price
                || original.pricing != request.pricing
                || original.scope != request.scope
                || original.extension.is_some()
                || request.extension.is_some()
            {
                return Err(Error::Conflict);
            }
        } else if !matches!(
            self.result,
            Some(ExternalResult::Failed {
                retry_after: Some(_),
                ..
            })
        ) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Saves recovery metadata without changing an admitted model input.
    #[doc(hidden)]
    pub fn set_model_recovery_proof(
        &mut self,
        claim: &Claim,
        proof: RecoveryProof,
        now: u64,
    ) -> Result<()> {
        if self.run != claim.run {
            return Err(Error::PermissionDenied);
        }
        if self.retired
            || !self.is_unsent_intent()
            || !matches!(
                self.request.kind,
                OperationKind::Model | OperationKind::Compaction
            )
        {
            return Err(Error::Conflict);
        }
        if self.request.recovery_proof.is_none() {
            self.request.set_recovery_proof(proof, now)?;
        }
        Ok(())
    }

    /// A reservation with no dispatch, replay or result evidence.
    pub fn is_unsent_intent(&self) -> bool {
        self.state == OperationState::Intent
            && self.send_count == 0
            && self.send_generation.is_none()
            && self.replay_proof_generation.is_none()
            && self.result.is_none()
            && self.unsettled_result.is_none()
            && self.usage_observations.is_empty()
            && !self.settled
            && !self.unknown_usage
    }
    /// A model intent whose recovery proof has not been saved.
    #[doc(hidden)]
    pub fn is_unprepared_model_intent(&self) -> bool {
        matches!(
            self.request.kind,
            OperationKind::Model | OperationKind::Compaction
        ) && self.request.recovery_proof.is_none()
            && self.is_unsent_intent()
    }

    /// Cancelled external intents without dispatch evidence need no adapter cleanup.
    pub fn abortable_on_cancel(&self) -> bool {
        self.before_body()
    }
    /// Usage evidence in the context of the durable operation and its settlement.
    pub fn usage_outcome(&self) -> UsageOutcome<'_> {
        let Some(result) = self.preferred_result() else {
            return UsageOutcome::Pending;
        };
        let closed_with_evidence = self.state == OperationState::Unknown
            && (self.unsettled_result.is_some()
                || !self.usage_observations.is_empty()
                || (self.result_metadata_only && self.usage_receipt.is_some()));
        match result.usage_outcome() {
            UsageOutcome::Measured(usage) if !self.settled || closed_with_evidence => {
                UsageOutcome::Unresolved {
                    reason: UsageIssue::SettlementUnverified,
                    reported: Some(usage),
                }
            }
            outcome => outcome,
        }
    }

    /// Read the diagnostic retained alongside the result and settlement evidence.
    pub fn provider_diagnostic(&self) -> Option<&ProviderDiagnostic> {
        self.unsettled_result
            .as_ref()
            .and_then(ExternalResult::provider_diagnostic)
            .or_else(|| {
                self.result
                    .as_ref()
                    .and_then(ExternalResult::provider_diagnostic)
            })
    }
    /// Only a settled, explicitly correctable tool failure whose protocol answer
    /// was checkpointed may cease blocking successful completion.
    pub fn model_repair_acknowledged(&self, run: &RunRecord) -> bool {
        self.settled
            && self.run == run.handle
            && self.state == OperationState::Failed
            && self.request.kind == OperationKind::Tool
            && matches!(
                &self.result,
                Some(ExternalResult::Failed {
                    retry_after: None,
                    repair_hint: Some(_),
                    ..
                }) | Some(ExternalResult::Failed {
                    usage: Usage {
                        non_billable: Some(NonBillableReason::RetryableNotSent),
                        ..
                    },
                    retry_after: None,
                    ..
                })
            )
            && run
                .checkpoint
                .as_ref()
                .is_some_and(|cp| cp.payload["tool_repair"]["operations"][&self.id] == true)
    }
    /// The child receipt is a Run identity, never this operation's identity.
    pub fn child_handle(&self) -> Result<RunHandle> {
        if self.request.kind != OperationKind::ChildRun {
            return Err(Error::Conflict);
        }
        let handle = match &self.result {
            Some(ExternalResult::Accepted { external_id }) => RunHandle {
                tenant: self.run.tenant.clone(),
                id: external_id.clone(),
            },
            Some(ExternalResult::Applied { output, .. }) if self.settled => {
                serde_json::from_value(output.clone()).map_err(|_| Error::Conflict)?
            }
            _ => return Err(Error::Conflict),
        };
        if handle.tenant != self.run.tenant || handle.id == self.id {
            return Err(Error::Conflict);
        }
        Ok(handle)
    }
    /// A result persisted by a fenced observer, sufficient for this attempt's
    /// pinned price and quantity contract. Late unfenced observations are excluded.
    pub fn saved_settlement_result(&self) -> Result<Option<&ExternalResult>> {
        let Some(result) = self.unsettled_result.as_ref() else {
            return Ok(None);
        };
        result.validate_evidence()?;
        // This is a sufficiency probe. Malformed observations remain evidence,
        // but must not prevent lookup from supplying corrected measurements.
        // record still validates every new result before changing balances.
        Ok((self
            .request
            .settlement_result(result)
            .is_ok_and(|amount| amount.is_some())
            && self.settlement_allowance(result, u64::MAX).is_ok()
            && self.validate_result_send().is_ok())
        .then_some(result))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookupFailure {
    PermissionDenied,
    Rejected(u16),
    Configuration,
    Transport,
    ResponseRead,
    ResponseDecode,
    ResponseByteLimit,
    IdentityMismatch,
}

// Keep lookup results inline: callers forward the receipt directly to atomic settlement.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Lookup {
    /// An authoritative result or a verified observation of an uncertainty
    /// boundary for this operation and attempt.
    Found(ExternalResult),
    Pending,
    Unknown,
    NotFound {
        scope: String,
    },
    Unavailable(LookupFailure),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub version: String,
    pub account: String,
    pub permission: String,
    pub capability: String,
    pub input_schema: Value,
    pub output_schema: Value,
    pub side_effect: bool,
    /// Operation timeout in milliseconds.
    pub timeout: u64,
    pub max_output_bytes: usize,
    pub reserve: Amount,
    pub quantities: BTreeMap<String, u64>,
    pub conflict_scope: Option<String>,
    pub retry: RetryPolicy,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    /// Minimum wait before the next attempt, in milliseconds.
    pub backoff: u64,
    /// Maximum time since the first attempt, in milliseconds.
    pub max_elapsed: u64,
}
impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            backoff: 1_000,
            max_elapsed: 60_000,
        }
    }
}
/// A one-way worker shutdown signal shared by the host and its dispatches.
#[derive(Clone, Debug, Default)]
pub struct DispatchStop(tokio::sync::watch::Sender<bool>);

impl DispatchStop {
    /// Stop admitting new sends. Bodies already admitted continue normally.
    pub fn request(&self) {
        self.0.send_replace(true);
    }

    pub fn is_requested(&self) -> bool {
        *self.0.borrow()
    }

    pub(crate) async fn requested(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|requested| *requested).await;
    }
}

type BodyReleaseRequest = tokio::sync::oneshot::Sender<Result<()>>;
type BodyReleaseRequests = tokio::sync::mpsc::Sender<BodyReleaseRequest>;

/// Authorization bound to a stored attempt and its pinned price.
#[derive(Clone, Debug)]
pub struct ManagedSend {
    claim: Claim,
    operation: String,
    attempt: u32,
    pricing: Box<crate::models::PricingSnapshot>,
    reserve: Amount,
    stage: std::sync::Arc<std::sync::atomic::AtomicU8>,
    poll_id: Option<String>,
    body_requests: Option<BodyReleaseRequests>,
}

impl ManagedSend {
    const UNUSED: u8 = 0;
    const AWAITING_BODY: u8 = 2;
    const BODY_RELEASED: u8 = 3;
    const REVOKED: u8 = 4;

    /// Revoke further use if the adapter has not released its request body.
    pub fn revoke_if_not_sent(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.stage
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |stage| {
                matches!(stage, Self::UNUSED | Self::AWAITING_BODY).then_some(Self::REVOKED)
            })
            .is_ok()
    }

    /// An adapter that receives `managed_send` has priced usage and must release
    /// its body here (or through `authorize`). A billed or accepted result
    /// without that release is held as an ambiguous outcome.
    /// Obtain durable admission before handing any required body bytes to the transport.
    /// The one instant that decides is the time the store gate reads inside its
    /// transaction: what it permits counts as sent, whatever happens until the first frame.
    pub async fn begin_body(&self) -> Result<()> {
        if self.stage.load(std::sync::atomic::Ordering::Acquire) != Self::AWAITING_BODY {
            return Err(Error::Closed);
        }
        let requests = self.body_requests.as_ref().ok_or(Error::Closed)?;
        let (reply, result) = tokio::sync::oneshot::channel();
        requests.send(reply).await.map_err(|_| Error::Closed)?;
        result.await.map_err(|_| Error::Closed)?
    }

    pub(crate) fn body_released(&self) {
        self.stage
            .store(Self::BODY_RELEASED, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn with_body_requests(mut self, requests: BodyReleaseRequests) -> Self {
        self.body_requests = Some(requests);
        self
    }

    pub(crate) fn new(claim: &Claim, op: &Operation) -> Option<Self> {
        Some(Self {
            claim: claim.clone(),
            operation: op.id.clone(),
            attempt: op.request.attempt,
            pricing: op.request.pricing.clone()?,
            reserve: op.request.reserve,
            stage: Default::default(),
            poll_id: None,
            body_requests: None,
        })
    }

    pub(crate) fn for_lookup(claim: &Claim, op: &Operation) -> Option<Self> {
        if op.settled {
            return None;
        }
        let id = match op.result.as_ref() {
            Some(ExternalResult::Applied {
                external_id: Some(id),
                ..
            }) => Some(id.as_str()),
            _ => op.accepted_external_id.as_deref(),
        }?;
        let mut grant = Self::new(claim, op)?;
        grant.poll_id = Some(id.to_owned());
        Some(grant)
    }

    fn matches(&self, context: &ToolContext, pricing: &crate::models::PricingSnapshot) -> bool {
        self.claim == context.claim
            && self.operation == context.operation
            && self.attempt == context.attempt
            && self.pricing.as_ref() == pricing
    }

    /// The persisted remote ID of an accepted operation on this binding.
    pub fn poll_id(
        &self,
        context: &ToolContext,
        pricing: &crate::models::PricingSnapshot,
    ) -> Option<&str> {
        self.poll_id
            .as_deref()
            .filter(|_| self.matches(context, pricing))
    }

    /// Consume the grant at the handoff of a prepared request for sending.
    pub async fn authorize(
        &self,
        context: &ToolContext,
        pricing: &crate::models::PricingSnapshot,
        required: Amount,
    ) -> Result<()> {
        self.authorize_tracked(context, pricing, required)?;
        self.begin_body().await
    }

    /// Authorize an HTTP request whose required body calls `begin_body` before
    /// releasing any payload to the transport.
    pub fn authorize_tracked(
        &self,
        context: &ToolContext,
        pricing: &crate::models::PricingSnapshot,
        required: Amount,
    ) -> Result<()> {
        self.consume(context, pricing, required)
    }

    /// Check the binding before doing local preparation, without consuming it.
    pub fn check(
        &self,
        context: &ToolContext,
        pricing: &crate::models::PricingSnapshot,
        required: Amount,
    ) -> Result<()> {
        use std::sync::atomic::Ordering;
        if !self.matches(context, pricing)
            || self.poll_id.is_some()
            || self.reserve.tokens < required.tokens
            || self.reserve.micro_usd < required.micro_usd
            || self.stage.load(Ordering::Acquire) != Self::UNUSED
        {
            return Err(Error::ReservationDenied);
        }
        Ok(())
    }

    fn consume(
        &self,
        context: &ToolContext,
        pricing: &crate::models::PricingSnapshot,
        required: Amount,
    ) -> Result<()> {
        use std::sync::atomic::Ordering;
        self.check(context, pricing, required)?;
        self.stage
            .compare_exchange(
                Self::UNUSED,
                Self::AWAITING_BODY,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| Error::ReservationDenied)?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub managed_send: Option<ManagedSend>,
    pub recovery_proof: Option<RecoveryProof>,
    pub claim: Claim,
    pub principal: String,
    pub operation: String,
    pub attempt: u32,
    /// Absolute operation/Run deadline in Unix milliseconds (Clock epoch).
    pub deadline: Option<u64>,
    /// Primary permission required by the caller.
    pub permission: String,
    /// Other grants required by the same call, including across recovery lookups.
    pub additional_permissions: Vec<String>,
    pub account_binding: String,
}
impl ToolContext {
    pub(crate) fn required_permissions(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.permission.as_str())
            .chain(self.additional_permissions.iter().map(String::as_str))
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDescriptor>,
    pub max_output: u64,
    pub metadata: Value,
    pub images: Vec<crate::images::ImageReference>,
    pub attachments: Vec<crate::attachments::Attachment>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelReply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub complete: bool,
    pub metadata: Value,
}
/// JSON parser coordinates: one-based line/byte column (column 0 for empty input),
/// zero-based byte offset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonPosition {
    pub line: usize,
    pub column: usize,
    pub byte_offset: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Trusted host classification; never inferred from a code or path.
    pub repair: DiagnosticRepair,
    /// Content observed by the validator, not a global workspace generation.
    pub observation: Option<ArtifactObservation>,
    pub code: String,
    pub severity: String,
    /// Instance JSON Pointer (or business diagnostic location).
    pub path: String,
    /// Schema JSON Pointer for schema diagnostics.
    pub schema_path: Option<String>,
    pub artifact: Option<String>,
    pub file: Option<String>,
    pub field: Option<String>,
    /// Half-open byte span in the diagnostic target.
    pub span: Option<(u64, u64)>,
    pub position: Option<JsonPosition>,
    pub cause: String,
    pub hint: String,
}
/// One classification supplies repair owner, write permission and repairability.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiagnosticRepair {
    Agent,
    Host,
    Operator,
    Unknown,
}
impl DiagnosticRepair {
    pub fn agent_can_write(self) -> bool {
        self == Self::Agent
    }
    pub fn repairable(self) -> bool {
        self.agent_can_write()
    }
}
/// The host binds a stable artifact identity to the bytes/revision it checked.
/// Supply a content digest when rewriting identical bytes advances storage revisions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactObservation {
    pub artifact: String,
    pub version: ArtifactVersion,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactVersion {
    ContentDigest(String),
    Revision(String),
}
/// Every blocking diagnostic must explicitly permit Agent repair.
pub fn diagnostics_agent_repairable(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|d| d.severity == "error")
        && diagnostics.iter().all(|d| {
            matches!(d.severity.as_str(), "info" | "warning")
                || (d.severity == "error" && d.repair.repairable())
        })
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValidationReceipt {
    pub hash: String,
    pub basis_revision: u64,
    pub config_version: String,
    pub validator: String,
    pub validator_version: String,
    pub passed: bool,
    /// Trusted validator classification, bound to the same candidate and version.
    pub repairable: bool,
    pub diagnostics: Vec<Diagnostic>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Completion {
    pub id: String,
    pub output: Value,
    pub receipt: ValidationReceipt,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub account: String,
    pub token_percent: Option<u8>,
    pub cost_percent: Option<u8>,
    pub quantity_percent: BTreeMap<String, u8>,
    pub used: Amount,
    pub limit: Amount,
}

/// Default capacity-queue wait, in milliseconds, for a Run without a deadline.
pub const CAPACITY_WAIT_MS: u64 = 60_000;

/// Host time source. Every time and duration carried as `u64` by this crate is in
/// **milliseconds**: absolute values (deadlines, lease expiry, retention and
/// recovery boundaries, `created_at`) are Unix milliseconds in the epoch this
/// clock reports, and durations (timeouts, leases, backoff, `max_elapsed`,
/// retention periods) are milliseconds added to such a value. Never mix in seconds.
/// Arithmetic on them is checked or saturating. Real-time sleeps use
/// `Duration::from_millis`. A persistent store shares one epoch across workers;
/// a fake clock may start at 0.
pub trait Clock: Send + Sync {
    /// Current time in Unix milliseconds. This must be nonblocking and must
    /// not call the store because admission can sample it under store locks.
    fn now(&self) -> u64;
    /// Completes once `now() >= deadline`; `deadline` is absolute Unix milliseconds.
    /// A deadline already in the past completes immediately.
    fn wait_until(&self, deadline: u64) -> impl std::future::Future<Output = ()> + Send;
}
pub trait Policy: Send + Sync {
    fn authorize(&self, run: &RunRecord, target: &str, permission: &str) -> Result<()>;
    /// The worker's shutdown signal. Return a clone of the same signal for
    /// each dispatch. On stop the runtime releases no further body and closes
    /// each unsent attempt; the next dispatch admits it again.
    fn dispatch_stop(&self) -> Option<DispatchStop> {
        None
    }
    /// Selects the quota group for an authorized new operation, including an
    /// image tool or model compaction. Hosts must route the actual provider
    /// call within that group. Recovery and retries keep the stored group.
    fn provider_quota_group(
        &self,
        _run: &RunRecord,
        _request: &DispatchRequest,
    ) -> Result<Option<String>> {
        Ok(None)
    }
    /// Selects shared budget accounts just before a new dispatch reservation.
    /// The timestamp is the reservation store's Unix milliseconds. The store
    /// checks any returned window with the same clock under its admission locks.
    /// The driver retries selection if that time falls outside the window.
    /// Replays use the saved reservation. By default, this returns the accounts
    /// on the request with no time restriction. For a dynamically quoted model request under
    /// Shrink, the reserve and output limit are provisional. The store computes
    /// both from the locked balances of the selected and Run account chains.
    fn shared_budget_accounts(
        &self,
        _run: &RunRecord,
        request: &DispatchRequest,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<SharedBudgetSelection>> + Send {
        async {
            Ok(SharedBudgetSelection {
                accounts: request.shared_budget_accounts.clone(),
                window: None,
            })
        }
    }
    /// Allows one separately charged replacement of an unqueryable model call.
    /// Opt in only for model requests without provider-side business effects.
    fn allow_model_outcome_retry(&self, _run: &RunRecord, _request: &DispatchRequest) -> bool {
        false
    }
    fn observations(&self) -> Option<&crate::ObservationStream> {
        None
    }
    /// An optional local development debugger, scoped to its own launch.
    fn debugger(&self) -> Option<&crate::dap::Control> {
        None
    }
    /// An empty chain leaves the ordinary authorization decision in force.
    fn approval_routes(
        &self,
        _run: &RunRecord,
        _op: &Operation,
        _permission: &str,
    ) -> Vec<crate::ApprovalRoute> {
        Vec::new()
    }
    /// Returning None signals a reviewer disconnect. Dropping the future closes
    /// the request at the host. Its response must belong to this request ID.
    fn review(
        &self,
        _request: crate::ApprovalRequest,
    ) -> impl std::future::Future<Output = Option<crate::ApprovalDecision>> + Send {
        async { None }
    }
}
pub trait ModelPort: Send + Sync {
    /// Byte weight needed to resolve and encode an external attachment at send.
    /// Wrappers that route or delegate preparation should forward this estimate
    /// to the adapter selected for the request.
    fn external_attachment_weight(
        &self,
        input: &crate::attachments::ExternalAttachment,
    ) -> Result<usize> {
        input.inline_preparation_weight()
    }

    fn supports_output_schema(&self) -> bool {
        false
    }
    /// Pure admission check for retained model inputs, without resolving payloads
    /// or sending inference. Return MODEL_ATTACHMENT_LIMIT for size/count
    /// failures so the driver can demote replayed media or return repairable tool feedback.
    fn check_input_attachments(
        &self,
        _attachments: &[crate::attachments::Attachment],
        _images: &[crate::images::ImageReference],
    ) -> Result<()> {
        Ok(())
    }
    /// A host port may route summary requests to a different configured model.
    /// prepare/invoke/lookup must route by the request's model, including recovery.
    fn compaction_limits(&self) -> ModelLimits {
        self.limits()
    }
    /// Fix attachment identity and prepare authorized local bytes before sizing
    /// and reservation. External transport resolution may wait until invoke.
    fn prepare_request(
        &self,
        _run: &RunRecord,
        request: ModelRequest,
    ) -> impl std::future::Future<Output = Result<PreparedModelRequest>> + Send {
        async move { PreparedModelRequest::text(request) }
    }
    /// Only declared adapters are prepared; ordinary local tools need no proof.
    fn requires_recovery_preparation(&self) -> bool {
        false
    }
    /// Receives the final model input. Invocation and lookup use the same input.
    /// The driver saves the proof before sending, including when Shrink
    /// finalizes the input at reservation time.
    fn prepare_recovery(
        &self,
        _context: &PreparationContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Option<RecoveryProof>>> + Send {
        async move { Ok(None) }
    }

    fn cancel(
        &self,
        _context: &ToolContext,
    ) -> impl std::future::Future<Output = Result<Progress>> + Send {
        async move { Ok(Progress::Unknown) }
    }
    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::default()
    }
    fn limits(&self) -> ModelLimits;
    fn pricing_snapshot(&self, _model: &str) -> Option<crate::models::PricingSnapshot> {
        None
    }
    fn input_upper_bound(&self, request: &PreparedModelRequest) -> Result<u64>;
    /// An independent input ceiling to consider when deciding whether to compact.
    /// Return None when only the combined context bound applies.
    fn compaction_input_limit(&self, _request: &PreparedModelRequest) -> Option<u64> {
        None
    }
    /// Recovery scope and retention in milliseconds; the driver pins
    /// `recovery_until = Clock::now() + retention` (checked).
    fn recovery(&self) -> Option<(String, u64)> {
        None
    }
    fn invoke(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    fn lookup(
        &self,
        context: &ToolContext,
        request: PreparedModelRequest,
    ) -> impl std::future::Future<Output = Result<Lookup>> + Send;
}
pub trait Tool: Send + Sync {
    /// Derive observations from the pinned input and settled output. Pure and
    /// deterministic, so replay after a crash yields the same checkpoint.
    fn progress(&self, _input: &Value, _output: &Value) -> Result<Vec<ToolProgress>> {
        Ok(vec![])
    }
    fn pricing_snapshot(&self) -> Option<crate::models::PricingSnapshot> {
        None
    }
    /// Recheck live authorization for this exact model input before either a new
    /// invocation or replaying a settled result into model history. This hook
    /// must not acquire or expose the referenced content.
    ///
    /// Return `Error::InvalidToolInput` with a JSON Pointer and a model-safe
    /// hint for a correctable input to a new call. Runtime answers that call
    /// with `TOOL_INPUT_INVALID` before quoting or starting an attempt. On a
    /// saved attempt the same error denies replay. Use `PermissionDenied` for
    /// Run, principal, phase or grant failures that the model cannot correct.
    fn authorize_input(
        &self,
        _run: &RunRecord,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }
    fn authorize_result(
        &self,
        _run: &RunRecord,
        _output: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }
    /// Preflight the complete request and quote any floor above the descriptor's
    /// configured reserve. Runtime reserves the maximum of both. Return
    /// `InvalidToolInput` only for caller input that the Agent can correct;
    /// host configuration, permission, storage and other failures remain ordinary errors.
    fn quote(
        &self,
        _run: &RunRecord,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Amount>> + Send {
        async move { Ok(Amount::default()) }
    }
    /// Checks whether this tool can use the Runtime's control store.
    /// The address identifies a live store allocation and must never be dereferenced.
    /// A Sandbox tool must implement this check; the default refuses it, so a
    /// wrapper that forwards only the execution cannot write to another store.
    fn matches_control_store(&self, _store: *const ()) -> bool {
        self.operation_kind() != OperationKind::Sandbox
    }
    /// Resource admission class; execution tools reserve Sandbox slots.
    fn operation_kind(&self) -> OperationKind {
        OperationKind::Tool
    }
    /// Require a host approval chain before any new physical send.
    fn requires_approval(&self) -> bool {
        false
    }

    /// Only declared adapters are prepared; ordinary local tools need no proof.
    fn requires_recovery_preparation(&self) -> bool {
        false
    }
    fn prepare_recovery(
        &self,
        _context: &PreparationContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<Option<RecoveryProof>>> + Send {
        async move { Ok(None) }
    }

    fn requires_dispatch_preparation(&self) -> bool {
        false
    }

    /// Prepare a local result after approval and before marking the attempt
    /// sent. Implementations must be safe to retry under the same operation
    /// identity and persist any metadata needed for lookup before returning.
    fn prepare_dispatch(
        &self,
        _context: &ToolContext,
        _input: &Value,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Request a stop for a previously sent operation after its execution grant is revoked.
    fn stop_revoked(
        &self,
        _context: &ToolContext,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    fn cancel(
        &self,
        _context: &ToolContext,
        _input: Value,
    ) -> impl std::future::Future<Output = Result<Progress>> + Send {
        async move { Ok(Progress::Unknown) }
    }
    fn descriptor(&self) -> ToolDescriptor;
    /// Return a receipt for a known effect or rejection. The runtime classifies
    /// `InvalidToolInput`, `PermissionDenied`, `NotFound`, `RequestByteLimit` and
    /// `Unsupported` as pre-effect errors. Use those variants only when the
    /// request has been rejected before execution.
    ///
    /// A transient pre-send fault can return `ExternalResult::retryable_not_sent`.
    /// An effect that may have happened requires `ExternalResult::ambiguous`.
    fn invoke(
        &self,
        context: &ToolContext,
        input: Value,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    fn lookup(
        &self,
        context: &ToolContext,
        input: Value,
    ) -> impl std::future::Future<Output = Result<Lookup>> + Send;
}
/// Host supplies limits and business-specific diagnostic classification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepairPolicy {
    /// Maximum repairs of rejected final submissions and completion-tool validation.
    pub max_repairs: Option<u64>,
    /// Maximum validation repair time in milliseconds from the first validation repair.
    pub max_elapsed: Option<u64>,
    /// Stop on this many occurrences of the same observed failure, including cycles.
    /// `None` disables this stop; budget, deadline and cancellation remain active.
    #[serde(deserialize_with = "deserialize_no_progress_limit")]
    pub max_no_progress: Option<std::num::NonZeroU64>,
}
fn deserialize_no_progress_limit<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<std::num::NonZeroU64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<std::num::NonZeroU64>::deserialize(deserializer)
}
impl Default for RepairPolicy {
    fn default() -> Self {
        Self {
            max_repairs: None,
            max_elapsed: None,
            max_no_progress: std::num::NonZeroU64::new(3),
        }
    }
}
pub trait Validator: Send + Sync {
    /// Return the current identity of all mutable state checked by an
    /// acknowledgement tool. Opt in explicitly when using ValidatedAck.
    fn completion_basis(&self, _run: &RunRecord) -> Result<String> {
        Err(Error::Unsupported("validated acknowledgement basis".into()))
    }
    /// Choose the model repair surface for a final candidate rejected by this validator.
    fn repair_target(&self, _receipt: &ValidationReceipt) -> RepairTarget {
        RepairTarget::Workspace
    }
    fn repair_policy(&self) -> RepairPolicy {
        RepairPolicy::default()
    }
    fn validate(&self, run: &RunRecord, candidate: &Value) -> Result<ValidationReceipt>;
}
pub trait Finalizer: Send + Sync {
    fn finalize(
        &self,
        run: &RunRecord,
        candidate: Value,
        receipt: ValidationReceipt,
    ) -> Result<Completion>;

    /// Confirm the host's intermediate-phase operation under the current claim,
    /// after final validation and before the control store seals the phase.
    ///
    /// Use the operation ID to deduplicate retries across lease takeovers and
    /// require a confirmed receipt before returning success. A returned error
    /// leaves the phase open for retry. Hosts that perform no operation can use
    /// the default implementation. Use the claim to fence host-side writes.
    fn complete_phase(
        &self,
        _claim: &Claim,
        _operation_id: &str,
        _run: &RunRecord,
        _candidate: &Value,
        _receipt: &ValidationReceipt,
    ) -> Result<()> {
        Ok(())
    }

    /// Erase phase-owned payloads outside the control store, close old grants,
    /// and return the authorized projection for the next conversation.
    /// Called after sealing. Retry by Run and phase identity until all backends
    /// acknowledge deletion. The operation must be idempotent.
    /// A cancelled Run also calls this to finish the erasure; its returned
    /// projection is ignored. While it reports `Error::Pending`, a service
    /// handler must yield with a later `ready_at`.
    fn prepare_next_phase(&self, _run: &RunRecord, _seal: &PhaseSeal) -> Result<PhaseInput> {
        Err(Error::Unsupported("phase payload handoff".into()))
    }
}
pub trait SecretProvider: Send + Sync {
    fn with_secret<R: Send>(
        &self,
        context: &ToolContext,
        target: &str,
        use_secret: impl FnOnce(&[u8]) -> Result<R> + Send,
    ) -> impl std::future::Future<Output = Result<R>> + Send;
}
pub trait RunStore: Send + Sync {
    /// Support for the atomic seal/scrub and fenced phase handoff.
    fn supports_phases(&self) -> bool {
        false
    }
    fn seal_phase(
        &self,
        _claim: &Claim,
        _expected_revision: u64,
        _output: Value,
        _receipt: ValidationReceipt,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        async { Err(Error::Unsupported("intermediate finalization".into())) }
    }
    fn open_phase(
        &self,
        _claim: &Claim,
        _expected_revision: u64,
        _input: PhaseInput,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        async { Err(Error::Unsupported("intermediate finalization".into())) }
    }
    /// True when the store atomically applies the requested transcript policy
    /// and preserves account, attempt and completion metadata.
    fn supports_transcript_purge(&self) -> bool {
        false
    }
    /// Extend the current owner's lease without changing RunRecord::revision.
    /// `Renewed` returns the persisted Claim. Checkpoint CAS remains valid
    /// across same-generation heartbeats.
    /// `Released` confirms this claim sealed an intermediate phase while
    /// its lease was valid at `now` and no new claim has been issued.
    /// Neither result grants access beyond the current owner fence.
    /// Expired leases and mismatched worker/generation return OwnershipLost.
    /// `now` is Unix milliseconds and `lease` is a nonzero duration in
    /// milliseconds; the expiry only moves forward (`max(old, now + lease)`).
    fn renew(
        &self,
        claim: &Claim,
        now: u64,
        lease: u64,
    ) -> impl std::future::Future<Output = Result<RenewOutcome>> + Send;
    /// Strongly consistent lookup of the original request: an equal spec finds
    /// its run, a conflicting spec returns Conflict, and None proves absence.
    fn find_request(
        &self,
        spec: &RunSpec,
    ) -> impl std::future::Future<Output = Result<Option<RunHandle>>> + Send;
    /// Atomically admit a request or return the run for the same original spec;
    /// concurrent equal requests must never create more than one run. Children
    /// of phased Runs must be started with `admit_child`.
    fn start(&self, spec: RunSpec) -> impl std::future::Future<Output = Result<RunHandle>> + Send;
    /// Fence the parent and atomically persist a child, queue entry, lifetime slot,
    /// and its handle in the parent operation. Equal input is idempotent; any
    /// changed spec (including account/config) conflicts. For a phased parent the
    /// logical key and receipt are scoped to the current open phase. For an
    /// unphased parent existing receipts remain readable after cancellation or
    /// deadline. Ancestor Session reuse is rejected. No external send occurs.
    /// Trusted persistence boundary: callers must authorize through Runtime or
    /// host policy before entering the transaction; the store invokes no policy.
    fn admit_child(
        &self,
        claim: &Claim,
        operation_key: &str,
        spec: RunSpec,
        now: u64,
    ) -> impl std::future::Future<Output = Result<RunHandle>> + Send;
    fn get(&self, run: &RunHandle) -> impl std::future::Future<Output = Result<RunRecord>> + Send;
    /// Look up a Run for an embedded protocol adapter. Stores that also admit
    /// execution-service roots must return NotFound for those roots.
    fn get_embedded(
        &self,
        handle: &RunHandle,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send {
        self.get(handle)
    }
    /// `now` is Unix milliseconds and `lease` is a nonzero duration in
    /// milliseconds; the owner is valid while `now < lease_until`.
    /// Returns `Pending("terminal settlement")` during a terminal settlement
    /// backoff. The current retry time is available in the Run record.
    fn claim(
        &self,
        run: &RunHandle,
        worker: &str,
        now: u64,
        lease: u64,
    ) -> impl std::future::Future<Output = Result<Claim>> + Send;
    fn check(
        &self,
        claim: &Claim,
        now: u64,
        new_work: bool,
    ) -> impl std::future::Future<Output = Result<RunRecord>> + Send;
    fn checkpoint(
        &self,
        claim: &Claim,
        expected: u64,
        checkpoint: Checkpoint,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn cancel(
        &self,
        run: &RunHandle,
        reason: &str,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// The runtime's cancellation entry point. Check the owner and accept
    /// cancellation atomically. Hosts with separate authority can use cancel.
    fn cancel_claim(
        &self,
        claim: &Claim,
        reason: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn terminate(
        &self,
        claim: &Claim,
        terminal: Terminal,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// End a Run from durable state after its latest claim expires. The host
    /// authorizes the Run and supplies the current clock time. A different
    /// worker or generation, or a still-live stored lease, returns
    /// `OwnershipLost`. Closes unreleased sends at zero, including when they
    /// are the only remaining reservations. After the pinned recovery window
    /// ends, charges unresolved released sends at the greater of their pinned
    /// reservations and valid, representable observations for each budget
    /// dimension. Invalid and overflowing components are excluded from the
    /// charge, and the evidence is retained on the attempt. Token overflow in
    /// valid counters exhausts token-limited accounts. The terminal Run
    /// must have confirmed stop and cleanup, including any resource extension.
    /// Released Sandbox attempts also require physical reclamation in the execution ledger.
    /// A completed child's admission closes at zero after the store verifies
    /// the child's terminal state, cleanup, and settlement in the transaction.
    /// Existing terminal reasons survive. Repeating the call with the same
    /// expired claim has no additional effect.
    ///
    /// Returns `Pending` when an attempt has sufficient evidence for ordinary
    /// settlement or an unreviewed late result. Reconcile or reject that
    /// observation using the current claim. Descendant Runs must be terminal,
    /// cleaned up and settled. Stop, cleanup, execution reclamation and
    /// descendant readiness are checked even when no reservations remain.
    /// The transition leaves the Run and its reservations unchanged on failure.
    fn terminate_at_reservation(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn finalize(
        &self,
        claim: &Claim,
        completion: Completion,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn wait(
        &self,
        claim: &Claim,
        reason: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn cleanup(
        &self,
        claim: &Claim,
        stop: Progress,
        cleanup: Progress,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}
pub trait BudgetAuthority: Send + Sync {
    fn create_account_with_policy(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
        policy: AccountPolicy,
    ) -> impl std::future::Future<Output = Result<String>> + Send;
    /// Fenced, zero-charge finalization admission; does not authorize new I/O.
    fn finalization_allowed(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn exhaust(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn create_account(
        &self,
        tenant: &str,
        limit: Amount,
        parent: Option<String>,
    ) -> impl std::future::Future<Output = Result<String>> + Send;
    fn account(&self, id: &str) -> impl std::future::Future<Output = Result<Account>> + Send;
    fn remaining(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Amount>> + Send;
    fn warnings(
        &self,
        claim: &Claim,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Vec<Warning>>> + Send;
}
pub trait OperationStore: Send + Sync {
    /// Samples the store clock used to select and validate shared budget windows.
    fn budget_selection_time(&self) -> impl std::future::Future<Output = Result<u64>> + Send;

    /// List late observations under a live claim. Verified results can be
    /// adopted through `record` and settled against the original attempt.
    fn late_results(
        &self,
        _claim: &Claim,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<Vec<LateResult>>> + Send {
        async { Err(Error::Unsupported("late results".into())) }
    }

    /// Reject one identified late observation under a live claim. Rejection is
    /// idempotent, preserves the original attempt and its accounting, and
    /// remains effective if the stale worker repeats the same observation.
    fn reject_late_result(
        &self,
        _claim: &Claim,
        _observation: &LateResult,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async { Err(Error::Unsupported("late results".into())) }
    }

    /// Atomic append or resolution under the operation and owner fence.
    fn approval(
        &self,
        _claim: &Claim,
        _operation: &str,
        _update: crate::ApprovalUpdate,
        _now: u64,
    ) -> impl std::future::Future<Output = Result<crate::ApprovalEntry>> + Send {
        async { Err(Error::Unsupported("operation approval ledger".into())) }
    }
    /// Persist adapter evidence under the current claim without settling.
    /// Competing evidence is ordered under the same write lock as `record`.
    /// A complete saved result is immutable and can be recovered by a successor.
    /// The result releases the send slot for models, compaction, tools, and retries.
    /// Incomplete evidence retains reservations; stale observations never authorize
    /// settlement. After settlement, result is canonical and temporary copies clear.
    fn observe_result(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Persist usage separately from response bodies. The worker that released
    /// this send may retain usage after takeover. Settlement requires the current
    /// owner, and a retired or settled attempt cannot accept another receipt.
    fn observe_usage_receipt(
        &self,
        claim: &Claim,
        id: &str,
        usage: Usage,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Record a failed lookup under the active claim, without changing the receipt.
    fn record_lookup_failure(
        &self,
        claim: &Claim,
        id: &str,
        failure: LookupFailure,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn proven_unsent(
        &self,
        claim: &Claim,
        id: &str,
        scope: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Close a never-sent external attempt with zero usage. Atomically release
    /// its reservation and dispatch slot, and keep a failed audit record.
    /// Requires the current claim. A body-released attempt needs external
    /// settlement evidence, even if it has no receipt yet.
    fn abort_unsent(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send;
    /// Close an unsent attempt at its admission limit. The same owner
    /// generation may release its reservation even at lease expiry.
    fn abort_unsent_at_limit(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
        _reason: CloseReason,
    ) -> impl std::future::Future<Output = Result<ExternalResult>> + Send {
        self.abort_unsent(claim, id, now)
    }
    /// Atomically reserve the Run and selected shared account chains, pin the
    /// distinct accounts, and save the external intent before sending.
    /// ChildRun is rejected: internal children must use admit_child.
    /// A resource extension requires the matching settled lease and a single
    /// successor per source operation, checked in the admission transaction.
    fn begin(
        &self,
        claim: &Claim,
        request: DispatchRequest,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send {
        async move {
            self.begin_with(claim, request, ReservationOptions::new(&|| now, None))
                .await
        }
    }
    /// Samples the runtime clock for the attempt timestamp and checks the
    /// selection window with the store clock under the admission locks.
    /// A window mismatch returns SelectBudgetAgain and rolls back admission.
    /// An existing attempt uses its stored account set, timestamp and quote.
    fn begin_with(
        &self,
        claim: &Claim,
        request: DispatchRequest,
        options: ReservationOptions<'_>,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send;
    /// Saves a proof on an unsent model or compaction intent under the current
    /// admission fence. Leave the reserved input and accounts unchanged. If a
    /// proof was already saved, return that proof and its deadline unchanged.
    fn save_model_recovery_proof(
        &self,
        claim: &Claim,
        operation: &str,
        proof: RecoveryProof,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Operation>> + Send;
    fn list_operations(
        &self,
        run: &RunHandle,
    ) -> impl std::future::Future<Output = Result<Vec<Operation>>> + Send;
    fn operation(
        &self,
        run: &RunHandle,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<Operation>>> + Send;
    /// Record dispatch while leaving body release to [`Self::begin_body`].
    /// Every send, including a proven-not-sent replay, requires a fresh fence.
    /// A replay acquires a send slot again if result recording released it.
    /// A resource extension may only be sent before the previous lease expires.
    /// An `approval` consumes that specific permit with the send fence and
    /// budget check.
    fn mark_pending_send(
        &self,
        claim: &Claim,
        id: &str,
        approval: Option<&str>,
        now: u64,
        limit: Option<(u64, String)>,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Commit body release under the same locks used to settle an expired attempt.
    /// This is the only way to release a body. `now` is read inside that
    /// transaction; that one instant decides, and what the gate permits counts
    /// as sent, whatever happens until the first frame.
    /// When the driver times out waiting for admission, it drops the gate and
    /// lets the expiry sweep recover a still-unreleased attempt.
    fn begin_body(
        &self,
        claim: &Claim,
        id: &str,
        now: &(dyn Fn() -> Result<u64> + Sync),
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Settle expired unreleased attempts for a Run.
    fn settle_expired(
        &self,
        run: &RunHandle,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;

    /// Owner recovery for an operation whose saved Applied/Failed result is complete but
    /// whose usage never settled. Idempotent for the same command key, digest and
    /// typed request; returns its immutable receipt. A new key cannot claim an
    /// already recovered effect. Makes no provider
    /// call and takes no Run claim. Releases the reservation and unknown mark only by
    /// settling the corrected amount, and keeps the old usage, price basis and new usage
    /// in `Operation.recovery`. Stored evidence that still cannot be settled returns
    /// `UsageUnknown` and changes nothing. Callers authorize the operator before calling.
    fn settle_recovered(
        &self,
        run: &RunHandle,
        id: &str,
        recovery: SettlementRecovery,
        command: OwnerCommand,
        now: u64,
    ) -> impl std::future::Future<Output = Result<OwnerReceipt>> + Send;
    /// Explicit owner action that lifts the operator hold set by `settle_recovered` (or by the
    /// operator-action wait). Settling never resumes a Run; only this does. Refused with
    /// `Conflict` for a stale revision or an operation still awaiting the operator,
    /// `Closed` for cancellation/terminal state, `NotHeld` without a hold,
    /// `OwnershipLost` for a live claim, `Deadline` at/after the deadline, or the
    /// account admission error. All checks and the immutable receipt are atomic.
    /// The Run becomes `Queued`, its expired owner is cleared, and a worker must claim it.
    /// A repeated command returns its original receipt before checking current state.
    fn resume_held(
        &self,
        run: &RunHandle,
        expected_revision: u64,
        command: OwnerCommand,
        now: u64,
    ) -> impl std::future::Future<Output = Result<OwnerReceipt>> + Send;
    /// Read-only historical lookup, independent of the Run's current state.
    /// Keys are scoped to the store (Postgres schema); hosts authorize access.
    fn owner_receipt(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<OwnerReceipt>>> + Send;
    /// Settle a body rejected by the storage limit from its fenced usage receipt.
    /// Store the terminal cause with the settlement metadata. An already settled
    /// operation or an attempt without a usage receipt needs no write.
    fn settle_storage_limit(
        &self,
        claim: &Claim,
        id: &str,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Atomic result and settlement. Existing operations remain writable after cancellation.
    /// A weaker result may be ignored if stronger evidence has already been saved.
    /// A certified allowance debit commits with a new settlement. A resource
    /// extension settles against its pinned resource and expiry.
    fn record(
        &self,
        claim: &Claim,
        id: &str,
        result: ExternalResult,
        now: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotRequest {
    /// Quota group shared across operation kinds, tenants and Runs.
    pub provider_quota_group: Option<String>,
    pub key: String,
    pub tenant: String,
    pub run: String,
    pub kind: OperationKind,
}
#[derive(Clone, Debug)]
pub struct QueueEntry {
    pub key: String,
    pub tenant: String,
    pub scheduling: SchedulingPolicy,
    /// Absolute Unix milliseconds; at or after this time `dequeue` expires the
    /// entry with `QueueTimeout`. A Run without a deadline waits `CAPACITY_WAIT_MS`.
    pub deadline: u64,
}
/// Store-wide admission and operation concurrency configuration.
///
/// The default limit in each operation map is Run 16, Model 8, Tool 8,
/// Sandbox 2, ChildRun 4, Retry 8, and Compaction 2. Raising concurrency
/// requires headroom in every applicable scope. An absent operation kind or
/// a zero limit in any applicable scope disables admission into that scope.
#[derive(Clone, Debug)]
pub struct Capacity {
    /// Concurrency for host-assigned provider quota groups (empty by default).
    /// An unconfigured group has zero capacity.
    pub provider_quota: BTreeMap<String, usize>,
    /// Store-wide concurrency by operation kind.
    pub global: BTreeMap<OperationKind, usize>,
    /// Concurrency per tenant by operation kind.
    pub tenant: BTreeMap<OperationKind, usize>,
    /// Concurrency per Run by operation kind.
    pub run: BTreeMap<OperationKind, usize>,
    /// Store-wide queue capacity (default 64). Execution-service admission
    /// counts all unfinished service Runs against this bound.
    pub queue: usize,
    /// Per-tenant queue capacity (default 16). Execution-service admission
    /// counts all unfinished service Runs for the tenant against this bound.
    pub tenant_queue: usize,
    /// Unfinished service Runs per tenant and authenticated principal (default 8).
    pub service_principal_queue: usize,
    /// Concurrent execution-service Runs per tenant and authenticated source (default 8).
    pub service_source_runs: usize,
    /// Concurrent execution-service Runs per tenant and authenticated principal (default 8).
    pub service_principal_runs: usize,
}
impl Default for Capacity {
    fn default() -> Self {
        let limits = BTreeMap::from([
            (OperationKind::Run, 16),
            (OperationKind::Model, 8),
            (OperationKind::Tool, 8),
            (OperationKind::Sandbox, 2),
            (OperationKind::ChildRun, 4),
            (OperationKind::Retry, 8),
            (OperationKind::Compaction, 2),
        ]);
        Self {
            provider_quota: BTreeMap::new(),
            global: limits.clone(),
            tenant: limits.clone(),
            run: limits,
            queue: 64,
            tenant_queue: 16,
            service_principal_queue: 8,
            service_source_runs: 8,
            service_principal_runs: 8,
        }
    }
}
pub trait Scheduler: Send + Sync {
    fn acquire(&self, request: SlotRequest)
    -> impl std::future::Future<Output = Result<()>> + Send;
    fn release_slot(&self, key: &str) -> impl std::future::Future<Output = Result<()>> + Send;
    fn enqueue(&self, entry: QueueEntry) -> impl std::future::Future<Output = Result<()>> + Send;
    fn dequeue(
        &self,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Option<QueueEntry>>> + Send;
}
pub trait ControlStore: RunStore + BudgetAuthority + OperationStore + Scheduler {}
impl<T: RunStore + BudgetAuthority + OperationStore + Scheduler> ControlStore for T {}

/// Content identity for structured decisions and validation receipts.
/// Object key order is not semantic and may change through durable JSON stores.
pub fn digest(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    let mut value = value.clone();
    value.sort_all_objects();
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&value).expect("JSON value serializes"))
    )
}
