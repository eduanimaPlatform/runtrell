# Changelog

## Unreleased

## 0.13.0-rc.28

- Use checked PostgreSQL functions for admission, cancellation, Run erasure
  and budget account creation. Restricted admission logins use ownership-checked
  functions to read Run status, events and results.
- Stage Run erasure with the worker role and confirm it with the payload
  executor role. Confirmation checks that stored payload copies have been
  removed and preserves normalized accounting results, including attempts settled
  at the reserved amount.
- Identify an unreadable Run in dispatch diagnostics. Release its queue place
  and Run permits when the saved work records establish that it is safe. Apply
  the configured transcript purge and retry incomplete cleanup without a Run permit.
- When closing a reservation after the usage window, retain observations marked
  `UsageIssue::Invalid` for audit and exclude them from the charge, including
  any attached SVG author usage.
- Return public result metadata from the ownership-checked projection, including
  the configuration revision at the maximum accepted specification depth. Service
  policies resolve authorized artifact references from the public Run status.
- Check saved Run-wide effects before inferring stop and cleanup during model
  settlement. Fence writes to erased Runs and restrict attempt request changes to
  checked transitions.
- Install the revised PostgreSQL definition into an empty schema.

## 0.13.0-rc.27

- Install trusted host DDL with the runtime and the execution service in one
  definition and transaction through
  `runtrell_service::Store::initialize_with_schema`. The host DDL is part of the
  recorded fingerprint, and a start with another host DDL is refused.
  `Store::verify_schema` checks the definition for processes that do not serve
  admissions.
- The admission privilege check covers the objects of the runtime and service
  definitions, recorded at installation, and the views and rules that use their
  relations. Writes on host objects are accepted. Schema `CREATE`, ownership,
  role attributes and reachable roles stay refused.
- Add `Store::connect_trusted_with_schema` for a host whose admission process is
  itself trusted to write runtime state. It checks the definition and capacity
  without checking the privileges of the login.
- A refused initialization, definition check or privilege check ends its
  transaction before it returns, so no lock on the schema outlives the refusal.
- Schemas installed by earlier releases are not accepted. Install into an empty
  schema.

## 0.13.0-rc.26

- Install the PostgreSQL runtime and execution-service definitions into an empty
  schema. The recorded source and catalog fingerprints identify the layout.
  Each startup verifies the definition in one transaction.
- Reject aggregate routines, inbound foreign keys from outside the runtime
  relations, and columns, defaults or checks that depend on user-defined types,
  functions or operators. Runtime and service functions fix their search path to
  `pg_catalog, pg_temp`.
- Use `PgStore::initialize_with_schema` and `PgStore::connect_with_schema` with
  one SQL definition for a trusted extension.
- Use the `text` document tag for UTF-8 content and `base64` for encoded bytes.
  Document and media sources reject the old `string` tag.
- Return the stored completion ID in successful execution-service status
  responses over gRPC and HTTP, even if the result body is unavailable.
- Create execution-service Runs and idempotency receipts atomically under the
  database admission limits. Cancellation checks the recorded owner and
  derives stop and cleanup requirements from locked work records.
- Grant the admission login direct reads and execution of the three service
  entry points. A worker stages SQL erasure and a separate payload executor
  records completion for the saved Run tree after deleting external payloads.
- Record Watch events through database triggers and project terminal events
  from the stored Run. Match a completion to settlement by tenant, Run ID,
  and completion ID.
- Open the next phase after cancelling a Run in a sealed phase so that payload
  erasure completes. Keep selecting a Run until its last seal is purged.

## 0.13.0-rc.25

- Exhaust token-limited accounts when valid token usage overflows during
  reservation closure. Keep the original observations and independently
  measured cost.
- Recheck the previous ACP turn on the next prompt after an unconfirmed stop.
  Admit new work after the Run reports that it stopped.
- Preserve image usage from the original sender after takeover so the current
  owner can settle it even when the response exceeds storage limits. Apply
  PostgreSQL migration 0013 to record the sender on new attempts. It changes the
  table only when the column is missing. Rust code
  constructing `Operation` directly must supply the `send_worker` field.
  Test code constructing `FakeImages` directly can use `..Default::default()`
  to leave its new response gate unset.
- Bound body admission by the dispatch deadline and let the expiry sweep reclaim
  attempts still waiting on store locks. Apply reservation deadlines consistently
  in the memory and PostgreSQL stores.
- Use `ResolutionError::Unavailable` for temporary external attachment
  failures and `ResolutionError::Rejected` for a refused binding. Replace
  the former unit value with the appropriate variant in resolver implementations.
- Reserve an unused loopback socket for the provider connection-refusal test
  to prevent other parallel fixtures from claiming its port.
- Public API changes introduced in 0.13.0-rc.22 include
  `Error::RetryBackoff { until }` and `CloseReason::ToolPreparationRejected`.
  Update exhaustive matches for both variants. The public test helper
  `budget_contracts::slow_shared_account_selection` takes a store-clock
  validity window as its second argument.

## 0.13.0-rc.24

- Apply PostgreSQL migration 0012 with the schema owner. Terminal transitions
  clear service capacity waits within the Run transaction, and worker wait
  changes check the current lease. The execution API can withdraw direct
  `UPDATE` privileges on `service_runs`.
- Make the bubblewrap root read-only while keeping the Workspace and temporary
  directory writable.
