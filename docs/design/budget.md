# Budget mechanism and host policy

RunSpec fixes a host-supplied RunBudgetPolicy: reservation denial ends the account
(default), ends only this Run, waits until a finite absolute deadline, or shrinks
model output down to a configured minimum (failure to reach that minimum ends
only this Run). Wait deadlines use the host Clock epoch and are saved in RunSpec;
retrying a waiting Run does not extend them. ModelLimits.min_max_output_tokens is
the provider/model's technical minimum accepted max-output request parameter.
Shrink.min_output_budget_tokens is the host's quality floor for the reserved
output allowance. Shrinking respects both floors; neither guarantees a minimum
number of actually generated tokens. Non-model requests cannot be shrunk. A failed
reservation creates no intent and sends no I/O.

AccountPolicy fixes enabled token/cost axes (both by default), optional named
host quantity limits, warning percentages (50/80/95 by default), whether a fully
reserved unknown result permits other work (false), and whether zero-charge
finalization after charging stops is permitted (false). Ancestor policies all
apply. Disabled axes still retain measured usage. Policy is immutable after
account creation. Unknown reservations remain held until settlement. Recording a completed provider
send releases its concurrency permits independently of its reservation. Finalization still requires settled operations,
current owner, current revisions, and a trusted receipt.

For each new dispatch attempt, the host can select shared accounts through
`Policy::shared_budget_accounts`. Hosts using the operation store directly
can supply the IDs in `DispatchRequest::shared_budget_accounts`. A host can
attach a half-open validity window in Unix milliseconds using its runtime Clock.
The store checks the window against the recorded reservation time while holding
the admission locks. On a mismatch, it rolls back admission and returns
`SelectBudgetAgain`. The driver makes at most three selections for one dispatch.
Under `Shrink`, a model request awaiting a quote carries a provisional reserve
and output limit during account selection. The final amounts depend on the
locked balances of the selected and Run account chains.
The host defines the windows and account IDs. The store atomically reserves
against the Run account, the selected accounts, and their ancestors. Each distinct account is charged once.
Selected accounts must belong to the Run tenant or be global.

The reservation stores the effective account set. Dispatch recovery, release,
unknown usage, and settlement use that set even after the host changes its
selection. A separately billed attempt selects again and still draws from the
same Run account. Run admission and the standalone remaining-budget query
use the Run account chain. Attempt admission also checks the selected shared
accounts and their ancestors.

For a bundled provider, the driver records the catalog revision, digest,
binding, usage rules and price snapshots with the reservation. A binding with
several reachable OpenRouter endpoints pins each price, reserves the highest
eligible charge and settles at the proven endpoint. A BYOK attempt includes
its upstream charge and the ceiling for its OpenRouter fee. Missing allowance
balance leaves the reservation priced at the full fee. The reported fee can
resolve the actual charge. The adapter can use the attempt's send authorization once. Missing result or cost evidence
keeps the reservation pending. An actual charge above the reserved bound is
recorded and closes admission on the affected accounts.

Usage distinguishes missing measurements from measured zero. Image input is a
subset of input; cached image input is the intersection of cached and image
input, with max(0,cached+image-input) <= intersection <= min(cached,image).
Image output and reasoning are each a subset of output (each <= output); their
sum may exceed output because providers do not promise they are disjoint and do
not report the overlap. A category billed at the plain output rate cannot change
the cost and is folded into ordinary output; when both carry their own rate and
both are nonzero, the overlap decides the price, so settlement is refused as
unknown and the reservation is kept (tests `reasoning_and_image_output_*`). The external metering `Price` type uses
integer micro-USD per million tokens. The billing unit is one billed attempt
(one settlement of one operation attempt). Its cost is
`ceil( sum_k(tokens_k * rate_k) / 1_000_000 )` over the disjoint categories
(ordinary input, cached-only, image-only, cached image, ordinary output,
reasoning, image output), accumulated in u128 and rounded up exactly once for
the attempt, then checked into u64. Categories are never rounded separately
(test `categories_are_summed_before_one_round_up_per_billed_attempt`).
`Price::cost_breakdown` exposes independently provable input/output values in
`Usage.price_evidence`, with the applied `Price` snapshot. Each component is
rounded for display and audit; adding them may differ from `Price::cost`, which
rounds once for the complete bill. A missing counter makes only its affected
component unknown. This evidence is serialized with operation usage and never
charges an account or releases a reservation. Missing
subsets are only dispensable when their rates are equal. Unknown price or
required usage prevents settlement and preserves the reservation. Fixed-price
jobs use measured zero tokens and an explicit cost; measured zero cost identifies
free operations. Host quantity observations settle in the same transaction. ToolDescriptor.quantities
provides the named quantity upper bounds pinned in the catalog and forwarded to
the dispatch reservation by the driver.

