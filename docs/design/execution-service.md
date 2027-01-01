# Execution service

The execution service combines durable admission with a PostgreSQL-backed worker. The host supplies policy and execution adapters. The deployment manages worker processes. See the [requirement catalog](../requirements/catalog.json) for the `execution_service` clauses on existing requirement IDs.

## Service boundary

Hosts decide submission order, freeze the execution specification and supply authenticated tenant, principal, request source and authorized references. The service durably accepts and schedules that work. Hosts consume a candidate result and own any application-level decision or publication. Embedding the runtime remains supported.

A2A is the public agent-to-agent interface. Map overlapping task operations to A2A at that boundary. The internal API covers durable admission, lifecycle inspection, cancellation and result retrieval for hosts that need the fixed specification, idempotency scope and settlement contract. ACP serves editor interactions, MCP serves tool and resource integration, and DAP serves development debugging. Use the approved [standard protocol design](standard-protocols.md) and the Codex CLI source as a reference for adapter placement, authorization, sandboxing, sessions, interruption and streaming. Public protocol adapter delivery follows its own rollout.

## Protocol Buffers contract

The [execution.proto](../../crates/runtrell-service/proto/execution.proto) file defines both transports. The host mounts the tonic service and axum router from the same `Service` and supplies a trusted `Policy` for authentication, input resolution, per-operation authorization and authorized artifact projection. A submission creates a root Run. The runtime continues to own child admission.

| RPC | HTTP binding |
| --- | --- |
| Submit | `POST /v1/runs` |
| GetStatus | `GET /v1/runs/{runId}` |
| Cancel | `POST /v1/runs/{runId}:cancel` |
| GetResult | `GET /v1/runs/{runId}/result` |
| Watch | `GET /v1/runs/{runId}/events` with SSE |

Tonic and axum invoke the same authorized handlers. HTTP bodies and SSE event data use ProtoJSON, including enum names and quoted uint64 values. Path IDs bind the same RunRef as gRPC. SSE event IDs carry the decimal sequence. The SSE resume header and gRPC cursor resume strictly after the same sequence. Authorized readers see the same committed status events in order. If the cursor is outside retention, signal a cursor error and recover by reading canonical status. Polling status and result is sufficient for reliable result consumption. A stream disconnect leaves the Run untouched.

Authenticate every call and authorize the particular Run and output references. Submit carries a required `specification` message with `mediaType` and `body`. The media type is a lowercase ASCII type/subtype without parameters, at most 127 bytes total. Each name starts with a lowercase letter or digit and uses letters, digits or `!#$&^_.+-`. The host decides which types it supports. The opaque body must contain 1 through 1,048,576 bytes. ProtoJSON represents the body bytes as base64. gRPC carries them directly. Before invoking `Policy::resolve`, the service computes the lowercase hexadecimal SHA-256 of the media type bytes, one zero byte, and the exact body bytes, in that order. The required `specificationDigest` must match. Rust callers can compute it with `runtrell_service::specification_digest`. The service passes the verified specification and the validated wire idempotency key to host policy on every submission, including retries. Policy checks the key and referenced resources and derives a root `RunSpec` and input revision from the fixed specification. The service stores the resolved `RunSpec.request_key` unchanged. The admission receipt is scoped to the authenticated tenant, principal, request source and wire idempotency key. Different scoped keys may admit independent Runs with the same runtime request key. Service-admitted roots are excluded from embedded request lookup and A2A task lookup, even when a key uses the A2A prefix. Commit the key, canonical spec digest, Run ID and queue record together before acknowledging. Resolve matching retries before queue capacity checks. Concurrent retries converge on one ID. Reply with the original ID for identical retries even after terminal completion, within the published retention window. Publish retention sufficient for the supported retry window.

| Outcome | gRPC | HTTP |
| --- | --- | --- |
| Durable acceptance or identical replay | OK | 202 |
| Invalid request | INVALID_ARGUMENT | 400 |
| Missing authentication | UNAUTHENTICATED | 401 |
| Access denied | PERMISSION_DENIED | 403 |
| Authorized lookup has no Run | NOT_FOUND | 404 |
| Key reused with different digest | ALREADY_EXISTS | 409 |
| Result pending or cursor expired | FAILED_PRECONDITION | 409 |
| Queue full | RESOURCE_EXHAUSTED | 429 |
| Store temporarily unavailable | UNAVAILABLE | 503 |
| Permanent storage failure | INTERNAL | 500 |

