# State and persistence

Updates check the tenant, ID, owner generation, and lease expiry. Terminal Runs can still reconcile existing operations, settle charges, and reclaim resources. The in-memory adapter verifies consistency within one shared instance. Process failure durability requires persistent storage.

| Entity | Transitions | Persisted fields and conditions |
|---|---|---|
| Run | Queued → Running → Waiting / Finalizing → Succeeded / Failed / Cancelled / DeadlineReached / BudgetReached / OutcomeUnknown | Pinned RunSpec, schema, revision, checkpoint, output, reason, and completion ID. Waiting covers slots, jobs, or retries. Success follows saving the Finalizer receipt. |
| Session | Admit input → assign sequence → update context by CAS | Tenant and Session ID, input order, and context revision. Each input is a separate Run. Reject duplicate commits against the same expected revision. |
| Ownership | Unowned → leased (generation + 1) → lease expiry or new generation | Worker, generation, and lease_until. Reread authoritative state after acquisition and recheck before resending after lookup. |
| Operation | Intent → Sent → Applied / Accepted / Failed / Unknown | Stable ID, request digest and body, descriptor version and account, reservation, attempt, external ID, owner generation, and result. Accepted may still be awaiting application. |
| Attempt | prepared → sent → settled / unknown / proven-not-sent | Attempt number, send time, scope and retention, original request, and reservation ID. Retries inherit the Run deadline and account. Unknown outcomes require evidence before replay. |
| Reservation | reserved → unknown / settled | All account ancestors, reserved tokens and cost, actual usage category, and price snapshot. Unknown retains the reservation and can block new charges and finalization. |
| Usage | unmeasured → measured | Input, output, cached and reasoning tokens, model, and integer cost. Cached and reasoning tokens are subsets and are counted once. SVG author usage stores original JSON, model, counters, and prices in svg_usage. Unknown cost retains the reservation. Duplicate settlement requires identical values. |
| Checkpoint | Validate schema → commit revision CAS | Internal decision state, public history, operation cursor, goals, constraints, basis, and outstanding operations. Reject stale compaction results. |
| Cancellation | none → requested | Requester, reason, and time. Block new business I/O and continue existing reconciliation. |
| Stop | not_required / pending → confirmed / unknown | External job, resource generation, and stop evidence. Dropping a future cannot confirm a stop. |
| Cleanup | not_required / pending → reclaimed / unknown | Per-resource IDs, reservations, attempts, and confirmation times. A deadline alone cannot confirm reclamation. |
| Settlement | pending → settled / unknown | Outstanding operations, independent of stop and cleanup. |
| Delivery | none → accepted → confirmed / superseded / unknown | Business effect key, request digest, owner receipt, and target revision. Acceptance alone cannot establish successful application. |

Cancellation and finalization compete at the same store serialization point. If finalization wins, cancellation returns Closed. If cancellation wins, finalization is rejected. Reconcile late results against their existing operations without changing a cancelled Run to success. Parent cancellation, deadline, or budget termination propagates to descendants. A phased parent ending without success also closes new descendant work. Atomic admit_child fences the parent claim and checks shared budget and deadline in the transaction that creates the child. The child cannot expand the parent’s limits. Admission pins the child Run ID and records Accepted with send_count zero. A nonterminal child keeps the parent operation unsettled. Once the child is terminal, its costs are settled, and stop and cleanup are confirmed, settle admission as Applied and release the ChildRun slot once. Failed, cancelled, and unknown child outcomes remain visible. The parent operation stores the submitted spec digest and can return the same child RunHandle after settlement. A phased parent admits and joins within its open phase. An unphased parent can look up an existing admission and join after cancellation or absolute deadline using the current claim and Policy. Reconcile continues settlement after cancellation or expiry. Waiting atomically releases the parent’s execution slot and retains the child lifetime slot and outstanding paid reservations.

## Update conditions

A Claim’s lease reflects acquisition time. Updates verify worker, generation, and the current lease in the store. Renew extends a live lease of the same generation without changing the Run revision, so a heartbeat between a check and a checkpoint does not conflict with the checkpoint CAS. The returned Claim and reread lease_until show the renewal. Checkpoint persistence increments the revision and rejects stale writes. Reacquisition always increments the generation. The operation stores send count and replay proof generation so a new owner must repeat lookup before sending even if the previous worker stopped just after storing NotFound evidence.

New Session work waits while an earlier Run remains nonterminal. Finalization advances the context revision. A later Run based on the old revision ends with CONTEXT_STALE. Submit a new Run with the current context. Terminal Runs and pinned context bases remain fixed.

See [chat host responsibilities and public example](chat-host.md) for conversation bodies,
resource lifetime after a reply Run, and resumption with new input in another process.

Save unmeasured replies in unsettled_result and usage_observations. The operation outcome and settlement remain Unknown. A candidate alone cannot establish zero cost. Settle the original reservation only with a complete result recorded under a valid fence or complete usage from lookup. See [PostgreSQL](postgres.md) for recovery from saved observations and duplicate release after settlement.

A trusted Finalizer verifies saved results, and the store commits the terminal state atomically. For an external artifact seal or owner finalization, first save the Finalizing intent and perform an operation with lookup by the original ID. The Finalizing state alone provides no evidence of an artifact seal.

Data schema 4 is defined in [Workspace](workspace.md) and `data.rs`. Namespace
commits include workspace and artifact revisions, file hashes, immutable body
references, grants, validation evidence, completion IDs and context revision
and high-water marks. A staged artifact can be recovered by its owner until
expiry. A saved artifact becomes visible through the committed artifact
reference. The local backend uses file locks and rename/fsync. The memory
backend uses namespace locks. Saved artifacts and Run completion have separate
publication boundaries.

## Execution ledger

An ExecutionRecord’s owning Run and operation and pinned ExecutionRequest are immutable after insert. The request includes the Workspace snapshot, actual bytes, and runtime. Revision CAS records cancellation, latest observations, and conditions and confirmations for each resource. Memory and PostgreSQL share the advance checks and reject rollback of cancellation, known receipts, or execution state, and changes or omissions in resource conditions.

A stop receipt releases CPU, memory, and PIDs. Disk and volume each require deletion receipts, and external costs require a cost receipt. Destroyed alone leaves volumes and unknown costs reserved. pending() returns unreclaimed rows, which a fresh PostgreSQL store can rediscover. Ledger durability and survival of the backend registry are independent. ProcessBackend quarantines unidentifiable resources as Unknown. See [execution](execution.md) and [PostgreSQL](postgres.md).