- Exercise Python result lookup and reclamation under Linux isolation and
  record their timings. Give the Linux lifecycle fixtures five seconds for
  cold resource acquisition.
- Preserve separately measured cost when the token count overflows during
  reservation closure.

## 0.13.0-rc.23

- Add `RunStore::terminate_at_reservation` for Runs whose execution definition
  is unavailable. After the latest claim expires, close unsent reservations
  at zero. After the recovery window ends and a terminal Run has confirmed
  stop and cleanup, charge unresolved sends at the greater of their pinned
  reservation and valid, representable usage for each budget dimension.
  Validate primary usage and SVG author usage separately for that charge.
  Preserve all receipts and observations, including invalid or overflowing
  components. Attempts with sufficient evidence still use ordinary settlement.
  This includes released resource extensions and Sandbox attempts with
  confirmed physical reclamation.
  Close child admission receipts at zero when the child Runs have finished
  and settled. Release the associated permits in the same transaction.
- Custom `RunStore` implementations must implement the new fenced, atomic
  transition. Rerun PostgreSQL initialization to apply migration 0011, which
  adds the late-result rejection marker required by `PgStore::connect`.

- Execution APIs now obtain the ledger from the Run's `ExecutionStore`.
  Remove ledger arguments from `Runtime::execute_backend`,
  `Runtime::cancel_backend`, and `ExecutionTool::new`. Remove the ledger type
  parameter from `ExecutionTool` and share the runtime's store `Arc` with the
  registered tool. Forward `Tool::matches_control_store` in custom wrappers.
  Use `ExecutionStore::execution_ledger` for ledger inspection and
  reconciliation. The standalone `MemoryExecutionLedger` and the free
  `request_cancel` function were removed.
  Both `MemoryStore` and `PgStore` implement `ExecutionStore`.

## 0.13.0-rc.22

- Detect PDF encryption only at active cross-reference tables and streams.
- Return unsupported document and byte-limit preparation refusals as settled,
  non-billable tool failures before dispatch.
- Wake PostgreSQL capacity waiters when an applicable attempt deadline expires.
  A lookup-only recovery window does not wake a new reservation.
  Reservation and send-slot acquisition refuse from the same instant that
  wakes the waiter, so an expired Run is not reclaimed again and again.
  Rerun initialization to add the capacity deadline column.
- Use the reservation store's clock to select shared budget accounts and
  recheck their validity after acquiring reservation locks. Retry expired
  selections even when the old account has unknown usage.
- Keep ACP prompts open through retry backoff. Close the connection after
  responding to a prompt whose stop remains unconfirmed. Require retained
  successful output for A2A admission.
- Update custom `OperationStore` implementations to provide
  `budget_selection_time` and check `ReservationOptions::validate_time` using
  that clock. The driver passes the same clock's time to account selectors.
  Include `Error::RetryBackoff { until }` and
  `CloseReason::ToolPreparationRejected(code)` in exhaustive matches.
  Pass a store-clock validity range to the testkit's
  `slow_shared_account_selection` helper.
- Remove approval context and free-form reasons in the Run erasure transaction.
- Size supported OpenAI Responses raster inputs by dimensions and model rules.
  Check the provider input count before paid inference.
- Reject inconsistent explicit and resolved revisions in the consumer pin check.
- Save image usage from the original send when its lease expires before the
  image can be stored, so a successor can settle it.

## 0.13.0-rc.21

- Treat a storage byte limit as `Error::StorageByteLimit`. PostgreSQL maps
  SQLSTATE `53400` to that error. A rejected body write ends the Run with
  `Terminal::StorageByteLimit` and preserves its last committed checkpoint
  and attempt bodies. Reservations for unsent and proven-unsent attempts can
  settle without updating those bodies.
- Record image usage in the attempt before storing images or the result receipt.
  The receipt remains recoverable after lease expiry. A storage limit settles
  measured usage and records the typed cause so a successor can finish a failed
  terminal write without re-sending or charging again.
- Add `TranscriptPolicy::PurgeOnTerminal` to purge eligible unsuccessful
  Runs in the terminal transaction while retaining their state, reason, usage
  and accounting. The purge removes the checkpoint and keeps the marker on the
  Run. Pending recovery and storage-limit failures retain bodies.
- Add `TranscriptPolicy::PurgeOnFailure` to apply the same unsuccessful
  terminal purge while retaining successful transcripts and outputs for later
  reads by the parent Run.
- Execution service admission reports a storage byte limit without a retry
  hint (HTTP 507 or gRPC `RESOURCE_EXHAUSTED`). Rerun `Store::initialize`
  to apply the storage control columns and projections to PostgreSQL schema 13.
  `PgStore::connect` rejects schemas missing those columns.

## 0.13.0-rc.20

- Recheck the Run account and its ancestors immediately before starting the
  finalizer. Completion still checks admission in the store transaction, since
  another attempt can settle while the finalizer is running.
- Preserve operation-bound evidence for lost commit replies, unverified receipts,
  and interrupted dispatches. Tool recovery retains this evidence with the
  original operation and attempt across failed lookups. See
  [the migration guide](docs/operation-boundary-migration.md) for adapter changes.
- For a same-claim tool send with no saved result, a failed lookup's dispatch
  error changes from `UsageUnknown` to `Pending("external reconciliation")`.
  Continue lookup on the same operation and attempt. Receipt evidence can take
  precedence over acceptance while retaining the tool's accepted external ID.
