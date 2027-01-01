# Runtrell API (control schema 1, data schema 4)

A trusted host can call `RunStore::terminate_at_reservation(claim, now)` when it
cannot load a Run's execution definition. Authorize the Run and use the latest
claim after its stored lease expires. The store checks the worker and generation
and atomically closes unsent attempts at zero, including a Run with only unsent
reservations. A Run with no prior terminal reason ends as
`Terminal::OutcomeUnknown` and retains its recorded delivery status.

An unresolved released send can be closed after stop and cleanup are confirmed
for the terminal Run and any pinned recovery window has ended. For a resource
extension, the confirmation covers the resource through the requested
extension. For a Sandbox, the matching execution ledger entry must also confirm
physical reclamation. The reservation charge settles the execution cost obligation
without recording a measured cost. The charge takes the greater of the
pinned reservation and valid, representable observations for each budget
dimension. Invalid usage components are excluded from the charge. The primary
bill and the SVG author bill are validated separately. If valid token counters
overflow in the primary or combined bill, closure exhausts token-limited
accounts while preserving the representable charge and independent cost. All receipts,
observations, and the original result remain on the attempt,
including results already recorded as Applied or Failed. The store marks the
attempt settled with `OperationState::Unknown`. Evidence sufficient for ordinary
settlement keeps the original attempt reserved. A saved late result keeps the
attempt reserved until the current claim holder records verified usage or
explicitly rejects the observation with
`OperationStore::reject_late_result`. Use `OperationStore::late_results` to
identify the observation. Repeating a rejected observation leaves it rejected.
Closure verifies terminal state, stop, cleanup, and settlement of descendant
Runs in the same transaction. A completed child's admission receipt closes at
zero and releases its permit. A pending child rolls back the entire closure.
Closure checks all these obligations even when there are no outstanding
attempts. A reservation is an estimate and may be below actual usage.
A complete or corrected receipt can settle the same attempt once through
ordinary recording. A receipt arriving after a reservation
charge cannot change that charge. See [Run erasure](erasure.md) for the
cancellation and cleanup path.

Hosts depend on `runtrell`, which depends on `runtrell-protocol`. Test hosts use `runtrell-testkit`, which depends on `runtrell`. New code is Apache-2.0. These crate names describe their runtime, decision protocol, and test integration roles. The runtime API keeps protocol types internal.

The public Rust types and traits are defined in [api.rs](../../crates/runtrell/src/api.rs). RunSpec pins the tenant, principal, idempotency key, input and purpose, shared account, parent, optional Session and expected context revision, basis revision, configuration revision, and optional deadline. RunHandle carries a tenant-scoped ID. The trusted driver constructs ToolContext from the claim and pinned descriptor. Operation identity and permissions stay fixed for models and tools.

`ControlStore` combines Run, operation, budget, and scheduling contracts.
`OperationStore::begin` checks the owner, cancellation, deadline, and account
policies, then commits the [budget reservation](budget.md) and intent atomically.
The driver uses `begin_with` to supply a nonblocking runtime clock, an optional
selection window, and model quote inputs for Shrink. A host selection is returned
as `SharedBudgetSelection` and applies to a new attempt. The driver obtains the
selection timestamp from `OperationStore::budget_selection_time`. The store
checks the selection window with the same clock after acquiring admission
locks. PostgreSQL uses its database wall clock. Memory uses its own wall clock,
which can be supplied when constructing the store. The attempt timestamp and
lease checks continue to use the runtime clock.
`record` commits the operation result and any settlement against the saved
accounts atomically. When a storage byte limit rejects the response body,
`settle_storage_limit` records the storage-limit cause and settles from the
attempt's usage receipt in one fenced transaction. Store adapters must preserve
these transaction boundaries.

`RunStore::admit_child(claim, operation_key, spec, now)` fences the parent's owner, generation, and lease. It checks the pinned spec and atomically creates the child Run and queue entry, reserves a ChildRun slot, and records the child Run ID on the parent operation. Memory uses one lock and PostgreSQL uses one transaction. A retry with the same parent, operation key, tenant, and pinned spec returns the same child and still needs the current parent claim. Differences in the supplied spec, including account or configuration, return `Conflict`. New admissions also check terminal state, cancellation, absolute deadline, tenant, account, and session. For phased parents, resolution is scoped to the current phase, which must be open even to retrieve a settled child. For unphased parents, identical admissions remain retrievable after cancellation or expiry.

`spawn_child` checks current policy before calling `admit_child`. The child inherits the parent's account and the earlier deadline. Its admission identity is scoped to the parent and operation key. The parent operation pins a digest of the supplied spec, so even edits that produce the same inherited values conflict. `OperationStore::begin` rejects ChildRun with `Invalid`. Generic dispatch makes no external adapter or lookup calls for ChildRun. The caller waits using the committed child Run ID. Once the child is terminal, stop and cleanup are confirmed, and costs are settled, zero-cost settlement of the admission releases the ChildRun slot once. Paid child attempts use normal reservation and settlement. External provider operations retain their usual `Unknown` contract.

