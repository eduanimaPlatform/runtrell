# Shared reservations and concurrency

Configure global, tenant, and Run limits for each operation kind through
`Capacity`. Starting work and work awaiting confirmed stop occupy slots. A
process-local semaphore can limit a worker's own work. Shared capacity is
enforced by the store across workers and processes.

Each dispatch reserves against the Run account, the shared accounts selected
by the host, and all their ancestors in one transaction. Settlement uses the
same stored set of distinct accounts. Unknown reservations remain until
reconciliation or settlement. The host supplies the reservation-denial policy
and the account's enabled axes, warnings, unknown-usage continuation, and
post-budget finalization policies. See [budget policy](budget.md).

With a reservation held, host waits share the attempt's deadline and
cancellation guard. The guard reads the current lease when a claim deadline
arrives. The store atomically admits the body or closes the unreleased attempt
at zero usage and returns its reservation and dispatch slot. Once the body is
admitted, its accounting follows the external result and recovery path.

`ModelLimits` holds context and output limits, `min_max_output_tokens`, and a price snapshot. Only Shrink reduces the output cap to fit the remaining budget. It respects both the host’s `min_output_budget_tokens` and the provider’s minimum accepted output cap. The minimums apply to the cap and give no guarantee about actual output length. Other policies deny requests whose full cap cannot be reserved. Costs use integer arithmetic and prices come from the snapshot. The store records each crossed warning threshold and its SystemNote in one transaction. When a charge crosses multiple thresholds, it reports the highest and does not redeliver it on resume or in another Run.

The queue stores global and tenant limits, the waiting deadline, and `SchedulingPolicy(priority, weight)`. Tenant rotation takes precedence, then higher priority within a tenant. After a consecutive priority streak of the configured positive finite weight, the scheduler selects the oldest lower-priority request to prevent starvation. Equal priorities use FIFO. Priority is explicit and independent of business strings such as purpose. Memory and PostgreSQL share `queue_index` and persist rotation and streak state. An expired entry is removed with QueueTimeout, and cancellation also removes an entry. When no slot is available, callers receive a machine-readable Waiting result before any I/O. Lease expiry alone cannot confirm an external stop. Reconcile before reassigning the slot.

Retry policy sets the maximum attempts, backoff, and cumulative wait, subject to provider rate limits. Run turns, tool calls, and host deadlines have no default limit. Async jobs return Pending and release the worker. Use a compatible `ExecutionBackend` for native tools that require strict CPU, RAM, or stop guarantees.
Follow the [provider retry contract](providers.md#explicit-transient-http-failures)
for explicitly transient Model failures. An ambiguous result requires outcome
recovery before any replay. Recording the completed send frees concurrency
permits, while unknown usage keeps the attempt's cost reserved.

For scheduling after a lost model response, see
[unknown outcome recovery](execution-boundary.md#recovering-an-unknown-model-outcome).

## Reference adapters

The MemoryStore mutex protects short transactions and is released before awaiting a model or tool. Independent Runs can perform I/O concurrently. Database adapters use a consistent lock order for account ancestors, CAS for Runs and operations, and unique constraints for shared slots. Test those guarantees across processes.

Check the finite queue capacity at admission. The scheduler orders work by
tenant rotation and priority. Workers claim a selected Run, and a recovery
worker can also claim a known Run directly. Acquire operation capacity with
the durable intent. Work still executing externally holds its permit through
completion or confirmed stop. A ChildRun holds its lifetime slot until it
reaches a confirmed terminal state.

Hosts use UTC Unix milliseconds for clock readings and deadlines, and milliseconds for timeouts, leases, backoff, retry delays, and retention. See [time and duration units](api.md#time-and-duration-units). Test clocks start at zero. Renewing a lease, looking up a job, and waiting to retry leave the root Run deadline and shared budget in place. `Clock::wait_until` can end an I/O wait. An external stop requires its own receipt. [ExecutionBackend](execution.md) reports capabilities and rejects unsupported strict CPU, RAM, and stop requirements.

File tools run sequentially within a Run by default. The descriptor’s conflict scope is the namespace, and the operation scope pins the full descriptor digest. Recovery also checks implementation version, account, schema, and authorization scope. Namespace and file revision CAS reject conflicting edits. Memory holds the map lock only for namespace lookup. The local root gate covers opening the namespace directory. Data I/O holds only the namespace lock.


## Asynchronous I/O

Futures from ControlStore, WorkspaceStore, ArtifactStore, ContextStore, Tool, and ModelPort are Send, including after RegisteredTool erases the type. Runtime sends Arc-owned validators and finalizers to `spawn_blocking` so synchronous EvidenceStore I/O leaves Tokio workers available. ValidationTool uses the same boundary. DataStore uses a synchronous NamespaceBackend and offloads CAS and reads on the async path to the blocking pool. Native async adapters implement the storage traits directly. Hosts provide their own blocking boundary for direct synchronous calls or network I/O in callbacks such as Policy, Observer, and `input_upper_bound`.

`heterogeneous_runs_yield_during_async_storage_and_sync_evidence_io` starts six Runs on a multi-threaded Tokio runtime with one worker. It combines synchronous computation, asynchronous jobs, standard file tools, and a fake WorkspaceStore that awaits a barrier and a timer. The test checks that heartbeats progress during synchronous validator and finalizer delays. It measures bounded progress.

Waiting on a child through `Runtime::join_child` or drive uses the standard Waiting state and releases the parent’s execution slot in the same transaction. A worker can use that slot to run the queued child. One Run, Model, Tool, and ChildRun slot each and one queue entry are sufficient. The child’s lifetime slot stays held until terminal state, settlement, and stop and cleanup confirmation. Resume the parent with the current claim. Admission rejects a child that shares a Session with an ancestor as Invalid, preventing a cycle between Session ordering and the parent’s join.