- Provision PostgreSQL schema version 13 for the per-attempt accepted external ID.
- The design, adoption and requirement documents are now in English. The ACP
  handover option reads "Send to next reviewer".

## 0.13.0-rc.19

### Changed

- With `settle_superseded_model_at_reservation`, a replaced model or compaction
  attempt now settles at its reservation whatever made its outcome unknown,
  including a lost or unreadable response, a lost accepted job and an
  observation whose usage cannot settle. Previously only an unconfirmed
  dispatch did. Saved measured usage that can still settle the attempt takes
  precedence, and the setting remains off by default.

### Fixed

- A replaced attempt that its owner settled no longer blocks transcript purge.

## 0.13.0-rc.18

- Select shared budget accounts when reserving each dispatch attempt. The Run
  and shared accounts are reserved atomically. Recovery, release, and settlement
  use the saved account set. A separately billed retry selects shared accounts
  again. Rust callers using exhaustive `DispatchRequest` and `Operation`
  literals must supply the new account fields.

- Allow host-selected shared budget accounts to carry a validity window.
  Reservation checks the window under lock and requests a fresh selection if
  it expires. The shared-budget hook now returns `SharedBudgetSelection`, and
  store adapters implement `OperationStore::begin_with`.
- Quote shrinking model requests against all accounts charged for the attempt.
  Refuse charges that shrinking cannot accommodate without parking for a quote.
- Bind model recovery proofs to the exact reserved request, including the final
  output limit under `Shrink`. Store the proof before sending and use the saved
  request for recovery lookup. Store adapters implement
  `OperationStore::save_model_recovery_proof` for proofs prepared after reservation.
- Fence the first request body against the current claim and attempt deadline
  in the store. Expired unreleased attempts return their reservations and
  dispatch slots atomically, including after a worker drops. All host
  preparation waits use the attempt deadline, observe live claim renewal and end
  on a worker stop. A replay after proof of non-execution is settled like any
  unsent attempt, and an expired recovery proof refuses the body.
- **Breaking Rust API:** `OperationStore::mark_sent` and `mark_approved_sent`
  are removed. Stores record a send with `mark_pending_send` and release the
  body only through `begin_body`. Contract tests find the one-step helpers in
  `runtrell_testkit::SendBody`.
- A failure around the worker before the body (stop, lost or expired claim,
  handoff, no send permit, temporary storage failure and any other error that
  says nothing final about the request) closes the attempt unsent and returns
  its reservation. The next dispatch admits the same attempt again, from
  `drive`, `Runtime::dispatch` and sandbox execution alike. Refusals, invalid
  input, cancel, deadlines, retry and budget limits and an ended recovery proof
  stay final. `Error::interrupts_dispatch` tells them apart.
- One attempt is released at most `MAX_RELEASES` (32) times; the next close is
  final with `RELEASE_LIMIT`.
- Admitting a released attempt again overwrites its zero-usage record, sizes a
  Shrink reservation against what remains (a proven replay keeps its stored
  request, send count and usage) and asks an unanswered approval again. Recovery
  preparation before a reservation ends on a worker stop or a lost claim. A
  temporary failure of model request preparation or of a managed adapter before
  its body no longer ends the Run or records a failed attempt.
- **Breaking Rust API and schema:** `Operation` gains `releases`, and the
  PostgreSQL `attempts` table gains the column of that name.
  Initialize PostgreSQL schema 12 in an empty schema.
- **Adapter duty:** an adapter that receives `ToolContext::managed_send` must
  release the body through it before it sends. Stores refuse an adapter result
  that claims `NonBillableReason::WorkerReleased`.
- **Breaking Rust API:** `ManagedSend::begin_body` is async and returns
  `Result<()>`; `ManagedSend::authorize` is async. `OperationStore::defer_unsent`
  is removed. Stores must implement `begin_with`, `save_model_recovery_proof`,
  `mark_pending_send`, `begin_body` and `settle_expired`.
  `abort_unsent_at_limit` takes a `CloseReason`, and `NonBillableReason` gains
  `WorkerReleased`. `begin_with` must admit an attempt released by its worker
  again under its own number.
- A billed or accepted result from an adapter that never released its
  `managed_send` body is held as an ambiguous outcome.
- Allow PostgreSQL Run erasure after an unconfirmed model attempt has been
  settled at its reservation. Document the privileges needed by the erasure role.

- Exercise peer admission during sustained child registration on PostgreSQL
  and Sandbox permit reuse during overlapping acquisition and cleanup.
- Check Gemini and OpenRouter reviewer reservations against loopback sends
  and settlement, and verify run-scoped reads of saved provider Artifacts.
- Record pinned Linux ACP, MCP, A2A and DAP interoperability results and
  Linux OCI process-loss results in the requirements trace.

- Allow hosts to register memory reclaimers on a `MemoryBudget`. Reservations
  that would wait, including internal reservations, try to reclaim held bytes
  while keeping FIFO admission.
- Expose `MemoryBudget::has_waiters()` so holders can release newly reclaimable
  bytes while reservations are already waiting.
- Admit shared worker memory before reading workspace or artifact bodies, and
  retain the reservation with the returned range or prepared bytes.
- Reserve model and image inputs as a group before reading them. Prepared
  requests retain admission through sizing and sending. Document views reuse
  their reservation when reading or rebuilding a PDF selection.
