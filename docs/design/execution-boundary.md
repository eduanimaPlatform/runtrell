# Execution boundaries

| Step | Persist first | Success response and recovery |
|---|---|---|
| 1 Admit | Request key and digest, effective settings, deadline, Session input order | Acknowledge after commit. A duplicate returns the original Run, and a different payload conflicts. |
| 2 Transfer ownership | Generation, lease, and Run revision | Return the claim after commit, then fetch fresh state. |
| 3 Reconcile | Outstanding operations, reservations, revocations, and existing results | Look up existing operations before making new decisions. Unknown outcomes may have executed. |
| 4 Authorize | Current policy, descriptor and account versions, deadline, and shared capacity | Denied model calls, tools, compaction, children, and retries start no new I/O. |
| 5 Reserve and admit the body | Request, identity, attempt, price, and account reservations | Record dispatch after reservation. Release the body after the store gate commits. |
| 6 Record result | Result, external ID, usage, settlement and slot state | Identical duplicates are no-ops. On recording failure, use lookup before replay. Unknown usage retains the reservation. Recording a completed provider send releases the concurrency permits. |
| 7 Checkpoint | Protocol state, public history, operation cursor, and context revision | Make the next decision after the CAS commits. If only the result was saved, reapply it from the ledger. |
| 8 Finalize | Validation hash, input and configuration revisions, stable completion ID, and terminal Run state | Perform CAS after the finalizer. Artifact sealing, Run completion, business application, and delivery have separate receipts. |

Host waits use the open attempt's earliest Run, retry, attempt, repair, or
resource deadline. The attempt timeout starts at the saved reservation time.
At claim expiry the waiter reads the current claim. A renewal of the same
generation extends the wait. This applies to recovery proof preparation,
approval, debugger stops including Run entry, resumed input authorization,
compaction context reads, model request reconstruction, and adapter preparation.
An approval route may expire independently and advance to the next reviewer.

The store records dispatch before admitting the body. In the admission
transaction it samples the clock, checks the current claim and fixed limits,
then releases the body or closes the unreleased attempt. Tracked HTTP adapters
call `authorize_tracked` and await `ManagedSend::begin_body` before handing the
first required frame to the transport. The driver uses the same store gate
before invoking an untracked adapter. The one instant that decides is the time
the gate reads inside its transaction. Once the gate commits release, ordinary
response, settlement, and recovery rules apply. An attempt is unsent while the
body of its present send is not released, including a replay after proof that an
earlier send did not run. The end of a recovery proof is one of the fixed limits.

A worker can provide a shared `DispatchStop` through `Policy::dispatch_stop`.
A stop before body admission, also while the attempt waits on host code, closes
the attempt at zero usage. On a dropped worker's claim loss or handoff, the
store returns its reservation and dispatch slot together.

A close caused by the worker is marked in its usage
(`NonBillableReason::WorkerReleased`). Final are only refused permission or
approval, invalid request or input, cancel or a terminal Run, and the deadline,
retry, budget and recovery proof limits; every other failure before the body,
unknown ones included, is such a release (`Error::interrupts_dispatch`). A
temporary storage failure while polling for cancellation is polled again until
the last lease seen ends.

The next dispatch of a released attempt admits it again under the same number,
in the reservation transaction and under the present claim: reservation,
quantities, shared accounts and send permit are taken anew and the attempt is an
unsent intent. The admission overwrites the zero-usage record of the release.
Under Shrink a model attempt is sized again against what remains. An attempt
with a proven replay is the exception: it keeps its stored request, send count,
usage observations and recovery period, and is looked up again before it is
sent. Other first attempts get their whole recovery period again, and a caller
may then repeat its shorter one. The former owner is fenced by the claim
generation. An approval that the release closed or that expired with it is marked
superseded and requested again; a refused approval is never released.

Preparation that runs before a reservation, such as a recovery proof under a
fixed reservation, has no attempt to close; it also ends on a worker stop or a
lost claim.
Each release ends its drive. One attempt is admitted again at most
`MAX_RELEASES` (32) times; the next such close is final with `RELEASE_LIMIT`.

An adapter with priced usage receives `ToolContext::managed_send` and must
release its body through it before it sends. A billed or accepted result
without that release is recorded as ambiguous and keeps its reservation.

Resend after NotFound only with proof of nonexecution in the same scope and retention window. Reuse the request bytes, output cap, attempt, and reservation. After lookup, recheck ownership, cancellation, deadline, and authorization. Stale owner updates return OwnershipLost. The current owner reconciles late replies through lookup. Arbitrary external services have no exactly-once guarantee. For effects across Runs, the business owner verifies the effect key and digest and supplies idempotency separately from the runtime ledger.

