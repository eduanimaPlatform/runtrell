// SPDX-License-Identifier: Apache-2.0
//! Shared budget and queue policy evaluation, independent of persistence.
use crate::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReservationPolicy {
    Wait {
        /// Absolute Unix milliseconds (Clock epoch) until which a Run may wait for budget.
        until: u64,
    },
    Shrink {
        /// Host quality floor for the reserved output allowance. Does not require
        /// the provider to actually generate this many tokens; technical request
        /// bounds are independently supplied by ModelLimits.
        min_output_budget_tokens: u64,
    },
    EndRun,
    #[default]
    EndAccount,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountPolicy {
    pub tokens: bool,
    pub cost: bool,
    pub quantity_limits: BTreeMap<String, u64>,
    pub warning_percentages: Vec<u8>,
    pub continue_with_unknown: bool,
    pub finalize_after_stop: bool,
    /// Charge a replaced Model or Compaction attempt at its reservation when its
    /// separately reserved replacement settles successfully, whatever made its
    /// outcome unknown. Every account on the original reservation must opt in.
    /// Saved measured usage that can still settle the attempt takes precedence.
    #[serde(default)]
    pub settle_superseded_model_at_reservation: bool,
}
impl Default for AccountPolicy {
    fn default() -> Self {
        Self {
            tokens: true,
            cost: true,
            quantity_limits: BTreeMap::new(),
            warning_percentages: vec![50, 80, 95],
            continue_with_unknown: false,
            finalize_after_stop: false,
            settle_superseded_model_at_reservation: false,
        }
    }
}
impl AccountPolicy {
    pub fn validate(&self) -> Result<()> {
        if self.warning_percentages.iter().any(|p| *p == 0 || *p > 100)
            || self.warning_percentages.windows(2).any(|p| p[0] >= p[1])
            || self.quantity_limits.keys().any(String::is_empty)
        {
            return Err(Error::Invalid("budget policy".into()));
        }
        Ok(())
    }
}
/// Tenant round robin always precedes this within-tenant policy.
/// Higher priorities get at most `weight` consecutive selections before the oldest
/// lower priority entry. Equal priorities retain FIFO ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulingPolicy {
    pub priority: i32,
    pub weight: u16,
}
impl Default for SchedulingPolicy {
    fn default() -> Self {
        Self {
            priority: 0,
            weight: 2,
        }
    }
}
impl ModelLimits {
    pub fn cap_for_policy(
        &self,
        input: u64,
        remaining: Amount,
        policy: &ReservationPolicy,
    ) -> Result<(u64, Amount)> {
        let (cap, amount) = self.cap(input, remaining)?;
        let minimum = match policy {
            ReservationPolicy::Shrink {
                min_output_budget_tokens,
            } => (*min_output_budget_tokens).max(self.min_max_output_tokens),
            _ => self.max_output.min(self.context.saturating_sub(input)),
        };
        if cap < minimum {
            return Err(Error::ReservationDenied);
        }
        Ok((cap, amount))
    }
}
impl ResourceExtension {
    fn key(source: &str) -> String {
        format!("resource-extension:{:x}", Sha256::digest(source.as_bytes()))
    }
}

/// Return the reservation or send deadline, refusing at the boundary itself.
#[doc(hidden)]
pub fn preparation_deadline(limit: Option<(u64, &str)>, now: u64) -> Result<Option<u64>> {
    match limit {
        Some((at, code)) if now >= at => Err(match code {
            "RESOURCE_LEASE_EXPIRED" | "DEADLINE_BEFORE_SEND" => Error::Deadline,
            code => Error::Invalid(code.into()),
        }),
        _ => Ok(limit.map(|(at, _)| at)),
    }
}

impl DispatchRequest {
    /// Absolute request limits that apply before a reservation or a send.
    #[doc(hidden)]
    pub fn preparation_limit(&self, replaying: bool) -> Option<(u64, &'static str)> {
        let extension = self
            .extension
            .as_ref()
            .map(|extension| (extension.previous_expiry_ms, "RESOURCE_LEASE_EXPIRED"));
        // Only proof-backed sends and proven replays use the recovery limit.
        let recovery = self
            .recovery_until
            .filter(|_| self.recovery_proof.is_some() || replaying)
            .map(|at| (at, "RECOVERY_PROOF_EXPIRED"));
        extension
            .into_iter()
            .chain(recovery)
            .min_by_key(|(at, _)| *at)
    }