`Runtime::join_child(claim, operation_key)` returns the child's stored `RunRecord`, including terminal reason, output, receipt, and completion. Admission `Accepted` and parent-side `Applied` describe admission only. The host consumes the returned child state and output, including `Failed`, `Cancelled`, `DeadlineReached`, or `OutcomeUnknown`. While the child is active, unsettled, or missing stop or cleanup confirmation, the result is `Pending` and the parent is stored in standard `Waiting`. The same transaction releases the parent's execution Run slot while retaining lifetime ChildRun and paid-operation slots. `drive` returns to that wait without calling the model while a ChildRun is unsettled. Workers claim and drive the child from the queue, then resume the parent's join or drive. This works with one slot each for Run, Model, Tool, and ChildRun, one queue entry, and a sequential worker. Hosts polling `Waiting` renew their claim or reclaim the Run after expiry.

Parent-child relationships and shared accounts are independent of Session ordering. Children do not inherit a Session. An explicitly supplied Session matching any ancestor is rejected with `Invalid` before admission. Child success leaves the parent Session's `context_revision` unchanged.

The standard entry point for agents and hosts is `Runtime::spawn_child`. It reads the current parent claim and calls `Policy::authorize(parent, "child", "child")` **before opening the transaction**, including for retries. For phased parents, pass the same logical key to `spawn_child` and `join_child`. The low-level `operation` lookup uses the stored key. Join and reconciliation recheck the parent's `"reconcile"` permission, and cancellation rechecks `"cancel"`. The store transaction checks the owner, generation, lease, stored parent, spec, tenant, account, state, absolute deadline, and Session consistency. Policy, RPC, model, and tool calls stay outside it. Policy is a short synchronous callback. Hosts requiring external authorization complete it before acquiring DB locks. Direct `start` cannot admit a child of a phased parent. `RunStore` and `admit_child_in` are low-level persistence APIs for trusted hosts. Agent requests go through Runtime authorization. Before a host-owned transaction, authorize against the current parent. Store fences catch owner changes, cancellation, and expiry after authorization.