- **Breaking Rust API:** Body and attachment sources receive the caller's
  reservation and can declare their read working set. Hosts can hand off
  prepared bytes and split an exclusively held reservation for cache storage.

### Fixed

- Let account chains opt in to settling an unconfirmed model dispatch at its
  reservation when its replacement settles successfully, so successful runs can
  purge their transcript. The original outcome remains unknown. Rust callers
  using exhaustive `AccountPolicy` literals must supply
  `settle_superseded_model_at_reservation`.

- Root service admission counts unfinished registered child Runs toward the
  shared tenant and principal queue limits. Child registration uses child permits.
- Request a stop under the cancel grant if execution authorization is revoked
  during acquisition or detected after a worker takes over a bound environment.
  This also applies to registered execution tools.
- Require the full execution identity before recording an observation or
  accepting resource release and cost evidence.
- Defer Linux scratch reclamation when recovery cannot collect output because
  another worker holds the operation lock.
- **Breaking Rust API:** Managed provider credential resolvers return async
  futures. A refresh that waits past the send deadline is dropped before sending.
- An MCP server that asks for input ends the Run and keeps the unresolved
  effect recorded instead of waiting.
- Classify all PostgreSQL I/O failures, including temporary name resolution
  failures, as transient storage errors so workers can retry after an outage.

## 0.13.0-rc.17

- Search linked and inline workspace text in path and line order through
  a bounded scan of verified ranges.
- Allow a host to confirm a receipted owner operation with a stable ID
  before an intermediate phase seals.
- Back off reacquisition of terminal runs that are still settling.
  Initialize PostgreSQL schema 11 in an empty schema and pass the current
  time to `PgStore::recovery_candidates` in custom recovery loops.
- Allow a worker to stop between dispatch commit and request-body send
  and leave the intent available for takeover.

## 0.13.0-rc.16

- Build PDF selections from the selected pages' reachable objects.
- Add `document_view::PdfPages` to validate an original once and iterate
  over its sanitized one-page PDFs.

## 0.13.0-rc.15

- End runs on permanent model HTTP rejections while preserving unresolved
  usage and reservations for reconciliation.
- Bound model attachment repair with persisted correction and progress checks.
- Allow up to 120 seconds from the first model attempt for lease takeover and
  one authorized outcome retry within the run deadline.

## 0.13.0-rc.14

- Cache verification of immutable external bodies within a `DataStore` so later
  range reads fetch only the requested bytes.

## 0.13.0-rc.13

- Reduce peak allocations when sending inline documents and images. Provider
  requests borrow stored attachments, serialize base64 into the request body,
  and reuse those bytes for token counting and attachment echo redaction.
- Bound structural PDF stream decoding before page selection.
- `document.view` stores its page selection as a checkpoint receipt keyed by
  operation and attempt, so a timed-out preparation is re-prepared or reused
  instead of re-reading the source, and the next model step rebuilds the
  selection after re-authorizing it.
- Await the transaction rollback when queue insertion fails on a capacity
  error, so the connection returns to the pool clean.
- **Breaking workspace data format:** Start with workspace schema 4 and link
  immutable host file versions for large workspace files. PostgreSQL control
  and queue tables remain at schema 10.
- **Breaking Rust API:** Configure `WorkerLimits.memory_budget_bytes` per worker.
  Handlers can reserve a byte weight before loading input and retain it while
  preparing and consuming that input. Requests exceeding the worker budget
  return a typed error. A running blocking callback retains its reservation if
  its handler is cancelled.

## 0.13.0-rc.12

- Cut the PostgreSQL pool-return check to one statement while discarding
  sessions with open or failed transactions.
- Remove redundant PostgreSQL savepoints from store-owned transitions.
  Host transactions and dispatch candidates retain their rollback boundaries.
- Add an opt-in PostgreSQL service benchmark using a delayed fake model.

## 0.13.0-rc.11

- Park service Runs in PostgreSQL when operation permits are exhausted. An
  eligible permit release wakes workers. Periodic scans recover missed wakes
  and keep the existing service scheduling order and lease fences.
- **Breaking Rust API:** Use `WorkerResources::with_memory_stage` for
  synchronous memory-heavy work and keep external awaits outside the callback.
  Configure driven Runs and memory stages independently.
- Validate PostgreSQL capacity settings at startup. Configure higher Model and
  Tool limits through the existing capacity maps at every applicable scope.
- Apply changed capacity settings on existing PostgreSQL schemas. Held permits
  drain naturally and count toward the new limits until released.
- Release concurrency permits when a completed provider send is durably
  recorded, including failure and ambiguous outcomes. Unknown spend stays
  reserved for settlement.
- Provision a fresh PostgreSQL schema version 10 before attaching rc.11
  execution-service workers. See the [execution service design](docs/design/execution-service.md).

## 0.13.0-rc.10

- Strip provider item IDs and statuses from managed OpenAI Responses background
  continuations before creation and input-token counting. Replayed messages and
  tool calls keep their content, and tool outputs still match by `call_id`.
  Background continuations carry no reasoning items. Synchronous Responses
  continuations still replay encrypted reasoning.

- Discard PostgreSQL connections returned with open or failed transactions
  when using `runtrell_postgres::pool_options()`, including after cancellation
  during transaction startup.
- Set PostgreSQL read-only and snapshot isolation characteristics in the
  opening `BEGIN` statement.