The database records service admission and its idempotency receipt in the
same transaction. Cancellation checks the tenant, Run ID, principal and
request source against that receipt and derives cleanup from locked work
records. See the [PostgreSQL role matrix](postgres.md#execution-service-database-roles)
for the admission, worker and payload executor privileges.

Use stable reason codes and equivalent retry hints in both transports. Protect identifier existence at the authorization boundary. Terminal results return a stable completion ID, input and configuration versions, a reason where applicable and authorized fixed artifact references. Serialize cancellation and success in storage. When cancellation wins, close new external dispatch and preserve pending reconciliation, stop, cleanup and accounting. If success already committed, return the existing outcome.

An authorized `GetStatus` for a succeeded Run returns the persisted
`RunStatus.completion_id` (Protobuf field 11, `completionId` in HTTP JSON).
The sealed result and settlement records use the same ID. Match records
using all three values: tenant, Run ID, and completion ID. Status can return
the ID even when the result body or an artifact is unavailable. Other
phases omit the field in JSON. Watch projects terminal events from the
current stored Run, including its completion ID while the Run is succeeded.
After erasure, replay of a terminal sequence reflects the erased Run.

### Admission storage and delivery

Provision an empty PostgreSQL schema with `runtrell_service::Store::initialize` before serving traffic. The adapter calls the PostgreSQL `admit_run` function with the authenticated request source and current Unix milliseconds. The function checks the scoped receipt for a replay. For a new Run the database validates the requested and effective specifications against the runtime types before storing either one. Integer fields require a JSON integer in the field’s range. The Run, its queue permit and service registration, the scoped admission receipt and the first event commit together. The runtime principal is preserved for authorization and capacity. Workers select registered Runs from `service_runs` and release the existing `queue_entries` permit when claiming work. Admission of a service root Run counts unfinished service Runs, including registered children, active Runs and terminal Runs with pending recovery, against the global, tenant, and tenant-principal limits in the same transaction. Configure the principal limit with `Capacity.service_principal_queue` (default 8, compared with the default tenant limit of 16). The principal limit applies across all authenticated request sources in the tenant. Set it below the tenant limit to leave room for roots from other principals under root-only load. Child admission uses the ChildRun permit and ordinary queue limits. It can proceed when a service root would be refused, and its registration increases occupancy against later root submissions. A zero service principal queue limit disables service root admission. The service scheduler observes the durable terminal settlement retry time when selecting work. It skips a Run with an unreadable stored specification and continues selecting other Runs. A canceled Run with an eligible transcript purge remains selectable after reconciliation has finished and its last worker has released the Run slot.

Keep an admission receipt for the lifetime of its Run. If the host deletes a Run, its receipt and events are deleted with it. The receipt retains the verified digest (64 ASCII bytes). The service persists the derived runtime specification and input revision, and discards the opaque submission bytes after admission. Clients must resend the same media type and bytes during the published retry window. Provision a fresh service schema when upgrading from reference-based admission because older digests have different semantics. Database triggers maintain the admission event journal. Configure the service login using the [admission database privileges](postgres.md#admission-grants). Current status changes and journal events commit together. The journal retains the last 256 changes per Run. A stream reads up to 64 committed changes per batch and polls every 250 ms when there are no changes. After a cursor error the latest sequence in canonical status gives a new baseline. A long-lived stream stays available for cleanup and settlement after terminal execution. The server reauthorizes each batch. An in-stream failure ends gRPC with trailers or ends SSE after an `error` event.

The gRPC binary trailer `runtrell-error-bin` carries the encoded `ErrorDetail` message, and HTTP errors and SSE error event data carry the same message as ProtoJSON. HTTP also emits `Retry-After` when the detail includes a delay. Full queues, pending results and transient storage failures use a one-second retry hint. Transient storage failures use the `store_unavailable` reason. Permanent storage failures use `storage_failure` and omit the retry hint. Storage byte limits use `storage_byte_limit` without a retry hint (HTTP 507 or gRPC `RESOURCE_EXHAUSTED`). A Run ended by a storage byte limit reports the same reason with failed status. Requests accept nonblank identifiers up to 512 UTF-8 bytes each. The HTTP JSON body and decoded gRPC message each have a 2 MiB transport envelope limit. On result lookup, the host resolves versioned artifact references through its authorized storage path using the authenticated caller and public Run status. The result query returns the public projection and reads the configuration revision from the effective specification. It returns pending for an owned Run with a nonterminal or erased result and not found if the Run was deleted or the caller does not own it. Unsuccessful terminal Runs with no runtime completion ID use their stable Run ID. After the host resolves artifact references, the service reads the result again. Erasure returns pending and deletion returns not found. A changed completion ID, configuration revision or phase fails the lookup. The result includes current stop, cleanup and settlement progress alongside the fixed completion fields.

## Worker, storage and deployment

Reserve a local execution slot before selecting eligible work. Use shared PostgreSQL to atomically select, update the durable queue, reserve shared Run capacity and grant a generation-bearing lease. Worker processes coordinate through storage. Any later direct worker communication uses gRPC if the need is established. Save waiting reason and next eligibility time together with release of returnable capacity. Service tenant and authenticated request-source queues in rotation, use FIFO within equal priority, and cap occupancy per source and principal as applicable. Skip temporarily ineligible work. Preserve parent budget, deadline and child-wait slot release.

Bound Run, model, tool, Sandbox, blocking and memory-intensive stages and database pools. Keep capacity for lease renewal, cancellation and recovery during saturation. Hold resource permits until actual work ends and release DB connections during external waits. The host assigns an opaque provider quota group for each operation that consumes a shared provider quota, including model calls, compaction and tools that call an image provider. Configure the concurrent limits in `Capacity.provider_quota`. Use the same group across operation kinds, Runs, tenants and workers that share that quota. Every store connection to a schema must use the same capacity configuration. A supplied group without a positive limit has no available slots. Operations with no assigned group consume only their normal operation capacity. Assign the group through runtime policy or on a host-owned dispatch request. Keep credential routing consistent with the group recorded on the operation during retries and recovery. A durably recorded completed provider send releases its concurrency permits. Unknown usage retains its budget reservation. Sandbox and ChildRun lifetime permits follow their resource completion and cleanup contracts. Never use a secret as a group identifier. Reserve hierarchical budget and record stable operation intent before dispatch. Follow [execution boundary](execution-boundary.md) for ambiguous outcomes.

Set `WorkerLimits.runs` to the number of claimed Runs that one worker can
drive concurrently, `WorkerLimits.memory_stages` to the number of synchronous
memory-heavy callbacks, and `WorkerLimits.memory_budget_bytes` to the total
byte weight available for explicit reservations. Before reading large inputs,
call `resources.reserve_memory(weight).await` using trusted size metadata and
account for temporary decoded data and output in that weight. A request above
the full budget returns `MemoryRequestTooLarge` immediately. Retain the
reservation through async input reads and while consuming prepared output. Use
`reservation.run_blocking(move || prepare_state(input)).await` for synchronous
work. The reservation is returned with the result. The callback holds it until it exits, including
when the handler is cancelled. Use `with_memory_stage` for count-only phases.
Account for one additional PostgreSQL
listener connection per worker. Set the worker's Run slots for I/O-bound
concurrency and size the PostgreSQL control and handler pools independently. For higher shared concurrency, set
the applicable `Capacity.global`, `tenant`, `run`, and `provider_quota`
limits along with the queue, service source and service principal limits;
see the `Capacity` Rust API for default values.

Bind access to authenticated session context and immutable revisions. Scope credentials and caches to authorized use and resolve secrets at execution time. Trusted agents and tools use logical isolation. Arbitrary code requires an enforced Sandbox and target-environment acceptance. Select a dedicated execution environment only for a workload that requires a dedicated session boundary.

The worker rescans when it receives a local wake or a PostgreSQL
permit-release notification. The database releases matching capacity in the
same transaction that publishes the notification. A Run parked on capacity
becomes eligible only when its required scopes have room, or it needs
cancellation or deadline handling. Return to the worker after the runtime
persists its capacity wait. A host that drives operations directly can return
a `WorkerYield` with reason `capacity` after an operation returns
`Backpressure`. A periodic rescan covers listener startup, missed
notifications and other durable changes. Use a bounded rescan
interval appropriate to the deployment's recovery latency. Deployment
integration owns startup from zero, replica counts and enforced CPU and
memory limits. Support a bounded drain and ordinary process shutdown. Stop claiming on notification, persist checkpoint and shared workspace revision at a safe boundary, then release ownership and available capacity. If the process dies before handoff, recover after lease expiry. Include pending reconciliation or cleanup in recoverable work.

On takeover reload the durable state, reauthorize, and reconcile any operation with an uncertain effect. Retry only when safe under the external idempotency contract or when evidence proves it was unapplied. Reject old generations on checkpoint, publication and completion. If blob storage is separate, stage by generation and expose only the revision referenced by a fenced manifest commit. Keep final results immutable and settle usage at most once.

The observability contract calls for eligible depth and oldest wait, reason-specific waiting, admission rejection, active Runs, local/shared saturation, DB pool use and wait, quota wait, takeovers, uncertain operations and pending cleanup or settlement. The store currently reports eligible depth and oldest wait, delayed and operator waiting, active leases, Run slots, pool size and idle connections, takeovers, uncertain operations and pending recovery. Deployments supply CPU, memory and wake metrics. Use bounded metric labels and correlate individual Runs in logs. Compare one and two workers under the same load when worker slots are saturated and shared DB and provider capacity remain available.

## Acceptance tests

Exercise the tests with independent stores and processes on disposable PostgreSQL and use OCI containers for process loss and shared recovery. Use deterministic fake model and tool integrations and assert durable records, external call counts, completion and settlement IDs.

| Test | Expected behavior |
| --- | --- |
| ES-01 Concurrent claim | Two workers race for one Run. One obtains ownership and capacity. Failure during claim leaves every accepted Run recoverable. One worker can advance multiple independent Runs to model calls concurrently. |
| ES-02 Shutdown and handoff | Stop immediately after acquisition. No new claim after stop. A clean handoff resumes shared state promptly. A kill before release recovers after lease expiry from a different container with an empty local workspace. |
| ES-03 Lost admission response | Drop response after commit, restart API and retry through either transport with the queue full. Same Run ID, one queue entry. A changed verified body or media type conflicts. Both transports reject missing, mismatched and oversized specifications. Both transports expose the wire key to host policy and the worker receives the unchanged runtime request key. |
| ES-04 Fairness and resource limits | With sustained traffic from one source, eligible work from other tenants and sources progresses. Check FIFO within a lane, shared principal limits, cross-kind provider quota across independent connections, DB and memory bounds and parent/child progress. |
| ES-05 Full queue | Concurrent new submissions respect capacity. Rejection returns equivalent backpressure and creates no Run. Capacity becomes available after progress. |
| ES-06 Stale generation and uncertain effects | Take over mid-execution. Reject previous generation writes and delayed finalization. Restore intermediate files and artifacts. Simulate effect applied with lost response and prove no duplicate effect, publication or settlement. |
| ES-07 Cancellation race | Race cancellation with claim, external dispatch and success. A single durable outcome wins, repeat cancellation is stable, and outstanding reconciliation continues. |
| ES-08 Dual transport | Run one shared fixture suite through both interfaces. Compare typed success/error reasons, auth, retry hints, result references and ordered events. Inject transient and permanent storage failures and compare their statuses and retry hints. Resume SSE and gRPC at the same cursor and compare delivery, including expired cursors. |
| ES-09 Isolation | Check cross-tenant, same-tenant different principal and distinct-source cases for inputs, workspace, artifacts, budgets, credentials and caches. Confirm revocation on resume. Enable arbitrary code only after backend isolation and recovery pass on the target environment. |
| ES-10 Wake and scaling | Drop and duplicate wake, start at zero, interrupt storage, and recover by rescan without duplicate execution. Record depth, wait, CPU, memory, pools and saturation. With worker slots limiting, measure improved completion rate and queue age on two workers. |