Usage.total validates measured subsets and returns input + output without requiring
a price or measured cost. For SVG, it additionally counts the independent author's
input + output once; the author's reported total/reasoning are not extra counters.
Image fields and `Usage.micro_usd` exclude that author component. `Usage.amount`
requires both component costs, then adds them with checked arithmetic. Image and
author model bills each round once to micro-USD; no image category is rounded
separately. Author rates and verified reasoning inclusion are pinned in
`SvgUsage.price`; unknown or malformed author evidence holds the whole reservation.
Subsets are never added again to the total. Price.estimate
quotes an input upper bound plus an output allowance at the highest applicable
input/output category rates, with the same single ceiling and overflow checks as
actual billing. ModelLimits.estimate also validates the model/price identity and
technical request bounds (including context). ModelLimits.cap selects the largest
affordable allowance using that same quote. The bundled catalog provides the
pricing basis for official adapters. Custom Tool and ModelPort implementations
supply their own metering evidence.

An operation key identifies logical work; attempt identifies a billed attempt.
Lookup/replay of one result settles that attempt once. Separately charged retry
attempts each add their usage; provider adapters must expose them individually.

A `max_tokens` response is charged before continuation. Its partial tool calls
are discarded, and a new operation quotes input, context headroom, output limit
and the remaining account together. The host may set a continuation count limit;
there is no default count ceiling. Budget policy and deadline still apply.
Automatic context summaries use Compaction operations, the host-selected summary
model's price and limits, and the same account. A summary is committed with CAS
only after complete measured success; unknown usage keeps the reservation.
Schema and host-repairable failures use fresh reserved model turns. Validation
repair follows the host's count and time limits. Correctable tool failures have a
separate [response limit](api.md#correctable-tool-execution-failures).

SchedulingPolicy defaults to priority=0 and weight=2. Priority is an integer;
weight must be positive. Tenant rotation precedes priority, and the scheduler saves
a shared priority streak, preserving the existing bounded priority burst. Equal priorities are FIFO; after the configured
burst the oldest lower priority entry is selected. No business purpose string is
interpreted by the scheduler.

Unknown attempts retain their full reservation by default. An Accepted operation with an
explicit zero upper bound and no reserved quantities need not block the account.
Its receipt must still be confirmed before Run finalization. Send permits are
released when the acceptance is recorded. A resource lifetime slot, such as a
Sandbox slot, remains subject to the resource completion and cleanup contract.
Missing measurements on a completed result return UsageUnknown after
the incomplete result and usage observation are saved; malformed subsets return
Invalid. Memory and Postgres implement this same contract.


For Shrink, the store computes the model output cap and reservation together
under the admission locks. Each balance dimension uses the lowest remaining
amount across the effective accounts. Input estimation precedes admission and
bounds the finalized request. The driver sends the stored output cap. If the
cap would fall below the minimum, or an unchanged charge such as a quantity
exceeds a limit, the store refuses the reservation and the driver ends the Run
under Shrink. A separately billed model outcome replacement retains the original
quote and must reserve the full amount.

Persisted complete results are recovered through the original attempt before a
provider lookup. The store fences observations at write time and checks the
current owner again at settlement. Conflicting complete observations are refused.
Incomplete observations retain reservations; late results from stale owners
require independent host verification and are never automatically adopted. Ordinary
settlement makes the result authoritative and clears temporary observation copies.

For terminal Runs with confirmed stop and cleanup,
`RunStore::terminate_at_reservation` can close a released send with incomplete
usage once the pinned `recovery_until` is reached or when no window was pinned.
An attempt with sufficient saved evidence or an unreviewed late result stays
reserved for ordinary settlement. The store releases the original reservation
and charges the maximum of the reservation and each observation's valid,
representable usage for tokens, cost, and named quantities. It compares
observations of the same attempt without adding them together. An observation
marked `UsageIssue::Invalid` contributes nothing to the charge, including any
attached SVG author usage. Other observations of the attempt still count when
valid. If a token total overflows, the charged token count can stay at the
reservation while the account is exhausted. To distinguish this case from an
ordinary reservation charge, check the account's `exhausted` flag and the
original token counters in the saved evidence alongside `used`. Independently
representable cost still counts. The attempt retains its partial receipt,
observations, and recorded result. Late evidence
follows the ordinary late-result rules and cannot change the posted charge.

## Shared provider allowances

`AllowanceLedger::consume_allowance` records the included quantity against an
authoritatively identified provider allowance, scope and period. The host supplies
opaque scope and period IDs and a stable receipt ID for the consumption. Each
scope/period has one fixed limit. Consumption is capped at the remaining
balance, and replaying a receipt returns the same result. A conflicting receipt
or limit is rejected. PostgreSQL serializes writers on the period row and commits
consumption together with its receipt. Memory provides the same atomic behavior
within a shared store instance.

A trusted billing verifier can attach `ProviderAllowanceEvidence` to a completed
OpenRouter BYOK result. It certifies the provider account, exact billing period
and charge time, generation receipt and initial available balance in pico-USD.
The pricing snapshot pins the allowance and reference rates. Admission still
reserves the full fee. Settlement derives the eligible list-price charge from
the pinned measurements, consumes the shared balance, checks the resulting fee
against the provider-reported fee, and commits both ledgers and the result in
one transaction. A duplicate generation on another attempt or a conflicting
fee rolls back the transaction. The driver retains certified evidence under the
current claim so it can retry settlement without making a new provider call.
Retrying a settled attempt returns its previous result. All consumers must share the ledger and the same certified boundaries
for that account. The bundled OpenRouter adapter does not attach this evidence
from the generation response. That response has billing amounts, and settlement
without optional allowance evidence continues using those amounts.

## Dependent resource extensions

A provider adapter can settle a resource operation with the provider's resource
ID in `ExternalResult::Applied.external_id` and its confirmed absolute expiry
in `Usage.resource_expires_at_ms`. `DispatchRequest::extend_resource` makes one
distinct extension attempt per settled source lease. Admission checks the source
receipt, Run, provider target and account binding, then reserves the incremental
charge across the accounts pinned by the reservation. The adapter sends one operation for that
resource with the pinned absolute expiry and a provider-enforceable bound for
the newly billable work. Driver dispatch applies the normal send fence; a lease
that expired before the first send can be aborted and its unused reservation
released. Local timeout alone cannot release a sent attempt's reservation.

The extension settles once when the result confirms the same resource ID and
requested expiry with measured incremental usage. Its settled receipt can serve
as the source for the next extension. An unresolved released extension can
close under the same reservation closure rules when terminal stop and cleanup
confirm that the resource has been reclaimed, including any extension.
This charge supplies no lease receipt for a subsequent extension.
OpenAI Responses background polling retrieves an already reserved
response, and needs no extension. OpenAI container retrieval refreshes
`last_active_at`, so it cannot use the read-only background polling path.
The bundled provider adapters currently have no verified mutable cache,
container or session binding.
[OpenAI container expiration](https://developers.openai.com/api/docs/guides/tools-code-interpreter#expiration).

The store closes an attempt with zero usage when preparation fails or its
deadline or claim ends before body release. The same transaction writes the
failed audit record and returns the slot and every account reservation. The
store also checks for expired attempts at claim transitions and before admitting
a reservation, so a dropped driver cannot strand the accounting. A committed
body release retains ordinary settlement and recovery.

## Price lines and owner settlement recovery

`Price` rates are integer micro-USD per million tokens and the input side is a partition of four
disjoint lines, so a token is billed once and every rate is independent: `input` (neither cached
nor image), `cached` (cached, not image), `image_input` (image, not cached) and
`cached_image_input` (both). With `Usage` totals (`cached` and `image_input` include their
intersection `cached_image_input`) the lines are `i - cached - image + both`, `cached - both`,
`image - both` and `both`; the sum is rounded up once. A counter that can change the bill and is
`None` makes `Price::cost` return `UsageUnknown`; a category with equal rates needs no count.

A provider result that is present and complete but whose usage never settled keeps its reservation
and unknown mark (`Operation::awaits_operator`). Asking again can only return the same evidence,
so the Run normally enters `Waiting(OPERATOR_ACTION_WAIT)` once the operation has no lookup window left
(`Operation::stalled`: `now >= recovery_until` in Unix milliseconds, or never had one) and the
same evidence was just confirmed: a Run that is not yet parked (new worker, or another wait) looks
the unsettled operations up once and parks only if nothing changed; a parked Run asks nothing and
sends nothing until the owner changes it. A recorded permanent HTTP rejection
terminates model execution while unresolved usage stays reserved. An explicitly
retryable Failed model or compaction
attempt may instead start a distinct bounded attempt under the [provider retry
contract](providers.md#explicit-transient-http-failures). Its unknown charge stays reserved;
a later successful attempt may finalize the business result while the failed attempt still needs
owner settlement.

A missing or incomplete model result follows the
[unknown outcome recovery contract](execution-boundary.md#recovering-an-unknown-model-outcome).
While retrieval remains possible, the Run waits for external reconciliation and
keeps the original reservation. An additional model send, when eligible, uses
its own reservation. Tool results are the saved receipt itself, so a saved tool
result is complete.

All accounts on the original reservation must opt in via
`AccountPolicy::settle_superseded_model_at_reservation` for reservation settlement.
The setting is off by default. When the separately reserved model or compaction
attempt is durably Applied with settled usage, the attempt it replaced moves from
reserved to used at its original token, cost and quantity reservation, whatever
made its outcome unknown: the recorded `AmbiguityReason` does not matter, and
neither does an earlier acceptance of a job that was later lost or an
observation whose usage cannot settle. Both settlements commit together,
including when the replacement's saved result requires owner settlement, and
each replaced attempt is charged once. The original outcome remains Unknown, is
never replayed and becomes eligible for transcript purge. Provider allowances
are independent: only verified billing evidence consumes an allowance.

Measured usage takes precedence. If a saved observation of the original can
still settle it, the replacement leaves the original reserved and reconciliation
records the measured amount. An original that a later lookup moved out of
Unknown (Accepted, Applied or Failed) also keeps its ordinary settlement. After
a reservation settlement, a later receipt for the original is refused and
balances do not change. A failed or ambiguous replacement leaves the original
reservation intact.

**Settling never resumes execution.** `settle_recovered` also leaves the Run under an operator hold: for a non-terminal Run it sets `Waiting(OPERATOR_ACTION_WAIT)` and clears the owner, so an old claim holder's next fence fails (`OwnershipLost`). While the hold stands, `claim` keeps the state, every new-work fence (`check(.., true)`, `begin`, `mark_pending_send`, `checkpoint`) returns `Closed`, `wait` cannot overwrite it, and `drive` returns the record without a lookup or send. Only the separate owner action `OperationStore::resume_held(run, expected_revision, command, now)` lifts it; the Run becomes `Queued` and a worker must claim it. A terminal Run is left as it is. The transactional checks and immutable retry contract are defined in [api.md](api.md#owner-command-receipts).

A fresh resume checks every ancestor account under its accounting lock. Unknown
usage obeys `continue_with_unknown`; exhaustion or reached used limits refuse it.
Fully reserved token, cost or host quantity capacity also refuses it with
`BudgetAtLimit`: resume cannot disregard commitments made by another Run on the
same account chain. Reservations/unknown marks are never released to make resume
pass. Remaining capacity is not a quote or a promise that the next call can reserve;
`begin` still checks the actual next request atomically. Operations whose saved
complete result awaits the operator independently refuse resume with `Conflict`.

`OperationStore::settle_recovered(run, operation, SettlementRecovery, command, now)` is the owner path
out. The request carries a fixed `basis` and refined usage with `micro_usd`
unset. A bundled operation uses its original catalog snapshot and requires
`price: None`. Recovery may supply missing cache counters while preserving
every measured counter and model identity. A custom metering operation
supplies its evidence-based `Price` and preserves any known component amounts.
The original usage remains in the audit.
It then settles the original operation in one transaction: releases the reservation
and unknown mark, charges the corrected amount to every account on the reservation, replaces the saved
result's usage, and stores `Operation.recovery` with the old usage, price basis, new usage,
amount and Unix-millisecond time. It makes no provider call and takes no Run claim, so callers
authorize the operator first. Its result is an `OwnerReceipt` containing the settlement
record. An identical command repeat returns the original receipt without charging
again; a different digest, request, basis or price returns `Conflict`. A fresh key cannot
claim an already recovered operation. `runtrell-providers` supplies the
documented rule for OpenAI Images (`recovery_for_stored_openai_images_usage`).

For a saved SVG result whose image bill is already known, owner recovery may add
a verified author rate/cost while preserving the exact reported author JSON,
model and counters. It cannot drop the component, reinterpret malformed fields,
change an already known cost or settle only the image part. The owner request's
primary `micro_usd` remains unset: recovery recomputes it and compares any
previously known image amount before settling the combined `Usage.amount`.