## 0.13.0-rc.9

- Retrieve managed OpenAI Responses background results without requesting
  encrypted reasoning. Background continuations replay messages and tool
  calls and outputs without carrying forward reasoning items.
- End a background attempt when retrieval returns a permanent client error.
  Report the sanitized provider diagnostic with phase `poll_http_error` and
  leave the accepted request's usage unresolved.

## 0.13.0-rc.8

- Retry transient worker claim and renewal failures. Bound renewal by the last
  confirmed lease expiry, stop the handler at expiry, and return permanent
  storage failures to the host.
- Report permanent execution-service storage failures as gRPC `INTERNAL` and
  HTTP 500 with reason `storage_failure`. Transient failures retain their retry hint.
- Propagate permanent storage errors during standard image tool preparation.

## 0.13.0-rc.7

- **Rust API:** PostgreSQL operations return `Error::TransientStorage` for
  temporary failures. Hosts can retry claim renewal within the last confirmed
  lease deadline and stop on permanent or unclassified failures.
- Extend acceptance tests to cover shared Workspace and Artifact recovery after
  an OCI process is killed, a truncated HTTP body after context compaction,
  and stop, collection, and settlement through a host Tool.
- Add a compatibility manifest and a Cargo lockfile pin check for adopters.
- Rebaseline the catalog and execution-service acceptance trace at rc.6.

## 0.13.0-rc.6

- Report `BudgetReached` (`budget_reached` in service status) when the
  additional model attempt cannot be reserved. The original attempt remains
  available for usage lookup and settlement.
- Offer the OpenAI Responses `standard-background` binding for GPT-6.2 Sol
  with the default completion window and Standard prices.
- Support inline image inputs with OpenAI Responses background execution.
  Attachment inputs still require a synchronous binding.

## 0.13.0-rc.5

- Let hosts opt into one separately reserved recovery send through
  `Policy::allow_model_outcome_retry` after model result lookup cannot resolve
  an unknown outcome. The original attempt keeps its reservation for later
  settlement. Run `PgStore::initialize` before connecting workers to a
  PostgreSQL schema that lacks the new attempt column.
- **Breaking Rust API:** `DispatchRequest` and `Operation` include flags for
  the replacement and superseded attempts. `DispatchRequest::new` initializes
  an ordinary attempt.
- Offer the OpenAI Responses `standard-background` binding for GPT-6 Luna.
  Hosts select it per connection to retrieve an accepted response by ID.
  The synchronous Standard binding remains available on the same model.

## 0.13.0-rc.4

- Submit now requires a bounded immutable specification body with a host-defined
  media type (**breaking execution service API**). Runtrell verifies the digest
  and retains it in the admission receipt. Host policies derive the runtime
  specification from the verified bytes. Update both gRPC and HTTP clients and
  provision a fresh admission schema.
- Exercise ACP v1, MCP 2026-07-28 stdio, A2A 1.0 JSON-RPC/SSE, and
  read-only DAP launch against pinned upstream SDKs in Linux CI.
- Acknowledge DAP launch after configuration, as expected by Debug Adapter
  Protocol clients.

## 0.13.0-rc.3

- Replace Chrono and Chrono-TZ with Jiff for model pricing dates and time zones.
- **Breaking Rust API:** Add `Connection.prompt_cache_key` to provider connection
  literals. Set it to the host's authorization-scoped opaque ID to opt into
  OpenAI Responses prompt caching. Use `None` to disable it.
- **Breaking Rust API:** Service retry hints use `wire::RetryDuration` in place of
  `pbjson_types::Duration`. The protobuf field and its JSON representation are
  preserved.

## 0.13.0-rc.2

- Preserve the host-provided `RunSpec.request_key` through service admission and
  execution. Pass the wire idempotency key to the host policy and retain scoped
  admission receipts for retries.
- Add shared concurrency limits for host-assigned provider quota groups. Model
  and image-tool calls can consume the same group across tenants and workers.
- Provision a fresh PostgreSQL schema version 9. Update explicit `Capacity` and
  `SlotRequest` literals and service policy implementations for the new API.

## 0.13.0-rc.1

- Add durable execution admission over gRPC and HTTP/JSON. Both endpoints use
  one Protocol Buffers contract and share status, cancellation, result and event
  handling. Resume gRPC streams and SSE with the same event sequence.
- Dispatch accepted Runs through a PostgreSQL-backed worker with bounded
  concurrency, tenant and source fairness, and generation-fenced recovery.
  Extend `Capacity` with source and principal Run limits. Update struct
  literals that enumerate every field.
- PostgreSQL storage now uses schema version 8. Provision a fresh schema when
  upgrading from version 7. Initialize service admission before starting API
  replicas or workers.

## 0.12.0

- Publish driver lifecycle observations with store-backed reconstruction.
- Route asynchronous, single-send host approvals through a fenced operation ledger.
  Fresh PostgreSQL schemas use version 7 and persist the review history.
- Expose cancellation acceptance separately from external stop confirmation.
- Add ACP v1 sessions, streamed tool updates and scoped approval over stdio.
- Discover and invoke MCP 2026-07-28 tools over stdio through the driver.
- Serve authenticated A2A 1.0 text tasks with durable status lookup and SSE.
- Inspect local development Runs through DAP at phase and tool dispatch boundaries.

## 0.11.6