PostgreSQL exposes `PgStore::{start_in, admit_child_in, create_account_in, create_account_with_policy_in, terminate_in, finalize_in}` for host-owned transactions. These write into the same `sqlx::Transaction` as host SQL. The host commits it. `RunSpec` specifies parent-child relationships and shared accounts. See the [PostgreSQL storage and failure contract](postgres.md#host-owned-transaction).

Async traits provide static dispatch for Rust libraries. `ModelPort` and `Tool` separate invocation from lookup. Lookup returns `Found`, `Pending`, `Unknown`, or `NotFound`. `NotFound` requires evidence of non-execution in the same scope within the retention window. Timeouts and interrupted streams yield `Unknown`. Providers must leave paid retries to common dispatch, which assigns a new attempt. Recovery after `NotFound` resends the same attempt using its pinned request and reservation.

`Policy` checks current authorization on every call. `SecretProvider` runs a closure with limited context, target, and lifetime, keeping raw secrets out of model input and stored records. `Observer` receives bounded events without sensitive payloads. `Clock` supplies monotonic test time or shared epoch time for persistent adapters, in Unix milliseconds.

## Operations with unsettled usage

An operation with a complete stored result and usage that cannot be settled retains its reservation and unknown status. If at least one such operation has exhausted its lookup window (`recovery_until`, in Unix milliseconds, or immediately if absent) and the last lookup confirms the same evidence, the Run enters `Waiting(OPERATOR_ACTION_WAIT)`. The driver then waits without lookups, provider calls, or writes.

For a same-claim tool send without a saved result, an unavailable lookup returns
`Error::Pending("external reconciliation")`. Continue reconciliation on the same
operation ID and attempt number. A confirmed `Applied` or `Failed` outcome takes
precedence over boundary evidence, and stronger boundary evidence takes
precedence over weaker evidence and `Accepted`. The operation retains the
accepted external ID separately from its current result. Fenced observations
can supply evidence for subsequent dispatch and reconciliation.

For a missing or incomplete model result, see [unknown outcome recovery](execution-boundary.md#recovering-an-unknown-model-outcome).

The owner settles the original operation idempotently with `OperationStore::settle_recovered`. It records the old values, pricing evidence, and new values in `Operation.recovery` without resending. Evidence that cannot be settled still requires operator action. Settlement leaves the Run in `Waiting(OPERATOR_ACTION_WAIT)` and clears its owner. The old worker receives `OwnershipLost` at its next fence. A maintenance `claim` can succeed while preserving the hold. New-work checks (`check(.., true)`, `begin`, `mark_pending_send`, and `checkpoint`) return `Closed`, and `drive` performs no lookup or send. Only the separate owner operation `OperationStore::resume_held` resumes execution. See [settlement recovery](budget.md#price-lines-and-owner-settlement-recovery) and [OpenAI Images usage](providers.md#openai-images-usage-and-reservation).

## Time and duration units

The control API represents timestamps and durations as `u64` milliseconds. Absolute timestamps use the host Clock’s Unix epoch. Durations are added in milliseconds. Persistent adapters share an epoch across workers, while test clocks can start at zero. The `ExecutionLimits` fields ending in `_ms` use the same units.

| Item | Kind | Meaning |
|---|---|---|
| `Clock::now` / `wait_until(deadline)` | Timestamp | Read the current time or complete when `now() >= deadline`. Past deadlines complete immediately. |
| `RunSpec.deadline` | Timestamp | At `now >= deadline`, reject new work with `Error::Deadline`. `None` means no deadline. |
| `claim(.., now, lease)` / `renew` | Timestamp + duration | `lease_until = now + lease`, checked for overflow (`Conflict`). The lease must be nonzero. Ownership lasts while `now < lease_until`. Renew takes the maximum of the current and proposed expiry. |
| `Claim.lease_until` | Timestamp | Stored lease expiry. |
| `ModelLimits.timeout` / `ToolDescriptor.timeout` / `DispatchRequest.timeout` | Duration | Pass `min(Run deadline, now + timeout)` as `ToolContext.deadline`, using saturating addition. |
| `RetryPolicy.backoff` / `max_elapsed`, `ExternalResult::Failed.retry_after` | Duration | Retry at or after `finished_at + max(retry_after, backoff)`. Stop once elapsed time since the first attempt reaches `max_elapsed`. |
| `RepairPolicy.max_elapsed` | Duration | Time since validation repair began. |
| `DispatchRequest.recovery_until`, `RecoveryProof.expires_at` | Timestamp | Recovery lookup deadline. The second value from `ModelPort::recovery()` is the retention duration. Persist `now + retention` with checked addition. |
| `Operation.created_at` / `finished_at` | Timestamp | Recorded operation times. |
| `QueueEntry.deadline` | Timestamp | Return `QueueTimeout` when `now >= deadline`. A Run without a deadline waits until `now + CAPACITY_WAIT_MS` (60,000). |
| `ReservationPolicy::Wait.until` | Timestamp | Budget wait deadline. |
| `ClassPolicy.retention` | Duration | Defaults to 86,400,000 (one day). Set `ArtifactRef.retention_until` and `Staged.expires_at` to `now + retention` with saturating addition. |
| `ArtifactStore::delete_artifact(.., now)`, `cleanup_class` | Timestamp | Deletion is allowed when `now >= retention_until`. Finalized artifacts also require the Final policy's additional retention to elapse (about two days in total by default). |
| HTTP `Retry-After` | Conversion | The adapter converts seconds or an HTTP date into `retry_after` in milliseconds. Multiplication by 1,000 is checked. |

Convert host settings expressed in seconds, such as HTTP timeouts and `*_SECONDS`, once at the runtime boundary using checked arithmetic. Use `Duration::from_millis` for wall-clock sleeps. Typed Duration values, such as heartbeat intervals, already carry their units. Read time from Clock. Adapters convert SystemTime to Unix milliseconds when they use it for comparisons.

`renew` returns `RenewOutcome::Renewed(Claim)` for an active claim. If the same claim has already sealed an intermediate phase, renewal within its released lease returns `RenewOutcome::Released` provided no later claim has been issued. The host can stop that heartbeat and await ongoing work. New work and writes remain subject to the current owner fence.

A validator returns a `ValidationReceipt` tied to the candidate hash, basis revision, configuration version, and validator version. A trusted business finalizer checks the receipt for the applied external outcome and returns a stable completion ID. `RunStore` checks the current revision and receipt with CAS. Writes owned by another system go through dispatch as operations, and the finalizer verifies their results. Finalizers must avoid unrecorded paid I/O and side effects.

Since 2b, `WorkspaceStore` and `ArtifactStore` take `Access`. Their types and traits are defined in [data.rs](../../crates/runtrell/src/data.rs). Workspaces support tenant, Run, and Agent scoping, versioned sharing, digests, revisions, manifests, CAS batch edits, exact replacement, and copy collection. Artifacts distinguish `Staged`, `Saved`, and `Finalized` and support range reads, external output, retention, and confirmed deletion. See the [workspace contract](workspace.md) and [budget and admission policies](budget.md). [ExecutionBackend and ExecutionLedger](../../crates/runtrell/src/execution/mod.rs) define capabilities, enforcement limits, acquire, start, lookup, cancel, stop, and destroy. Reconciliation uses `ledger.pending`. Unsupported limits return `Unsupported` without falling back to host execution. See [execution](execution.md) for OS-specific limits.

The host supplies typed, persisted snapshots for `RunSpec.budget`, scheduling, and `AccountPolicy`. `BudgetAuthority.create_account_with_policy` pins the account policy. `create_account` applies the documented defaults. `finalization_allowed` checks admission for free finalization, and `RunStore.finalize` rechecks owner, revision, and unsettled operations. See [budget](budget.md) for usage subsets, overlapping image categories, fixed-price operations, and measured zero versus missing usage. `record` persists incomplete results and usage observations and keeps the reservation even when it returns `UsageUnknown`. Invalid subsets return `Invalid`. Persistence failures return `Storage`.

The separate wire contract uses schema 1, string IDs, integer micro-USD, shared epoch ticks, and `null` for missing usage. Protocol JSON inside store checkpoints is internal. Unknown schemas are rejected, and older Runs drain or terminate with a reason. The public SDK's `ModelRequest` uses its own `Message` and `ModelReply` types. Only assembled replies reach the driver. For images, the driver pins Workspace or Artifact references and hashes, and `ImageModel` authorizes and resolves them before quoting the `PreparedModelRequest` sent by the driver. See [images](images.md) for tools, recovery, and limits.

`RunSpec.transcript` accepts `purge_on_failure` (`TranscriptPolicy::PurgeOnFailure`).
It preserves successful outputs for later reads and applies the
[`PurgeOnTerminal` rules](completion.md#purge-on-terminal-transitions) on unsuccessful
transitions. A custom ControlStore must advertise transcript purge support to
run with this policy.

Errors include `Conflict` for digest, revision, or CAS mismatches, along with `OwnershipLost`, `Closed`, `Deadline`, `BudgetAtLimit`, `ReservationDenied`, `UsageUnknown`, `PermissionDenied`, `Unsupported`, `Backpressure`, `QueueTimeout`, `NotFound`, `Invalid`, and `Storage`. Persistence failure before I/O prevents external calls. After I/O, recover by reconciling the original operation.

Optional generic attachments pin targets in `ModelRequest.attachments`. External references include ID, revision, page range, MIME type, byte length, and SHA-256. Stored references use the existing Workspace and Artifact `ImageReference` contract. `ImageModel` authorizes and fetches stored content before quoting and sends those same bytes in `PreparedModelRequest`. `attachments::AttachmentResolver` resolves external URLs or bytes just before sending and rejects revision, range, or metadata mismatches. Runtrell measures byte length and hashes byte payloads. The resolver's pinned-version contract covers URL content. Lookup calls the separate `authorize` method without fetching content, issuing URLs, or resending inference. Resolution RPC and provider HTTP inference are separate. A resolution failure before send returns `ATTACHMENT_NOT_SENT` with zero inference usage. A lost response after send leaves the operation `Unknown` and retains its reservation. `document_view::DocumentView`, selected with `ToolSet::document_view`, supports PDF page counts and range selection and existing PNG, JPEG, and WebP image inputs. See [attachments](attachments.md) and [providers](providers.md#contract).

`Usage.total()` measures total usage independently of pricing evidence, `Price.cost()` calculates actual charges across categories and intersections, and `Price.estimate(input_upper_bound, output_allowance)` quotes a worst-case reservation. `ModelLimits.estimate()` also checks context and output bounds and model-price identity. `ModelLimits.min_max_output_tokens` is the technical minimum request limit. `ReservationPolicy::Shrink.min_output_budget_tokens` is the host's quality floor for the reserved allowance. Actual generation can be smaller. Official adapters use bundled catalog price snapshots. Hosts set quality and business budgets, and custom `ModelPort` and `Tool` implementations use host price contracts. See [provider adapters](providers.md) and [budget](budget.md).

## Optional standard components

`assembly::RegisteredTool` lets one vector hold different Tool implementations. `ValidationChain` combines schemas and versioned validators and verifies receipt hashes and basis, configuration, and validator revisions. `CheckedFinalizer` checks the returned ID and exact agreement between candidate and receipts. `AssemblyConfig::diagnostics` collects name collisions, missing validators, missing capabilities, out-of-range settings, and invalid schemas. Hosts supply service endpoints and business presets. `configuration_digest` sorts nested object keys and preserves array order. Hosts canonicalize arrays representing sets and exclude the digest field itself.

`FileTool<S>` and `StoredOutputTool<T,S>` require `StandardToolStore` (`WorkspaceStore` plus `ArtifactStore`). `DataValidator<V,S>` and `DataFinalizer<S>` require `EvidenceStore`. Context compaction takes `ContextStore`. The default is `DataStore`. External adapters can implement the traits directly or reuse the common algorithms through the opaque read and CAS contract of `NamespaceBackend`. Runtime and `ValidationTool` run synchronous evidence, validator, and finalizer work with `spawn_blocking`. These adapters use `Arc` ownership. `DataStore.validate` takes an `Arc`-owned `TargetValidator` and runs authorization, target verification, validation, and evidence CAS on the blocking pool. Async data-store writes also move synchronous namespace I/O to that pool. Native async adapters can implement traits such as `WorkspaceStore` directly. Direct synchronous callers manage their own blocking boundary.

The host sets a positive `ValidationTool.timeout` in milliseconds. The same value is the tool operation timeout and maximum retry elapsed time. Allow enough time for underlying RPC deadlines and respect the Run deadline. A timeout is recorded as `Unknown`. Current `EvidenceStore` receipts bind to the target and validator. They may predate a timed-out call and lack its tool operation ID, so `ValidationTool.lookup` returns `Unknown`. Safe automatic reconciliation needs a durable receipt bound to the original operation ID. Even side-effect-free validation can only be retried as an explicit new attempt subject to normal admission, deadline, and authorization checks. The original `Unknown` remains unresolved.

`schema::compile_schema`, `schema_diagnostics`, and `validate_schema` use the same evaluator. `SchemaValidator` can implement `TargetValidator` for stored evidence, and `ValidationChain` supports structured output. The keyword precheck rejects unsupported schema features. `jsonschema` validates instances. Configuration errors and instance failures are distinct. Diagnostics retain the instance pointer (`path`), schema pointer (`schema_path`), and cause.

## Recovery preparation and evidence

A model or external job adapter opts in through `requires_recovery_preparation`.
`PreparationContext` carries the principal, claim, stable key, attempt and
target. A proof contains opaque bytes (1 to 65,536), a generation identifier
(1 to 256 bytes) and an absolute expiry on the runtime clock.

Model preparation receives the final input. The saved input, invocation and
recovery lookup use the same request bytes. For fixed quotes, the driver obtains
the proof before reserving. For a model quote computed under `Shrink`, the
store first reserves the final quote
and saves the intent atomically. The driver then prepares the proof outside the
reservation locks and persists it through `OperationStore::save_model_recovery_proof`
before recording dispatch or invoking the adapter. A successor can retry
interrupted preparation using the same saved input and accounts.

Invoke, lookup and cancel can access the saved proof through `ToolContext`.
Recovery uses the stored proof and generation. A retry's proof cannot extend
the previous recovery deadline. The proof generation used to evaluate
`NotFound` is separate from a tool descriptor's scope. Registered and
stored-output tools forward the preparation hooks and prepare before admission.

The Runtime calls the tool’s `authorize_input(run, input)` hook after schema validation for both new executions and replay of stored results. For a fixable new request, a tool can return `Error::InvalidToolInput { path, hint }`, using a JSON Pointer and a model-safe hint. Runtime replies to the original tool-call ID with `TOOL_INPUT_INVALID` and checkpoints the cursor before quoting, reserving, or dispatching. Use `PermissionDenied` for rejection of the Run, principal, or phase. For stored operations, Runtime treats `InvalidToolInput` as `PermissionDenied` and withholds even failure repair hints if a reference or grant has expired. The hook checks live authorization and identity without fetching content. `RegisteredTool`, `ConfiguredTool`, and `StoredOutputTool` forward it to the inner Tool. The default covers tools without additional authorization requirements.

`ExternalResult::{Applied,Failed}.physical_evidence` carries adapter observations of physical sends. Each observation has an increasing sequence number and opaque bytes. The collection is `Complete` or `Truncated` and is capped at 256 observations and 65536 bytes. Adapters declare truncation, and Runtrell rejects over-limit input. The separate `Operation.usage_observations` tracks usage for unsettled logical results. Memory and PostgreSQL store evidence with the result for reconciliation and duplicate-settlement checks. Billing still requires measured, complete `Usage`.

Adapters attach a public `ProviderDiagnostic` as `ExternalResult::Failed.provider_diagnostic` or as evidence for `ExternalResult::Ambiguous`. It is stored with the operation's result or unsettled result. `Operation::provider_diagnostic()` prefers unsettled evidence. It exposes the phase, send certainty, actual HTTP status, and restricted provider identifiers. Messages, headers, URLs, and bodies stay private. `Failure.status` can reflect a numeric body code and is used separately for classification and retry. See the [provider contract](providers.md#contract).

- Build unknown outcomes with `ExternalResult::ambiguous(evidence, reason)`. Use `ambiguity()` to access `AmbiguousOutcome::evidence()` and `reason()`.
- `ExternalResult::usage_outcome()` reports measured, unbilled, pending, or unresolvable usage. `Operation::usage_outcome()` also accounts for durable settlement. `dispatch` can return a known result while settlement remains pending. The Run checks settlement before consuming final output. Explicit retry requests require a fresh reservation under the current budget policy.
- `Lookup::Unavailable` and `Operation::lookup_failure` preserve lookup failures without inferring the original outcome from a lookup error or rejection.
- Standard tools can report a transient failure known to precede sending with `ExternalResult::retryable_not_sent()`. The Run settles the attempt at zero and tells the model it may retry.

Public async traits and the erased `RegisteredTool` futures are `Send`. An owned Runtime and claim can be passed to `tokio::spawn` on multithreaded Tokio. The host keeps the runtime alive through supervisor and blocking task completion. Cancelling a blocking task's future does not establish that physical I/O stopped or that persistence failed.

Invalid JSON in a final candidate enters the existing autonomous repair flow with a `JSON_SYNTAX` diagnostic. `schema::parse_json` reports cause, hint, one-based line and byte column, zero-based byte offset, and a half-open span. EOF has an empty span at the end. The instance pointer is the root because invalid JSON has no reliable instance tree. The original text is stored as a JSON string `Value` for receipt hashing. The checkpoint retains protocol state, candidate, diagnostics, repair count, and start time. Syntax errors skip schema and business validators and the finalizer. Valid JSON strings are validated as ordinary values.

JSON `digest` sorts object keys recursively so receipt checks survive PostgreSQL JSONB round trips. Array order and value differences remain significant. Artifact hashes still cover the raw bytes.

Final-output repair requires both `ValidationReceipt.repairable` from the host and explicit classification of every blocking diagnostic. `Diagnostic.repair` identifies the responsible party through `DiagnosticRepair::{Agent,Host,Operator,Unknown}`. `agent_can_write()` and `repairable()` return true only for `Agent`. Host projections such as `agentCanWrite` use these methods directly. `TargetValidator` can classify business diagnostics the same way. `ValidationChain` conservatively combines child receipts and diagnostics after schema validation, replacing `repairable_codes`. Direct driver validators also require Agent classification. Unknown severities other than info and warning block repair. Candidate JSON syntax and schema diagnostics explicitly use `Agent`. `json_artifact_diagnostics` verifies bytes and hash and records the observation, returning `Unknown` until the host verifies write permissions and a repair method. The host handles host retries and operator actions.

Final-output and completion-tool validation share optional repair count and elapsed-time limits in `RepairPolicy`. The independent `max_no_progress: Option<NonZeroU64>` defaults to `Some(3)`. The third occurrence of a failure fingerprint ends the Run with `Terminal::Stalled(ProgressStop::Validation { .. })`, including in a sequence such as A → B → A → B → A. `None` disables the occurrence limit and `Some(N)` sets another limit. Budget reservation and settlement, Run deadlines, cancellation, authorization, and owner fences always apply. Changed candidates or artifacts produce different fingerprints. A return to an earlier failure resumes its saved count. Tool input errors, including non-objects, and explicitly classified execution failures use separate correction limits. Additional model calls are new operations with normal reservations and settlement. The original result and settlement are reused. When repair is impossible or exhausted, the Run retains the candidate and diagnostics in `last_validation` or `last_tool_validation` and records the reason. Deadline or budget stops while waiting also preserve the repair checkpoint. Storage errors, authorization failures, and evidence mismatches remain errors. Tool execution failure allowlists, `OutcomeUnknown`, reconciliation, and idempotency still apply.

Hosts report progress through `Diagnostic.observation: Option<ArtifactObservation>`. The artifact is a stable target ID. The version is `ArtifactVersion::ContentDigest` of the validated bytes or a host-managed content `Revision`. Use the digest when a storage or checkpoint revision can advance without a content change. Runtrell uses the supplied observations without inferring paths, rereading files, or judging quality. For observed diagnostics, changes to target, content, rule, or repair responsibility count as progress. Envelope and wording changes alone do not. For diagnostics without observations, the candidate also participates, detecting candidate edits in mixed receipts. Changed target content changes the fingerprint even if the envelope stays the same. Supply observations from the same validation and treat stale digests as `Conflict`.

The checkpoint pins the entire `RepairPolicy`. On resume, a mismatch with current host policy is rejected before external calls. Fingerprints bind to the Run, validator name and version, configuration version, and basis. Final submission and configured validation tools compare the same typed diagnostic sets. Generic tool input and execution errors also distinguish tool names. Each diagnostic canonicalizes `code`, `file`, `path`, `schema_path`, `artifact`, `field`, `repair`, `observation`, and the candidate where needed. The set is sorted and deduplicated. Info and warning diagnostics, causes, hints, positions, and spans are excluded. Valid JSON ignores object order and formatting whitespace while preserving array order and string values. Invalid JSON collapses whitespace runs to one space. Tool candidates include the tool name and input. Checkpoint `repair_progress` stores the fingerprint, occurrence count, and `visits` by fingerprint across Runtime and claim recreation, process restarts, and compaction. `visits` grows with distinct failures, bounded in operation by host budgets, deadlines, optional repair limits, and checkpoint storage limits. The checkpoint accepts only the current format.

`ProgressStop::Validation` exposes at most four uppercase ASCII codes of up to 64 characters, keeping payloads, paths, and hints private. `last_validation` and `last_tool_validation` retain the latest full diagnostics. A no-progress stop limits cost and stalling. Investigate host, tool, schema, validator, and target wiring when failures recur, then verify the fix with the same minimal reproduction.

The standard driver treats `metadata.stop_reason=max_tokens` as continuable. It settles usage first and discards tool calls from that reply. It appends the `RunSpec.continuation` text, which defaults to a short generic message, then quotes a new operation with a fresh output allowance. The optional `max_continuations`, budget, and deadline govern stopping.

`RunSpec.compaction` sets a threshold for context headroom after estimated input and the normal output allowance. The host selects model, price, and limits through `ModelPort.compaction_limits`, defaulting to the regular model. The port routes prepare, invoke, and lookup by `request.model`. The headroom calculation also includes any separate send-time `ModelPort.compaction_input_limit`. Before a new model request, the standard loop can call `compact_context` and save the summary and effective model input in one checkpoint CAS. The checkpoint's `ContextStore` retains original history and binds it to the Run through `context_owner`. A copied summary from another Run is rejected before resume. Compaction runs at a model boundary after tool processing and preserves recent tool exchanges, provider continuation state, pinned `RunSpec`, and account independently of the summary. Recovery reconciles the original compaction operation without another reservation or send.

The checkpoint appends original messages once to `facts` in positional order. The next stage starts at the saved `checkpoint.payload.context_protocol_len`, preserving repeated utterances. Effective history is restored from `checkpoint.messages`. `context.history` holds only explicitly appended evidence. Compaction updates the summary, effective messages, and ingestion cursor in one CAS. Preserved tail messages and generated summaries are not appended as original messages. Read original history from `ContextStore::context` facts. Only the current format is supported.

See [Completion and transcript retention](completion.md) for final submission, validated ACKs, read/write progress types, and settings and persistence boundaries for conversation erasure at finalization.

Hosts fetch artifact bytes with their storage adapter. Validators such as `TargetValidator` can call `schema::json_artifact_diagnostics`, which adds the Artifact ID to syntax diagnostics and returns `Conflict` on hash or byte mismatch. Hosts choose targets, storage, and validation criteria. The shared infrastructure handles syntax checking and repair. Tests use Memory `DataStore` for artifacts and PostgreSQL for control checkpoints and the operation ledger.

## Selecting standard tools

See [standard_tools.rs](../../crates/runtrell/src/standard_tools.rs) and [execution/tool.rs](../../crates/runtrell/src/execution/tool.rs). `ToolSet<S>` starts empty. Connect resources with `files(store, access)`, `validation(tool)`, `execution(tool)`, and `image(tool)`. Enable tools with `select(StandardTool)` and exclude them with `disable`. `ToolPreset(BTreeMap<StandardTool, ToolSettings>)` supplies defaults for selection and settings. A subsequent `settings` call replaces the tool's settings. Each tool can specify timeout, output cap, reservation, and stored-output inline cap. Presets and settings support Serde and can participate in `configuration_digest`. Add custom extensions with `RegisteredTool::new(custom_tool)`.

`StandardTool::requirements` declares connections and resources. `build` checks selected tools and returns all `ConfigDiagnostic {code, location, message, fix}` entries. A missing execution backend returns `EXECUTION_BACKEND_MISSING`, other missing resources return `TOOL_RESOURCE_MISSING`, and unsupported limits return `EXECUTION_CAPABILITY_MISSING`. Unselected capabilities are neither provisioned nor started. `StandardToolStore` requires the same Artifact contract even for read-only selections, while presenting only selected operations.

Cargo features control compiled capabilities. Standard Rust adapters are always available, and `python` adds the Python builder and script variant. ToolSet selection and `pin_catalog(run, policy, tools)` choose the definitions presented to the agent. Current `Policy::authorize` governs each dispatch, start, resume, and save.

`Tool::operation_kind` defaults to Tool. `ExecutionTool` uses Sandbox, and registered, configured, and stored-output wrappers preserve it. For Sandbox tools, the driver checks the same catalog digest, account, version, and operation kind before routing cancellation or recovery. Hosts can also call the low-level `execute_backend` contract directly. Share one `Arc` of the `ExecutionStore` between `ExecutionTool` and Runtime, and use the same `Policy` and `Clock` in both. Tool wrappers must forward `Tool::matches_control_store` to preserve this check.

## Correctable tool execution failures

`ExternalResult::Failed.repair_hint` explicitly opts a terminal operation failure
into model repair. `None` retains the existing fatal behavior; `Some` contains
only a safe, actionable hint, and `code` must be safe for model consumption.
Adapters must not classify storage, authorization, uncertain side effects, or
Run/resource stop conditions as correctable. `retry_after` is for automatic
retry of the same operation and takes precedence over model repair.

The driver returns classified failures as failed tool messages. Schema and
preflight errors, explicitly correctable execution failures and retryable
pre-send failures delivered to the model share a budget of eight responses per
phase (per Run without phases). The ninth rejection ends the phase's Run with
`TOOL_INPUT_CORRECTION_LIMIT`. Successful intervening calls do not reset the
counter. `RepairPolicy.max_repairs` and `max_elapsed` govern validation of final
submissions and completion-tool results. The repeated-failure guard still
applies to both loops. The driver saves the protocol answer, messages and
counter in one checkpoint. The failed
operation remains settled in the ledger; recovery reuses its saved result.
Successful completion permits a classified failed Tool operation only after its
ID is acknowledged in `tool_repair.operations` in the same checkpoint as the
protocol answer. A hint alone never bypasses the completion guard.
Only a new model call may attempt a corrected action. Budgets, deadlines,
authorization and unknown-outcome reconciliation remain mandatory.

A host can dispatch a tool independently of the model loop and receive the
same ledger receipt. When a settled failure blocks completion or phase sealing,
the runtime reports its saved failure code. A proven pre-send failure settles
at zero and a failure after send keeps its measured usage. An unresolved outcome
requires recorded ambiguity evidence.

File tools opt in only known input/match errors and workspace CAS/path lookup
failures. Storage capacity, output exhaustion, storage, permission, artifact-integrity and unknown
errors remain fatal. Feedback excludes file bodies, raw decoder errors and
secrets. Acceptance covers deterministic Memory and PostgreSQL driver repair,
shared limits and recovery without re-executing a saved operation.

| File error | Classification and correction |
| --- | --- |
| `NO_MATCH`, `MULTIPLE_MATCHES`, `EMPTY_MATCH` | Repair: read exact current text and provide a nonempty unique match |
| `PATH_NOT_CANONICAL`, `PATH_ALIAS`, `FILE_PARENT`, `DUPLICATE_PATH` | Repair: list files and correct the path or edit set |
| `CURSOR`, `RANGE` | Repair: restart pagination or correct the byte offset |
| `BINARY`, `NON_UTF8` | Repair: choose a UTF-8 text file/text edits |
| `BINARY_ARTIFACT` | Repair: use `document.view` or an image input for a saved binary artifact; no binary bytes are returned |
| `NON_UTF8_TEXT` | Repair: request an aligned UTF-8 text range or choose a text source |
| `BINARY_TEXT` | Repair: choose a plain text source without binary control characters |
| Invalid `expected_revision` shape | Schema repair before invocation; adapter diagnostic also allows correcting revision |
| Workspace `Conflict`, `NotFound` | Repair: refresh list/read revision/digest/cursor or select/create the correct path |
| Artifact `Conflict`, `NotFound` | Fatal: do not reinterpret missing/inconsistent owned references as workspace CAS |
| `EDIT_LIMIT`, `PAGE_LIMIT`, `RANGE_LIMIT`, `SEARCH_LIMIT` | Repair: correct argument count/byte range using a safe hint generated from the store policy; limits are unchanged |
| `INPUT_LIMIT`, `SEARCH_MATCH_TOO_LARGE`, `SEARCH_SCAN_LIMIT` | Fatal serialized-input/output resource stop; limits are unchanged |
| `CAPACITY`, other capacity/identity/metadata errors, decoder errors, unknown invalid codes | Fatal; no guessed classification |
| `Storage`, `PermissionDenied`, other errors | Fatal; never ask the model to repair host authority or storage |

Custom `StandardToolStore` adapters must reserve workspace `Conflict` for
known atomic CAS/input conflicts and `NotFound` for requested paths; report
backend/transaction uncertainty as `Storage` or the appropriate non-input error.

File descriptor version `runtrell-files-4` declares the active store's page,
read/search and edit-count bounds in its input schema. The canonical path and
search-query constants are shared with `DataStore`. Schema rejection uses the
existing `TOOL_INPUT_INVALID` feedback and checkpointed `tool_repair` path before
dispatch; execution rejects byte/count violations with safe fixed prose plus
public policy values, never copied input or storage diagnostics. A corrected
call is a new operation. Capacity, authority, integrity and storage errors do
not become repairable merely because another argument error is repairable.
See [workspace.md](workspace.md#file-tool-input-bounds) for byte semantics.

## Owner command receipts

`resume_held(run, expected_revision, command, now)` and
`settle_recovered(run, operation, recovery, command, now)` return `OwnerReceipt`.
The generic public types are defined in [owner.rs](../../crates/runtrell/src/owner.rs).
`OwnerCommand { key, request_digest }` is supplied by the authorized host: both
strings must contain 1–256 ASCII graphic bytes. Keys are unique across one store
(one Postgres schema); a host must namespace them across tenants and persist its
canonical request/digest before making the call. The runtime records the typed
request too and refuses retargeting a key even if its digest is reused.

On first success, the state/accounting change and receipt commit together. The
receipt binds command, Run, typed request (including operation/recovery or expected
revision), result (`Resumed { revision }` or `Settled(SettlementRecord)`), and the
first successful caller's Unix-millisecond time. A retry with the same key, digest
and typed request returns that exact historical receipt before checking current
Run state; changing only `now` does not create a new effect. A changed digest,
Run or request returns `Conflict`. A fresh settlement key for an already recovered
operation also returns `Conflict`, rather than attributing the old effect to a
different command. Refusals create no receipt.

For a fresh resume the store checks, under the same transaction/Run lock: cancel or
terminal (`Closed`), expected revision (`Conflict`), hold (`NotHeld`), live claim
(`OwnershipLost`), deadline at or before `now` (`Deadline`), any operation still
awaiting the operator (`Conflict`), and all ancestor budget accounts (unknown policy,
exhaustion, used plus reserved token/cost/quantity capacity). Refusals preserve the
hold and all other state. Success clears the expired owner and queues the Run at
the next revision; a worker must acquire a new claim. Business authorization,
configuration identity and other host policy checks remain the host's responsibility.

`owner_receipt(key)` is a read-only lookup independent of current Run state. Hosts
can reconcile their own audit after a crash, including after progress, cancellation
or another hold, without inferring causality from the current revision. The API
does not grant authorization based on possession of a command key.

Postgres additionally exposes `resume_held_in(&mut tx, ...)` and
`settle_recovered_in(&mut tx, ...)` with the same remaining arguments and code path.
The caller owns COMMIT; an error rolls the call back to its savepoint. Host audit
and runtime receipt/effect can share that transaction. See [Postgres](postgres.md)
for initialization, locking and privileges, and [budget](budget.md#price-lines-and-owner-settlement-recovery)
for accounting checks. See [tool outcome evidence](../operation-boundary.md)
for reconciliation of a send with an uncertain outcome.

<!-- generated-contracts -->
## Rust API contracts

Generated from the public Rust source by `cargo run -p xtask -- api-doc`. See [api.rs](../../crates/runtrell/src/api.rs) for the complete field, result, error, and enum definitions.

```rust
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

pub struct ContinuationPolicy {
    pub instruction: String,
    pub max_continuations: Option<u64>,
}

pub struct CompactionPolicy {
    pub min_remaining_tokens: u64,
    /// Preserve typed observations and unresolved diagnostics in the next request.
    #[serde(default)]
    pub preserve_progress: bool,
    /// Maximum completed compactions without new typed progress.
    #[serde(default)]
    pub max_without_progress: Option<std::num::NonZeroU64>,
}

pub struct RunHandle {
    pub tenant: String,
    pub id: String,
}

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

pub struct RecoveryProof {
    pub bytes: Vec<u8>,
    pub generation: String,
    /// Absolute Clock timestamp in Unix milliseconds. A later preparation must never extend an old reservation.
    pub expires_at: u64,
}

pub struct PreparationContext {
    pub claim: Claim,
    pub principal: String,
    pub key: String,
    pub attempt: u32,
    pub target: String,
}

pub struct PhysicalSendObservation {
    pub sequence: u32,
    pub bytes: Vec<u8>,
}

pub struct PhysicalSendEvidence {
    pub observations: Vec<PhysicalSendObservation>,
    pub completeness: EvidenceCompleteness,
}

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

pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDescriptor>,
    pub max_output: u64,
    pub metadata: Value,
    pub images: Vec<crate::images::ImageReference>,
    pub attachments: Vec<crate::attachments::Attachment>,
}

pub struct ModelReply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub complete: bool,
    pub metadata: Value,
}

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

pub struct PriceEvidence {
    pub price: Price,
    pub input_micro_usd: Option<u64>,
    pub output_micro_usd: Option<u64>,
}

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

pub struct SvgAuthorPrice {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub reasoning_in_output: bool,
}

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

pub struct JsonPosition {
    pub line: usize,
    pub column: usize,
    pub byte_offset: usize,
}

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

```