    /// Build a distinct Tool attempt using the same provider target and account
    /// binding as the source. Supply the incremental bound and a payload that
    /// enforces it on the provider wire. Admission validates the source receipt.
    pub fn extend_resource(
        source: &Operation,
        resource_id: &str,
        previous_expiry_ms: u64,
        expires_at_ms: u64,
        input: serde_json::Value,
        reserve: Amount,
    ) -> Self {
        let mut request = Self::new(
            &ResourceExtension::key(&source.id),
            OperationKind::Tool,
            &source.request.target,
            input,
            reserve,
        );
        request.version = source.request.version.clone();
        request.account_binding = source.request.account_binding.clone();
        request.scope = source.request.scope.clone();
        request.extension = Some(ResourceExtension {
            source_operation: source.id.clone(),
            resource_id: resource_id.into(),
            previous_expiry_ms,
            expires_at_ms,
        });
        request
    }

    #[doc(hidden)]
    pub fn validate_extension_source(
        &self,
        run: &RunHandle,
        source: Option<&Operation>,
        now: u64,
    ) -> Result<()> {
        let Some(extension) = &self.extension else {
            return Ok(());
        };
        let source = source.ok_or(Error::Conflict)?;
        if source.run != *run
            || source.retired
            || !source.settled
            || source.send_count == 0
            || self.kind != OperationKind::Tool
            || self.attempt != 1
            || self.key != ResourceExtension::key(&source.id)
            || self.target != source.request.target
            || self.version != source.request.version
            || self.account_binding != source.request.account_binding
            || self.scope != source.request.scope
            || self.price.is_some()
            || self.pricing.is_some()
            || extension.resource_id.is_empty()
            || extension.resource_id.len() > 256
            || !extension
                .resource_id
                .bytes()
                .all(|byte| byte.is_ascii_graphic())
            || extension.expires_at_ms <= extension.previous_expiry_ms
            || !matches!(&source.result, Some(ExternalResult::Applied {
                external_id: Some(id), usage, ..
            }) if id == &extension.resource_id
                 && usage.resource_expires_at_ms == Some(extension.previous_expiry_ms))
        {
            return Err(Error::Conflict);
        }
        if self.extension_expired(now) {
            return Err(Error::Deadline);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn extension_expired(&self, now: u64) -> bool {
        self.extension
            .as_ref()
            .is_some_and(|extension| now >= extension.previous_expiry_ms)
    }

    #[doc(hidden)]
    pub fn validate_extension_send(&self, now: u64) -> Result<()> {
        if self.extension_expired(now) {
            return Err(Error::Deadline);
        }
        Ok(())
    }

    pub fn managed_overrun(&self, actual: Amount) -> bool {
        (self.pricing.is_some() || self.extension.is_some())
            && (actual.tokens > self.reserve.tokens || actual.micro_usd > self.reserve.micro_usd)
    }

    pub(crate) fn matches_extension_receipt(&self, result: &ExternalResult) -> bool {
        match (&self.extension, result) {
            (
                Some(extension),
                ExternalResult::Applied {
                    external_id, usage, ..
                },
            ) => {
                external_id.as_deref() == Some(&extension.resource_id)
                    && usage.resource_expires_at_ms == Some(extension.expires_at_ms)
            }
            _ => true,
        }
    }

    /// A local preflight failure can release the reservation with explicit no-send evidence.
    pub fn settlement_result(&self, result: &ExternalResult) -> Result<Option<Amount>> {
        if let ExternalResult::Failed { usage, .. } = result
            && let crate::UsageOutcome::NonBillable(reason) = usage.outcome()
            && (self.extension.is_none()
                || reason != crate::NonBillableReason::RejectedBeforeExecution)
            && usage.quantities.values().all(|value| *value == 0)
            && usage.provider_allowance.is_none()
        {
            return Ok(Some(Amount::default()));
        }
        if let Some(extension) = &self.extension {
            match result {
                ExternalResult::Applied {
                    external_id: Some(id),
                    usage,
                    ..
                } if id == &extension.resource_id
                    && usage.resource_expires_at_ms == Some(extension.expires_at_ms) => {}
                ExternalResult::Failed {
                    provider_diagnostic: Some(diagnostic),
                    usage,
                    ..
                } if diagnostic.send_certainty == ProviderSendCertainty::DefinitelyNotSent
                    && usage.amount() == Ok(Amount::default()) => {}
                _ => return Ok(None),
            }
        }
        match result {
            ExternalResult::Failed {
                usage,
                provider_diagnostic: Some(diagnostic),
                ..
            } if self.pricing.is_some()
                && diagnostic.send_certainty == crate::ProviderSendCertainty::DefinitelyNotSent
                && usage.amount() == Ok(Amount::default()) =>
            {
                Ok(Some(Amount::default()))
            }
            ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } => {
                self.settlement_amount(usage)
            }
            _ => Ok(None),
        }
    }
    /// None means incomplete evidence, never measured zero.
    pub fn settlement_amount(&self, usage: &Usage) -> Result<Option<Amount>> {
        if usage.issue.is_some() {
            return Ok(None);
        }
        let mut amount = match usage.amount() {
            Ok(amount) => Some(amount),
            Err(Error::UsageUnknown) => None,
            Err(Error::Invalid(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        if !self
            .quantities
            .keys()
            .all(|k| usage.quantities.contains_key(k))
        {
            amount = None;
        }
        if let Some(snapshot) = &self.pricing {
            if self.price.is_some() {
                return Err(Error::Conflict);
            }
            return match snapshot.cost(usage) {
                Ok(reference) if amount == Some(reference) => Ok(amount),
                Ok(_) | Err(Error::UsageUnknown | Error::Invalid(_)) => Ok(None),
                Err(e) => Err(e),
            };
        }
        if let Some(price) = &self.price {
            if !usage.model.is_empty() && price.model != usage.model {
                return Err(Error::Invalid("actual price/model mismatch".into()));
            }
            if usage.model.is_empty() {
                amount = None;
            }
            match price.cost(usage) {
                Ok(_) if usage.micro_usd.is_none() => amount = None,
                Ok(cost) if Some(cost) == usage.micro_usd => {}
                Ok(_) => return Err(Error::Invalid("actual price/model mismatch".into())),
                Err(Error::UsageUnknown) => amount = None,
                Err(e) => return Err(e),
            }
        }
        Ok(amount)
    }
}
/// Settle the dispatch that a successfully recorded model outcome retry replaced.
///
/// Call after verifying the Run fence and successfully settling an applied
/// replacement in the same transaction. Supply the locked predecessor and
/// every account pinned by its reservation. Roll back the entire transaction
/// on error, including any partial changes made by this function.
#[doc(hidden)]
pub fn settle_superseded_model(
    operations: &mut BTreeMap<String, Operation>,
    accounts: &mut BTreeMap<String, Account>,
    replacement: &Operation,
) -> Result<()> {
    if !replacement.request.outcome_retry {
        return Ok(());
    }
    let replaced_key = &replacement.request.key;
    let Some(original) = operations.values_mut().find(|op| {
        op.run == replacement.run
            && op.request.key == *replaced_key
            && op.request.attempt.checked_add(1) == Some(replacement.request.attempt)
            && op.is_superseded_unknown_model()
            && !op.settled
            && op.unknown_usage
    }) else {
        return Ok(());
    };
    // Measured usage is never replaced by the reservation; reconciliation records it.
    if original.saved_settlement_result()?.is_some() {
        return Ok(());
    }

    for id in &original.budget_accounts {
        if !accounts
            .get(id)
            .ok_or(Error::NotFound)?
            .policy
            .settle_superseded_model_at_reservation
        {
            return Ok(());
        }
    }
    let quantities = original.request.quantities.clone();
    original.charge_reservation(accounts, original.request.reserve, &quantities, false)?;
    original.unsettled_result = None;
    original.usage_observations.clear();
    Ok(())
}

/// Stage closure under the Run fence in a transaction. Returns the attempt
/// slots to release. The caller verifies descendant readiness and execution
/// reclamation even when no slots are released, and closes Sandbox costs in
/// the execution ledger in the same transaction.
#[doc(hidden)]
pub fn close_unresolved_run(
    run: &mut RunRecord,
    operations: &mut BTreeMap<String, Operation>,
    accounts: &mut BTreeMap<String, Account>,
    has_late_result: impl Fn(&str) -> bool,
    child_ready: impl Fn(&RunHandle) -> bool,
    now: u64,
) -> Result<Vec<String>> {
    let terminal = matches!(run.state, RunState::Terminal(_));
    let cleanup_confirmed =
        terminal && run.stop == Progress::Confirmed && run.cleanup == Progress::Confirmed;
    let settled_unknown_send = operations.values().any(|op| {
        op.run == run.handle
            && op.settled
            && op.state == OperationState::Unknown
            && op.send_count > 0
    });
    let mut outstanding = operations
        .values_mut()
        .filter(|op| op.run == run.handle && !op.settled)
        .peekable();
    if !terminal && outstanding.peek().is_none() {
        return Err(Error::Conflict);
    }
    if (settled_unknown_send && !cleanup_confirmed)
        || [&run.stop, &run.cleanup]
            .into_iter()
            .any(|p| !matches!(p, Progress::Confirmed | Progress::NotRequired))
    {
        return Err(Error::Pending("operation cleanup".into()));
    }

    let mut slots = Vec::new();
    for op in outstanding {
        if has_late_result(&op.id) {
            return Err(Error::Pending("operation settlement".into()));
        }
        if op.before_body() {
            // A re-admitted attempt can still carry evidence of its previous send.
            if op.usage_receipt.is_some()
                || !op.usage_observations.is_empty()
                || matches!(
                    op.preferred_result(),
                    Some(ExternalResult::Applied { .. } | ExternalResult::Failed { .. })
                )
            {
                return Err(Error::Pending("operation settlement".into()));
            }
            op.settle_before_body(run, accounts, now, &CloseReason::RunEnded)?;
        } else if op.request.kind == OperationKind::ChildRun {
            let child = op.child_handle()?;
            if !child_ready(&child) {
                return Err(Error::Pending("child Run cleanup".into()));
            }
            // Admission holds a child permit and makes no budget reservation.
            op.state = OperationState::Applied;
            op.result = Some(crate::driver::child_result(&child));
            op.settled = true;
            op.finished_at = Some(now);
        } else {
            // The Run fence prevents new work after terminal stop and cleanup
            // are confirmed. Financial closure supplies no physical evidence.
            if !cleanup_confirmed {
                return Err(Error::Pending("operation cleanup".into()));
            }
            op.close_unresolved_send(accounts, now)?;
        }
        slots.push(op.id.clone());
    }

    if !slots.is_empty() {
        if !terminal {
            run.state = RunState::Terminal(Terminal::OutcomeUnknown(
                "operation outcome unresolved".into(),
            ));
        }
        run.revision = run.revision.checked_add(1).ok_or(Error::Conflict)?;
    }
    Ok(slots)
}

impl Operation {
    /// Close usage after the recovery window under the Run fence and transaction.
    fn close_unresolved_send(
        &mut self,
        accounts: &mut BTreeMap<String, Account>,
        now: u64,
    ) -> Result<()> {
        if !self.request.kind.uses_send_slot() && self.request.kind != OperationKind::Sandbox {
            return Err(Error::Pending("operation cleanup".into()));
        }
        if self.retired || self.settled || self.send_count == 0 || self.body_admission.is_some() {
            return Err(Error::Conflict);
        }
        if !matches!(
            self.state,
            OperationState::Sent
                | OperationState::Accepted
                | OperationState::Unknown
                | OperationState::Applied
                | OperationState::Failed
        ) || self.request.recovery_until.is_some_and(|until| now < until)
        {
            return Err(Error::Pending("operation settlement".into()));
        }
        let results = self.result.iter().chain(&self.unsettled_result);
        let can_settle = |result: &ExternalResult| {
            result.validate_evidence().is_ok()
                && result.validate_adapter_claims().is_ok()
                && self
                    .request
                    .settlement_result(result)
                    .is_ok_and(|amount| amount.is_some())
                && self.settlement_allowance(result, now).is_ok()
        };
        if results.clone().any(can_settle)
            || self
                .storage_limit_result()
                .ok()
                .flatten()
                .as_ref()
                .is_some_and(can_settle)
        {
            return Err(Error::Pending("operation settlement".into()));
        }

        let mut amount = self.request.reserve;
        let mut quantities = self.request.quantities.clone();
        let mut tokens_overflowed = false;
        let observations =
            self.usage_receipt
                .as_deref()
                .into_iter()
                .chain(&self.usage_observations)
                .chain(results.filter_map(|result| match result {
                    ExternalResult::Applied { usage, .. }
                    | ExternalResult::Failed { usage, .. } => Some(usage),
                    _ => None,
                }));
        for usage in observations {
            let mut reported = Amount::default();
            if usage.issue != Some(UsageIssue::Invalid) {
                if usage
                    .validate_subsets(
                        usage.input.unwrap_or(u64::MAX),
                        usage.output.unwrap_or(u64::MAX),
                    )
                    .is_ok()
                {
                    let tokens = usage
                        .input
                        .unwrap_or(0)
                        .checked_add(usage.output.unwrap_or(0));
                    tokens_overflowed |= tokens.is_none();
                    reported.tokens = tokens.unwrap_or(0);
                    // An overflowing token total does not invalidate a
                    // separately measured, representable cost.
                    reported.micro_usd = usage.micro_usd.unwrap_or(0);
                }
                for (key, value) in &usage.quantities {
                    let used = quantities.entry(key.clone()).or_default();
                    *used = (*used).max(*value);
                }
            }
            if let Some(svg) = &usage.svg_usage {
                // The author bill contributes only where it can be added to
                // the independently measured primary bill.
                if let Ok(tokens) = svg.token_total() {
                    let total = reported.tokens.checked_add(tokens);
                    tokens_overflowed |= total.is_none();
                    if let Some(total) = total {
                        reported.tokens = total;
                    }
                }
                if let Ok(cost) = svg.cost()
                    && let Some(total) = reported.micro_usd.checked_add(cost)
                {
                    reported.micro_usd = total;
                }
            }
            amount.tokens = amount.tokens.max(reported.tokens);
            amount.micro_usd = amount.micro_usd.max(reported.micro_usd);
        }
        self.charge_reservation(accounts, amount, &quantities, tokens_overflowed)?;
        self.state = OperationState::Unknown;
        self.finished_at = Some(now);
        Ok(())
    }

    fn charge_reservation(
        &mut self,
        accounts: &mut BTreeMap<String, Account>,
        amount: Amount,
        quantities: &BTreeMap<String, u64>,
        tokens_overflowed: bool,
    ) -> Result<()> {
        let reserved = self.request.reserve;
        for id in &self.budget_accounts {
            let account = accounts.get_mut(id).ok_or(Error::NotFound)?;
            if reserved.exceeds(account.reserved) {
                return Err(Error::Conflict);
            }
            if self.unknown_usage {
                account.unknown = account.unknown.checked_sub(1).ok_or(Error::Conflict)?;
            }
            account.reserved = account.reserved.subtract(reserved);
            account.used = account.used.checked_add(amount)?;
            account
                .settle_quantity_usage(&self.request.quantities, quantities)
                .map_err(|error| {
                    if error == Error::UsageUnknown {
                        Error::ReservationDenied
                    } else {
                        error
                    }
                })?;
            if (tokens_overflowed && account.policy.tokens)
                || account.reached()
                || self.request.managed_overrun(amount)
            {
                account.exhausted = true;
            }
        }
        self.settled = true;
        self.unknown_usage = false;
        Ok(())
    }

    /// A Model or Compaction attempt with an unknown outcome and a separately
    /// reserved replacement.
    pub(crate) fn is_superseded_unknown_model(&self) -> bool {
        self.superseded_by_outcome_retry
            && self.state == OperationState::Unknown
            && matches!(
                self.request.kind,
                OperationKind::Model | OperationKind::Compaction
            )
    }
}

/// Quotes a shrinking model request against every locked reservation account.
pub(crate) fn quote_model_reservation(
    accounts: &BTreeMap<String, Account>,
    ids: &[String],
    policy: &ReservationPolicy,
    quote: &ModelReservationQuote,
    request: &mut DispatchRequest,
) -> Result<()> {
    if request.outcome_retry
        || !matches!(
            request.kind,
            OperationKind::Model | OperationKind::Compaction
        )
        || !matches!(policy, ReservationPolicy::Shrink { .. })
        || request.target != quote.limits.model
    {
        return Err(Error::Conflict);
    }
    let mut remaining = Amount::new(u64::MAX, u64::MAX);
    for id in ids {
        let left = accounts[id].remaining_amount()?;
        remaining.tokens = remaining.tokens.min(left.tokens);
        remaining.micro_usd = remaining.micro_usd.min(left.micro_usd);
    }
    let (cap, reserve) = if let Some(pricing) = &request.pricing {
        pricing.cap(&quote.limits, quote.input_upper_bound, remaining, policy)?
    } else {
        quote
            .limits
            .cap_for_policy(quote.input_upper_bound, remaining, policy)?
    };
    request
        .input
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .insert("max_output".into(), serde_json::json!(cap));
    request.reserve = reserve;
    Ok(())
}

/// Resolve and validate the account chains for a new reservation.
#[doc(hidden)]
pub fn reservation_accounts(
    accounts: &BTreeMap<String, Account>,
    run: &RunSpec,
    shared: &[String],
) -> Result<Vec<String>> {
    let mut ids = BTreeSet::new();
    for root in std::iter::once(&run.account).chain(shared) {
        let mut chain = BTreeSet::new();
        let mut next = Some(root);
        while let Some(id) = next {
            if ids.contains(id) {
                break;
            }
            if !chain.insert(id.clone()) {
                return Err(Error::Conflict);
            }
            let account = accounts.get(id).ok_or(Error::NotFound)?;
            if account.tenant != run.tenant && account.tenant != "*" {
                return Err(Error::PermissionDenied);
            }
            next = account.parent.as_ref();
        }
        ids.extend(chain);
    }
    Ok(ids.into_iter().collect())
}

impl Account {
    pub fn reached(&self) -> bool {
        (self.policy.tokens && self.used.tokens >= self.limit.tokens)
            || (self.policy.cost && self.used.micro_usd >= self.limit.micro_usd)
            || self
                .policy
                .quantity_limits
                .iter()
                .any(|(k, l)| self.quantity_used.get(k).copied().unwrap_or(0) >= *l)
    }
    pub fn admission(&self, finalization: bool) -> Result<()> {
        if finalization && self.policy.finalize_after_stop {
            return Ok(());
        }
        if self.unknown > 0 && !self.policy.continue_with_unknown {
            return Err(Error::UsageUnknown);
        }
        if self.exhausted || self.reached() {
            return Err(Error::BudgetAtLimit);
        }
        Ok(())
    }
    pub fn remaining_amount(&self) -> Result<Amount> {
        let total = self.used.checked_add(self.reserved)?;
        Ok(Amount::new(
            if self.policy.tokens {
                self.limit.tokens.saturating_sub(total.tokens)
            } else {
                u64::MAX
            },
            if self.policy.cost {
                self.limit.micro_usd.saturating_sub(total.micro_usd)
            } else {
                u64::MAX
            },
        ))
    }
    pub fn can_reserve(&self, request: &DispatchRequest) -> Result<()> {
        let total = self
            .used
            .checked_add(self.reserved)?
            .checked_add(request.reserve)?;
        if (self.policy.tokens && total.tokens > self.limit.tokens)
            || (self.policy.cost && total.micro_usd > self.limit.micro_usd)
        {
            return Err(Error::ReservationDenied);
        }
        for (k, limit) in &self.policy.quantity_limits {
            let n = self
                .quantity_used
                .get(k)
                .copied()
                .unwrap_or(0)
                .checked_add(self.quantity_reserved.get(k).copied().unwrap_or(0))
                .and_then(|n| n.checked_add(request.quantities.get(k).copied().unwrap_or(0)))
                .ok_or(Error::ReservationDenied)?;
            if n > *limit {
                return Err(Error::ReservationDenied);
            }
        }
        Ok(())
    }
    pub fn reserve_quantities(&mut self, request: &DispatchRequest) -> Result<()> {
        for (k, n) in &request.quantities {
            let old = self.quantity_reserved.entry(k.clone()).or_default();
            *old = old.checked_add(*n).ok_or(Error::ReservationDenied)?;
        }
        Ok(())
    }
    pub fn settle_quantities(&mut self, request: &DispatchRequest, usage: &Usage) -> Result<()> {
        self.settle_quantity_usage(&request.quantities, &usage.quantities)
    }

    fn settle_quantity_usage(
        &mut self,
        reserved: &BTreeMap<String, u64>,
        used: &BTreeMap<String, u64>,
    ) -> Result<()> {
        for (k, n) in reserved {
            let old = self.quantity_reserved.entry(k.clone()).or_default();
            *old = old.checked_sub(*n).ok_or(Error::Conflict)?;
        }
        for (k, n) in used {
            let old = self.quantity_used.entry(k.clone()).or_default();
            *old = old.checked_add(*n).ok_or(Error::UsageUnknown)?;
        }
        Ok(())
    }
    pub fn warning(&mut self) -> Option<Warning> {
        let mut reached = [None, None];
        for (axis, (enabled, used, limit)) in [
            (self.policy.tokens, self.used.tokens, self.limit.tokens),
            (self.policy.cost, self.used.micro_usd, self.limit.micro_usd),
        ]
        .into_iter()
        .enumerate()
        {
            if enabled {
                reached[axis] = threshold(
                    &self.policy.warning_percentages,
                    used,
                    limit,
                    &mut self.warnings[axis],
                );
            }
        }
        let mut quantity_percent = BTreeMap::new();
        for (k, limit) in &self.policy.quantity_limits {
            if let Some(p) = threshold(
                &self.policy.warning_percentages,
                self.quantity_used.get(k).copied().unwrap_or(0),
                *limit,
                self.quantity_warnings.entry(k.clone()).or_default(),
            ) {
                quantity_percent.insert(k.clone(), p);
            }
        }
        (reached.iter().any(Option::is_some) || !quantity_percent.is_empty()).then(|| Warning {
            account: self.id.clone(),
            token_percent: reached[0],
            cost_percent: reached[1],
            quantity_percent,
            used: self.used,
            limit: self.limit,
        })
    }
}
fn threshold(thresholds: &[u8], used: u64, limit: u64, delivered: &mut u8) -> Option<u8> {
    let reached = thresholds
        .iter()
        .copied()
        .filter(|p| *p > *delivered && u128::from(used) * 100 >= u128::from(limit) * u128::from(*p))
        .max();
    if let Some(p) = reached {
        *delivered = p;
    }
    reached
}
/// Select within one tenant. The adapter owns tenant rotation and persistent streak.
pub fn queue_index(entries: &[QueueEntry], streak: usize) -> Option<usize> {
    let high = entries
        .iter()
        .enumerate()
        .max_by_key(|(i, e)| (e.scheduling.priority, std::cmp::Reverse(*i)))?;
    if streak >= usize::from(high.1.scheduling.weight) {
        entries
            .iter()
            .position(|e| e.scheduling.priority < high.1.scheduling.priority)
            .or(Some(high.0))
    } else {
        Some(high.0)
    }
}

/// A Run waiting in this state has an operation whose complete provider result is
/// saved but whose usage cannot be settled (`Operation::awaits_operator`). More
/// lookups cannot change it; only [`OperationStore::settle_recovered`] (or an
/// explicit operator termination) can. The driver stops reconciling while it holds.
pub const OPERATOR_ACTION_WAIT: &str = "operator action: usage unsettled";

/// Owner request to settle an operation whose saved result is complete but whose
/// usage was left unsettled. No provider call is made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementRecovery {
    /// Fixed, safe identifier of the rule and source that justifies the change
    /// (1..=256 ASCII graphic characters), recorded verbatim.
    pub basis: String,
    /// The stored usage refined by the documented rule. It may only fill counters the
    /// stored usage left unknown (`None`); `micro_usd` must be `None` because the
    /// store recomputes it from the original attempt.
    pub usage: Usage,
    /// External metering only. Catalog-backed recoveries use the stored snapshot.
    pub price: Option<Price>,
}
/// Audit of one recovery: the old usage, the price basis and the new usage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementRecord {
    pub basis: String,
    pub price: Option<Price>,
    pub previous: Usage,
    pub settled: Usage,
    pub amount: Amount,
    /// Unix milliseconds on the host Clock.
    pub at: u64,
}
impl Operation {
    #[doc(hidden)]
    pub fn validate_result_send(&self) -> Result<()> {
        if self.request.extension.is_some() && self.send_count == 0 {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn settlement_allowance(
        &self,
        result: &ExternalResult,
        now: u64,
    ) -> Result<Option<models::AllowanceCharge>> {
        let (usage, id) = match result {
            ExternalResult::Applied {
                usage, external_id, ..
            } => (usage, external_id.as_deref()),
            ExternalResult::Failed { usage, .. } => (usage, None),
            _ => return Ok(None),
        };
        let Some(evidence) = &usage.provider_allowance else {
            return Ok(None);
        };
        if self.send_count == 0
            || id != Some(evidence.receipt.as_str())
            || evidence.charged_at_ms < self.created_at
            || evidence.charged_at_ms > now
        {
            return Err(Error::Conflict);
        }
        let snapshot = self.request.pricing.as_ref().ok_or(Error::Conflict)?;
        if self.request.settlement_result(result)?.is_none() {
            return Ok(None);
        }
        snapshot.allowance_charge(usage, evidence).map(Some)
    }

    /// True when the provider result is present and complete but its usage never settled,
    /// so looking the operation up again can only return the same evidence.
    ///
    /// A result that is missing or incomplete is not this case and keeps the ordinary
    /// lookup/recovery path (and its `OutcomeUnknown` ending): a model reply flagged
    /// `complete: false`, or a model result that reports no input/output totals (for example a
    /// response lost in transit and saved as an empty reply). Tool results are the saved
    /// receipt itself.
    pub fn awaits_operator(&self) -> bool {
        !self.settled
            && self.unknown_usage
            && self.recovery.is_none()
            && self.provider_result_complete()
    }
    fn provider_result_complete(&self) -> bool {
        let model = matches!(
            self.request.kind,
            OperationKind::Model | OperationKind::Compaction
        );
        match &self.result {
            Some(ExternalResult::Applied { output, usage, .. }) => {
                !model
                    || (output["complete"] != serde_json::Value::Bool(false)
                        && usage.input.is_some()
                        && usage.output.is_some())
            }
            Some(ExternalResult::Failed { usage, .. }) => {
                !model || (usage.input.is_some() && usage.output.is_some())
            }
            _ => false,
        }
    }
    /// The saved Applied/Failed result: the current one, or the one kept as unsettled
    /// evidence when a later lookup answered Unknown.
    fn saved_evidence(&self) -> Option<&ExternalResult> {
        [self.result.as_ref(), self.unsettled_result.as_ref()]
            .into_iter()
            .flatten()
            .find(|r| {
                matches!(
                    r,
                    ExternalResult::Applied { .. } | ExternalResult::Failed { .. }
                )
            })
    }
    /// `awaits_operator` and no lookup window left: the pinned recovery window has
    /// ended (`now >= recovery_until`, Unix milliseconds) or the operation never had
    /// one, so re-asking cannot yield new evidence. Lookup stays active while the
    /// window is open because an adapter may still supply corrected measurements.
    pub fn stalled(&self, now: u64) -> bool {
        self.awaits_operator() && self.request.recovery_until.is_none_or(|until| now >= until)
    }
    /// Validates a recovery against the stored evidence and returns the corrected
    /// result and audit record. `None` means the same recovery was already applied.
    /// `UsageUnknown` means the evidence still cannot be settled and stays for the
    /// operator; nothing is guessed.
    pub fn plan_recovery(
        &self,
        recovery: &SettlementRecovery,
        now: u64,
    ) -> Result<Option<(ExternalResult, SettlementRecord)>> {
        if recovery.basis.is_empty()
            || recovery.basis.len() > 256
            || !recovery.basis.bytes().all(|b| b.is_ascii_graphic())
            || recovery.usage.micro_usd.is_some()
            || recovery.usage.unknown_reason.is_some()
            || recovery.usage.issue.is_some()
            || recovery.usage.non_billable.is_some()
        {
            return Err(Error::Invalid("settlement recovery".into()));
        }
        if let Some(done) = self.recovery.as_deref() {
            let mut requested = recovery.usage.clone();
            self.price_recovery(recovery, &mut requested)?;
            return if done.basis == recovery.basis
                && done.price == recovery.price
                && requested == done.settled
            {
                Ok(None)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.settled || !self.unknown_usage {
            return Err(Error::Conflict);
        }
        let mut result = self.saved_evidence().cloned().ok_or(Error::Conflict)?;
        let stored = match &result {
            ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } => {
                usage.clone()
            }
            _ => return Err(Error::Conflict),
        };
        let new = &recovery.usage;
        if stored.provider_allowance.is_some() || new.provider_allowance.is_some() {
            // Only the fenced record path can debit and settle together.
            return Err(Error::Conflict);
        }
        let keeps = |old: Option<u64>, new: Option<u64>| old.is_none() || old == new;
        if self.request.pricing.is_some()
            && stored.unknown_reason.as_deref() == Some("MANAGED_ROUTE_MISMATCH")
        {
            return Err(Error::UsageUnknown);
        }
        if stored.amount().is_ok()
            || stored.model != new.model
            || if self.request.pricing.is_some() {
                stored
                    .quantities
                    .iter()
                    .any(|(name, count)| new.quantities.get(name) != Some(count))
                    || new.quantities.keys().any(|name| {
                        !stored.quantities.contains_key(name)
                            && !matches!(
                                name.as_str(),
                                crate::models::CACHE_WRITE
                                    | crate::models::CACHE_WRITE_30M
                                    | crate::models::CACHE_WRITE_12H
                            )
                    })
            } else {
                stored.quantities != new.quantities
            }
            || match (&stored.svg_usage, &new.svg_usage) {
                (None, None) => false,
                (Some(old), Some(new)) => !new.refines(old),
                _ => true,
            }
            || !keeps(stored.input, new.input)
            || !keeps(stored.output, new.output)
            || !keeps(stored.cached, new.cached)
            || !keeps(stored.reasoning, new.reasoning)
            || !keeps(stored.image_input, new.image_input)
            || !keeps(stored.image_output, new.image_output)
            || !keeps(stored.cached_image_input, new.cached_image_input)
            || stored.resource_expires_at_ms != new.resource_expires_at_ms
        {
            return Err(Error::Invalid(
                "recovery must only fill unknown counters".into(),
            ));
        }
        let mut settled = new.clone();
        self.price_recovery(recovery, &mut settled)?;
        if stored
            .micro_usd
            .is_some_and(|known| Some(known) != settled.micro_usd)
        {
            return Err(Error::Invalid("recovery must preserve known cost".into()));
        }
        if stored.price_evidence.as_ref().is_some_and(|old| {
            settled.price_evidence.as_ref().is_none_or(|evidence| {
                old.input_micro_usd
                    .is_some_and(|value| evidence.input_micro_usd != Some(value))
                    || old
                        .output_micro_usd
                        .is_some_and(|value| evidence.output_micro_usd != Some(value))
            })
        }) {
            return Err(Error::Invalid(
                "recovery must preserve known price evidence".into(),
            ));
        }
        if !self
            .request
            .quantities
            .keys()
            .all(|k| settled.quantities.contains_key(k))
        {
            return Err(Error::UsageUnknown);
        }
        let amount = settled.amount()?;
        match &mut result {
            ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } => {
                *usage = settled.clone();
            }
            _ => return Err(Error::Conflict),
        }
        if self.request.extension.is_some()
            && self.request.settlement_result(&result)? != Some(amount)
        {
            return Err(Error::UsageUnknown);
        }
        Ok(Some((
            result,
            SettlementRecord {
                basis: recovery.basis.clone(),
                price: recovery.price.clone(),
                previous: stored,
                settled,
                amount,
                at: now,
            },
        )))
    }

    fn price_recovery(&self, recovery: &SettlementRecovery, usage: &mut Usage) -> Result<()> {
        if let Some(snapshot) = &self.request.pricing {
            if recovery.price.is_some() {
                return Err(Error::Invalid(
                    "catalog price is pinned to the original attempt".into(),
                ));
            }
            usage.micro_usd = Some(snapshot.cost(usage)?.micro_usd);
            return Ok(());
        }
        let price = recovery.price.as_ref().ok_or(Error::PriceNotConfigured)?;
        if usage.model.is_empty()
            || price.model != usage.model
            || self
                .request
                .price
                .as_ref()
                .is_some_and(|pinned| pinned.model != usage.model)
        {
            return Err(Error::Invalid("recovery price/model mismatch".into()));
        }
        usage.micro_usd = Some(price.cost(usage)?);
        usage.price_evidence = Some(Box::new(price.cost_breakdown(usage)?));
        Ok(())
    }
}