- Preserve HTTP status and safe error identifiers or a local failure class
  when OpenAI Responses input-token counting fails. Inference remains unsent
  and the attempt settles at zero.

## 0.11.5

- Return `RenewOutcome::Released` when the current claim sealed an intermediate
  phase and released its lease. Hosts can stop that heartbeat and complete the
  in-flight drive. Active renewals return `RenewOutcome::Renewed(Claim)`.

## 0.11.4

- Preserve definite tool failures and their settled usage when a host dispatches
  a tool outside the model loop. An unacknowledged failure blocks successful
  completion with its failure code.
- Require recorded ambiguity before ending a run with an unknown outcome.

## 0.11.3

- Return a bounded number of correctable tool failures to the model independently
  of the host's validation-repair count and time limits.
- Report exact-replacement match counts and current CAS metadata in safe
  tool feedback. Distinguish workspace revisions from file revisions.

## 0.11.2

- Preserve reservations for Responses model errors reported as HTTP 429 or as
  a successful HTTP status with an error body when usage is unavailable.
- Reject inconsistent reported token totals on Responses and chat model
  bindings before pricing. Preserve the provider failure and the reported
  counters for reconciliation.
- Settle truncated HTTP 401 responses at zero as authentication rejections.
  Settle synchronous model replies with measured usage and an invalid response
  structure as definite failures eligible for bounded retry.
- Return field-specific repair hints for unsupported OpenAI Images request
  options detected before sending.

## 0.11.1

- Check durable run outcomes at test exit for both Memory and PostgreSQL.
  Tests that leave unresolved operations or operator work declare the exact
  expected state for each affected run.

## 0.11.0

- Construct ambiguous outcomes with explicit evidence and a closed reason.
  Inspect usage independently, including pending reports and proven non-billable attempts.
- Preserve definitive rejections, known results with unresolved usage, and
  accepted receipts across lookup failures. Report response byte limits separately.
- Return a retryable tool answer when a transient failure is proven to have
  occurred before the request could execute. Check scope refusals and correctable inputs separately.

## 0.10.0

- Settle definite OpenAI Images request rejections and confirmed pre-send
  failures at zero usage. Give the model tool feedback for correctable image
  inputs and keep reservations for ambiguous outcomes.
- Retain the HTTP status, sanitized provider error identifiers, and validated
  request ID in failed attempt diagnostics.

## 0.9.0

- Admit and rejoin child Runs within the active phase of a parent. A phase
  closes after its children finish, their work is reconciled, and their
  admission operations are settled. The next phase can reuse a logical child
  operation key with a fresh identity.
- Let tool input authorization return `Error::InvalidToolInput` for a new
  call the model can correct. The runtime checkpoints `TOOL_INPUT_INVALID`
  for that call before quoting or starting an attempt.

## 0.8.0 — media limits and read recovery

- Demote the oldest replayed tool documents and images to their existing text
  references when model input media exceed size or count limits. Keep the
  pending tool exchange and host inputs active. Token pressure still triggers
  context compaction when configured.
- Allow a recovery pass over the run's own saved file revisions after media
  demotion or compaction. Further reads of the same covered ranges count toward
  the stall limit. Document views report coverage of fixed source page ranges
  so a view-only loop can also stall.

## 0.7.0 — 2026-11-23 — session media replay

- Replay fixed tool-result documents and images in their original position in
  the active session, with current authorization on each request. Compaction
  keeps earlier media as text references and retains the pending exchange.
- Size Responses reservations using recorded media sizes and verify the complete
  input with the provider's token count before sending inference.

## 0.6.0 — 2026-11-22 — intermediate finalization

- Configure ordered phases within a Run. An intermediate submission seals its
  validated artifact, purges its transcript and fences its claim. The next phase
  opens a fresh conversation after host payload erasure is confirmed.
- Select tools and completion rules per phase. Phase changes preserve the Run's
  account, usage and attempt timestamps.
- PostgreSQL uses schema 5 for phase seals and retired operation markers. Provision
  a fresh schema for this release.

## 0.5.0 — 2026-11-22 — generic completion, typed progress and transcript purge

- Configure final submission or validated acknowledgement, typed repair and
  compaction progress, and transcript purge at successful finalization.
- Open an authorized Workspace image by logical path as a standard tool result.

## 0.4.0 — 2026-11-21 — request-sized input bounds and cancelled intent release

- The Responses adapter derives `input_upper_bound` from the prepared request,
  capped by the configured input limit, so compaction fires only as the real
  history grows instead of always or never.
- Cancelling a run releases reservations held by unsent model intents,
  including after a store reconnect.
- The continuation message tells the model to resume from the recorded progress.

## 0.3.0 — 2026-11-20 — allowance settlement and resource extension (breaking)

- Certified OpenRouter BYOK allowance evidence can settle together with the
  attempt, persisted receipt and shared balance in Memory or PostgreSQL.
- A provider adapter can separately reserve and settle a bounded lease
  extension with `DispatchRequest::extend_resource`. Direct Images SVG stays
  unavailable because its author request cannot enforce an output token cap.

## 0.2.0 — 2026-11-20 — bundled model catalog (breaking)

- Select providers with `connect_model`, a catalog ID and `Connection`.
  The bundled catalog supplies the endpoint, capabilities, limits and pricing.
- Managed sends require an outstanding reservation and use the original
  attempt's price snapshot for settlement. Use `SettlementRecovery.price: None`
  for bundled attempts.