Cancellation and deadline expiry block new sends. Lookup, recording, settlement, and cleanup continue independently. Unconfirmed stop, unknown charges, and residual disk remain pending even after the Run ends. Injected storage failures occur before the transaction applies and leave no partial updates. Tests that share a cloned MemoryStore simulate worker recreation within one process.

## Recovering an unknown model outcome

Use the saved result first. When an attempt has a retrievable provider response
ID, poll that response at intervals within the recovery deadline. Verify its
identity and usage before applying the result and settling the attempt. Pending
and transient retrieval failures keep the attempt and its reservation intact.
An authoritative proof that an attempt was unsent follows the existing
proven-unsent recovery contract.

If retrieval cannot resolve the outcome, the host may permit one additional
physical send for a model call without application side effects through
`Policy::allow_model_outcome_retry`, which defaults to false. A compaction
model call is eligible under the same policy. Use the same logical operation
and resume from its saved checkpoint. The additional send
requires a distinct attempt, a new reservation, available capacity, time
remaining, and a current uncancelled claim. Each account on the new reservation
with unknown usage must permit further spending through
`AccountPolicy::continue_with_unknown`. The original attempt retains its
reservation unless the replacement settles successfully and every account
on the original reservation opted in to [settlement at reservation](budget.md).

An outcome retry has a 120-second window measured from the first attempt,
capped by the absolute run deadline and the per-send timeout. This allows
for a 20-second first send, 60 seconds for lease takeover, a 20-second retry,
and 20 seconds for scheduling and persistence. A shorter run deadline leaves
less time for recovery. `RetryPolicy.max_elapsed` governs ordinary retries
authorized by a received failure.

Record the additional attempt and its send authorization durably so concurrent
resumes or a worker handoff cannot exceed the send limit. Fence result
application so the logical operation advances once. Late evidence for the
original attempt may settle its outstanding reservation without changing the
result already adopted for the logical operation.

Report a terminal outcome with the reason for stopping when the host has not
authorized another send, a budget or deadline prevents dispatch, cancellation
intervenes, or the additional send also has an unknown outcome. Keep unresolved
usage available for operator settlement after termination. When the additional
attempt cannot be reserved within the budget, report `BudgetReached`
(`budget_reached` in the service status) and keep the original attempt available
for usage lookup.

Pin the entire WorkspaceSnapshot as copy input. On collection, verify that the current snapshot and every expected file revision match, then commit writes and deletes together. Stale copies cannot overwrite saved data. [ExecutionBackend](execution.md) includes OS process backends and a FakeExecutionBackend for tests. Real isolation tests require a capable host. Artifact finalization verifies the current manifest and hash, persisted evidence, and required validator versions in the namespace transaction. DataFinalizer saves completion before RunStore.finalize commits the terminal Run separately. The stable ID supports lookup. Business application requires its own receipt.

## Validation failure and repair

Failed validation returns a receipt with `passed=false` and structured diagnostics. `Validator::repairable` uses severity and code to apply business policy. Authorization denial, storage failure, and mismatches in receipt hash or basis, configuration, or validator revision are errors. The driver verifies the receipt before classifying any candidate, including the final candidate.

If repair is allowed, one checkpoint CAS saves the candidate, failing receipt, start time, repair count, next protocol state, and diagnostics for the next model input. The driver returns a machine-readable wait and releases the execution slot. The host resumes by polling. Checkpoint failure prevents another model call. A restarted worker uses the operation key for the same repair number and reconciles previous sends through normal lookup. Each repaired candidate is validated with fresh evidence.

The host supplies RepairPolicy count and elapsed-time limits. Both default to None. The independent no-progress limit defaults to Some(3) and can be disabled with None or set to Some(N). The checkpoint pins the entire policy and rejects replacement on resume. Run budget, deadline, cancellation, ownership, and authorization always apply. Check elapsed time at the next poll and include it in the repair model timeout. If repair is impossible or its limit is reached, save the latest candidate and receipt in last_validation and fail with a reason. Budget and Run deadlines use their established terminal outcomes. Additional model calls use normal dispatch reservations even if the account allows free finalization. Storage and evidence errors are returned to the host.

On reservation denial with Wait, save state and return from drive. Release database transactions, locks, and execution slots while waiting. The host polls before the deadline, repeating authorization and all ancestor reservations. Shrink reserves only an output allowance that satisfies the larger of the provider’s min_max_output_tokens and the host’s min_output_budget_tokens.