- The connection settings include the retry policy. Documented transient
  Responses errors can create separately reserved attempts.
- OpenAI Responses connections can enforce a lower prompt or context ceiling
  with the provider's free input count before inference.
- Bundled Sunburst and Flare bindings support one bounded PNG generation or edit
  per attempt. Direct GPT-Image-2.6 uses the catalog's inherited Images 2/2.5
  policy to settle fully unreported cache counters as zero.
- GPT-6.1 Terra offers an opt-in Standard background Responses binding.
  The runtime persists its response ID and polls it against the original reservation.
- The Memory and PostgreSQL allowance ledgers support atomic, receipt-idempotent
  consumption of a certified shared provider allowance.
- OpenRouter credits and BYOK bindings require a payer-specific credential and
  match billed costs to the selected route. BYOK pins the separate upstream and
  credit charges. The FP8 credits binding prices both eligible routes before send.


## Included in 0.2.0 — text-only model file reads (breaking)

- `files.read` and `artifacts.read` return a UTF-8 `text` range to the model.
  Binary artifacts return `BINARY_ARTIFACT` with bounded metadata and guidance;
  invalid UTF-8 or binary controls are rejected. Host storage APIs still return
  raw bytes. The file descriptor version is `runtrell-files-4`.
- Stored output previews use text and trim an incomplete UTF-8 character.
  Their descriptor version is `stored-output-2`. `Tool::authorize_input` is
  called on new tool calls and saved-result replay so a revoked grant cannot
  expose a stored failure hint.

## Included in 0.2.0 — configurable no-progress stop (breaking)

- `RepairPolicy.max_no_progress` is now `Option<NonZeroU64>`: the default is
  `Some(3)`, an explicit `None` disables the repeated-failure count, and
  `Some(N)` sets another threshold. This applies to output validation and tool
  input/execution repair. Rust callers that construct the field must use the
  option type; serialized policies must explicitly include the field.
- The full repair policy is pinned in Run checkpoints. A resumed runtime with a
  different policy is refused before further model or tool work. Previously
  saved checkpoints without the field are not reopened; no migration is provided.
  Budget, deadline, cancellation and authorization gates remain in effect.

## Included in 0.2.0 — partial price evidence (breaking)

- Add `Price::cost_breakdown` and optional `Usage.price_evidence` with a pinned
  price and independently known input/output micro-USD components. Components
  round independently for audit and are not additive billing amounts. OpenAI
  Images records them even when missing cache data keeps the full bill unknown;
  SVG author cost remains in `SvgUsage`. Owner recovery recomputes components,
  preserves known evidence, and still settles the complete attempt only once.
  Rust callers constructing `Usage` must initialize `price_evidence` or use
  `..Usage::default()`; no consumer revision or stored operation is changed here.

## Included in 0.2.0 — owner commands (breaking)

- `OperationStore::resume_held` now takes an expected Run revision, `OwnerCommand`
  (host key and request digest), and Unix-millisecond `now`; it returns an immutable
  `OwnerReceipt`. Cancellation/terminal state, a stale revision, missing hold, live
  claim, reached deadline, unresolved operator work, and ancestor account admission
  or fully reserved capacity refuse atomically without changing the Run.
- `settle_recovered` also requires `OwnerCommand` and returns `OwnerReceipt` with
  `OwnerResult::Settled`; settlement still never resumes a Run. Implementations of
  `OperationStore` must update both methods and add read-only `owner_receipt(key)`.
  Same key/digest/typed request returns the original receipt despite later Run
  transitions; a changed digest or request conflicts. A new key cannot attribute an
  already settled operation to itself.
- Memory and Postgres persist the receipt together with its effect. Postgres adds
  `0002_owner_receipts.sql` without modifying `0001.sql`; initialize before using
  the new adapter (`connect` refuses a missing receipt table). Receipt UPDATE and
  DELETE are rejected. `PgStore::{resume_held_in,settle_recovered_in}` let hosts
  commit their own audit in the same transaction, using the same transitions.

## 0.11.6

- OpenAI Images usage and unsettled-operation recovery. `OpenAiImages` now normalizes the
  `ImagesUsage` response itself (`runtrell_providers::openai_images_usage`) instead of the
  Responses parser: cached counters are exactly 0 only for `gpt-image-2` and `gpt-image-2.<n>`
  models (the vendor states cached pricing does not apply to direct Images API requests) and
  stay unknown for other models with a distinct `Usage.unknown_reason`. Add
  `ImageCapabilities.response_model_aliases`. `Price` documents its four independent input lines.
  An Applied/Failed operation whose saved usage cannot settle now puts the Run in
  `Waiting(OPERATOR_ACTION_WAIT)` once it has no lookup window left, and the driver stops
  reconciling it. New `OperationStore::settle_recovered` (implemented by Memory and Pg; **hosts
  that implement `OperationStore` must add it**) settles the original operation once from a
  `SettlementRecovery` and records old/new usage and price basis in `Operation.recovery`; the
  Postgres schema gains `attempts.recovery` (added by `initialize` to an existing runtime;
  `connect` requires it). `Usage` gains `unknown_reason`.
  `settle_recovered` never resumes the Run: it leaves an operator hold (state `Waiting(OPERATOR_ACTION_WAIT)`,
  owner cleared) that only the new `OperationStore::resume_held` lifts; hosts implementing
  `OperationStore` must add `resume_held`.
  A provider result that is missing or incomplete (a model reply with `complete: false`, or no
  input/output totals) is not parked: the reopened Run still looks it up once and either recovers
  the reply or ends `OutcomeUnknown`. A Run parks only after a lookup returned the same evidence.

- Time-unit contract: every `u64` time and duration in the control API is
  milliseconds (absolute values are Unix milliseconds in the host `Clock` epoch).
  `Clock`, `RunSpec.deadline`, leases, operation `timeout`, `RetryPolicy`,
  `retry_after`, `recovery_until`, retention and queue deadlines are documented in
  place and in docs/design/api.md. **Breaking for hosts that used seconds:** the
  defaults changed to milliseconds (`DispatchRequest::new` timeout 30_000, default
  `RetryPolicy` backoff 1_000 / max_elapsed 60_000, file-tool timeout 30_000,
  `DocumentViewLimits.timeout` 60_000); `runtrell-providers` now reads
  `ModelLimits.timeout` as milliseconds, compares `ToolContext.deadline` with Unix
  milliseconds, and converts HTTP `Retry-After` to milliseconds. The capacity-queue
  default wait for a Run without a deadline was `now + 60` (60 ms under a
  millisecond clock) and is now `CAPACITY_WAIT_MS` = 60_000. Add fake-clock
  boundary contracts (`runtrell-testkit::time_contracts`, retention tests).
- Split PostgreSQL startup: `PgStore::open` is replaced by explicit
  `PgStore::initialize` (schema, migration, `schema_config`, capacity seed; same
  idempotent behavior) and `PgStore::connect`, which verifies the existing
  schema version, tables and Capacity in one read-only transaction without DDL or
  writes. `connect` needs only `USAGE` on the schema and `SELECT` on
  `schema_config` and returns `NotFound`, `PermissionDenied`, `Unsupported` or
  `Conflict` on a missing or mismatched runtime. Hosts must rename `open` calls to
  `initialize` and use `connect` for processes that must not change the schema.

- Declare file-tool argument bounds from the active StoragePolicy and shared
  DataStore path/query constants. `runtrell-files-3` adds bounded list/search
  counts, read lengths, paths, text and edit arrays. Schema violations return
  through existing tool repair; runtime `PAGE_LIMIT`, `RANGE_LIMIT`,
  `SEARCH_LIMIT` and `EDIT_LIMIT` return safe hints with public policy ranges.
  UTF-8 byte and aggregate checks remain enforced at execution. Storage
  capacity, serialized input/output limits, authority and storage failures
  retain terminal behavior. Add shared Memory/Pg empty-query and UTF-8 repair
  regressions plus nondefault-policy schema/store boundary tests.

- Add required `Diagnostic.repair: DiagnosticRepair` and
  `Diagnostic.observation: Option<ArtifactObservation>`. Hosts declare Agent,
  Host, Operator or Unknown ownership and supply the checked artifact's content
  digest or content revision. DataStore, ValidationChain and the driver require
  every blocking diagnostic to explicitly permit Agent repair; a receipt flag or
  business error code cannot promote host-owned/unknown targets. Remove
  `ValidationChain.repairable_codes`; tool execution's correctable-code allowlist
  remains unchanged. Artifact syntax helpers leave ownership Unknown for the host
  to classify; candidate JSON/schema diagnostics explicitly classify Agent.
- Add required `RepairPolicy.max_no_progress: NonZeroU64` (default 3). Validation
  and tool repair checkpoint per-fingerprint occurrence counts, including A/B
  cycles, and stop with `VALIDATION_NO_PROGRESS` plus bounded safe codes.
  Observed artifact content/rule/owner define progress regardless of completion
  envelope or diagnostic prose. Unobserved diagnostics still bind the candidate.
  Restart and compaction preserve the counts independently of repair limits,
  budgets and deadlines. Hosts must update constructors, policies and checkpoint
  consumers; no old-format fallback. See docs/design/api.md.

- Add `ExternalResult::Failed.repair_hint: Option<String>` to the public tool
  contract (adapters must set it explicitly; no old-format fallback). Known
  correctable file failures now return safe code/hint tool feedback instead of
  ending the Run. File descriptor version is `runtrell-files-3`; numeric input
  revisions/ranges must be nonnegative, and create revision is explicitly null.
  Execution and schema repair share checkpointed counts/time limits. Settled
  failures only cease blocking finalization after their protocol feedback is
  acknowledged in the checkpoint. Recovery never replays the saved operation.
  Storage/permission/unknown errors, resource limits, retry, budget and deadline
  controls retain their stop/reconciliation behavior. Hosts must update their
  `Failed` constructors; see `docs/design/api.md` for classification details.

- Fix same-generation lease heartbeats aborting checkpoint saves with `Conflict`
  in MemoryStore and PgStore. `RunStore::renew` now extends only the owner's
  lease without advancing `RunRecord::revision`. Observe renewal via the returned
  `Claim` and persisted `owner.lease_until`, not a revision increment. Checkpoint
  CAS, ownership/generation/expiry fences, cancellation and deadlines still apply.

- Fix OpenAI Responses and chat completions (including OpenRouter) rejecting
  logical tool names such as `files.list`. Definitions and historical calls now
  use deterministic names within the provider's 64-character ASCII constraint;
  returned calls restore the original logical names. Distinct names that collide
  produce a configuration error before sending. Gemini names remain unchanged.
