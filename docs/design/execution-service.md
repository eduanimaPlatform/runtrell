# Execution service

Stage 0 contract and acceptance criteria. Implementation and runtime acceptance are pending. See the [requirement catalog](../requirements/catalog.json) for the `execution_service` clauses on existing requirement IDs.

## Service boundary

Hosts decide submission order, freeze the execution specification and supply authenticated tenant, principal, request source and authorized references. The service durably accepts and schedules that work. Hosts consume a candidate result and own any application-level decision or publication. Embedding the runtime remains supported.

A2A is the public agent-to-agent interface. Map overlapping task operations to A2A at that boundary. The internal API covers durable admission, lifecycle inspection, cancellation and result retrieval for hosts that need the fixed specification, idempotency scope and settlement contract. ACP serves editor interactions, MCP serves tool and resource integration, and DAP serves development debugging. Use the approved [standard protocol design](standard-protocols.md) and the Codex CLI source as a reference for adapter placement, authorization, sandboxing, sessions, interruption and streaming. Public protocol adapter delivery follows its own rollout.

## Draft Protocol Buffers contract

```proto
syntax = "proto3";
package runtrell.execution.v1;
import "google/protobuf/duration.proto";

service ExecutionService {
  rpc Submit(SubmitRequest) returns (RunRef);
  rpc GetStatus(RunRef) returns (RunStatus);
  rpc Cancel(RunRef) returns (RunStatus);
  rpc GetResult(RunRef) returns (RunResult);
  rpc Watch(WatchRequest) returns (stream RunEvent);
}

message SubmitRequest {
  string idempotency_key = 1;
  string specification_ref = 2;
  string specification_digest = 3;
}
message RunRef { string run_id = 1; }
enum Phase {
  PHASE_UNSPECIFIED = 0;
  QUEUED = 1;
  RUNNING = 2;
  WAITING = 3;
  SUCCEEDED = 4;
  FAILED = 5;
  CANCELED = 6;
}
enum ProcessState {
  PROCESS_STATE_UNSPECIFIED = 0;
  NOT_REQUIRED = 1;
  PENDING = 2;
  COMPLETE = 3;
}
message RunStatus {
  string run_id = 1;
  Phase phase = 2;
  string reason = 3;
  google.protobuf.Duration retry_after = 4;
  bool cancellation_requested = 5;
  ProcessState stop = 6;
  ProcessState cleanup = 7;
  ProcessState settlement = 8;
}
message ArtifactRef {
  string artifact_id = 1;
  string revision = 2;
  string digest = 3;
}
message RunResult {
  string completion_id = 1;
  string specification_digest = 2;
  string input_revision = 3;
  string configuration_revision = 4;
  repeated ArtifactRef artifacts = 5;
  RunStatus terminal_status = 6;
}
message WatchRequest {
  string run_id = 1;
  uint64 after_sequence = 2;
}
message RunEvent {
  uint64 sequence = 1;
  RunStatus status = 2;
}
```

| RPC | HTTP binding |
| --- | --- |
| Submit | `POST /v1/runs` |
| GetStatus | `GET /v1/runs/{runId}` |
| Cancel | `POST /v1/runs/{runId}:cancel` |
| GetResult | `GET /v1/runs/{runId}/result` |
| Watch | `GET /v1/runs/{runId}/events` with SSE |

Tonic and axum invoke the same authorized handlers. HTTP bodies and SSE event data use ProtoJSON, including enum names and quoted uint64 values. Path IDs bind the same RunRef as gRPC. SSE event IDs carry the decimal sequence. The SSE resume header and gRPC cursor resume strictly after the same sequence. Authorized readers see the same committed status events in order. If the cursor is outside retention, signal a cursor error and recover by reading canonical status. Polling status and result is sufficient for reliable result consumption. A stream disconnect leaves the Run untouched.

Authenticate every call and authorize the particular Run and output references. Submit validates and resolves the immutable spec and scopes the key to authenticated request source, tenant and principal. Commit the key, canonical spec digest, Run ID and queue record together before acknowledging. Resolve matching retries before queue capacity checks. Concurrent retries converge on one ID. Reply with the original ID for identical retries even after terminal completion, within the published retention window. Publish retention sufficient for the supported retry window.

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

Use stable reason codes and equivalent retry hints in both transports. Protect identifier existence at the authorization boundary. Terminal results return a stable completion ID, input and configuration versions, a reason where applicable and authorized fixed artifact references. Serialize cancellation and success in storage. When cancellation wins, close new external dispatch and preserve pending reconciliation, stop, cleanup and accounting. If success already committed, return the existing outcome.

## Worker, storage and deployment

Reserve a local execution slot before selecting eligible work. Use shared PostgreSQL to atomically select, update the durable queue, reserve shared Run capacity and grant a generation-bearing lease. Worker processes coordinate through storage. Any later direct worker communication uses gRPC if the need is established. Save waiting reason and next eligibility time together with release of returnable capacity. Service tenant and authenticated request-source queues in rotation, use FIFO within equal priority, and cap occupancy per source and principal as applicable. Skip temporarily ineligible work. Preserve parent budget, deadline and child-wait slot release.

Bound Run, model, tool, Sandbox, blocking and memory-intensive stages and database pools. Keep capacity for lease renewal, cancellation and recovery during saturation. Hold resource permits until actual work ends and release DB connections during external waits. Share provider admission across workers according to the actual credential and quota boundary. Reserve hierarchical budget and record stable operation intent before dispatch. Follow [execution boundary](execution-boundary.md) for ambiguous outcomes.

Bind access to authenticated session context and immutable revisions. Scope credentials and caches to authorized use and resolve secrets at execution time. Trusted agents and tools use logical isolation. Arbitrary code requires an enforced Sandbox and target-environment acceptance. Select a dedicated execution environment only for a workload that requires a dedicated session boundary.

Consume wake as a signal to scan storage. Persist wake demand with admission and when eligible work remains, including future eligibility. The deployment delivers wake, periodically rescans for missed wake or expired ownership, supplies stop signals and controls replicas and enforced CPU/memory limits. Support a bounded drain and ordinary process shutdown. Stop claiming on notification, persist checkpoint and shared workspace revision at a safe boundary, then release ownership and available capacity. If the process dies before handoff, recover after lease expiry. Include pending reconciliation or cleanup in recoverable work.

On takeover reload the durable state, reauthorize, and reconcile any operation with an uncertain effect. Retry only when safe under the external idempotency contract or when evidence proves it was unapplied. Reject old generations on checkpoint, publication and completion. If blob storage is separate, stage by generation and expose only the revision referenced by a fenced manifest commit. Keep final results immutable and settle usage at most once.

Expose eligible depth and oldest wait, reason-specific waiting, admission rejection, active Runs, local/shared saturation, DB pool use and wait, quota wait, takeovers, uncertain operations and pending cleanup or settlement. Deployments supply CPU, memory and wake metrics. Use bounded metric labels and correlate individual Runs in logs. Compare one and two workers under the same load when worker slots are saturated and shared DB and provider capacity remain available.

## Acceptance tests

Exercise the tests with independent stores and processes on disposable PostgreSQL and use OCI containers for process loss and shared recovery. Use deterministic fake model and tool integrations and assert durable records, external call counts, completion and settlement IDs.

| Test | Expected behavior |
| --- | --- |
| ES-01 Concurrent claim | Two workers race for one Run. One obtains ownership and capacity. Failure during claim leaves every accepted Run recoverable. One worker can advance multiple independent Runs to model calls concurrently. |
| ES-02 Shutdown and handoff | Stop immediately after acquisition. No new claim after stop. A clean handoff resumes shared state promptly. A kill before release recovers after lease expiry from a different container with an empty local workspace. |
| ES-03 Lost admission response | Drop response after commit, restart API and retry through either transport with the queue full. Same Run ID, one queue entry. A changed spec conflicts. |
| ES-04 Fairness and resource limits | With sustained traffic from one source, eligible work from other tenants and sources progresses. Check FIFO within a lane, shared principal/provider limits, DB and memory bounds and parent/child progress. |
| ES-05 Full queue | Concurrent new submissions respect capacity. Rejection returns equivalent backpressure and creates no Run. Capacity becomes available after progress. |
| ES-06 Stale generation and uncertain effects | Take over mid-execution. Reject previous generation writes and delayed finalization. Restore intermediate files and artifacts. Simulate effect applied with lost response and prove no duplicate effect, publication or settlement. |
| ES-07 Cancellation race | Race cancellation with claim, external dispatch and success. A single durable outcome wins, repeat cancellation is stable, and outstanding reconciliation continues. |
| ES-08 Dual transport | Run one shared fixture suite through both interfaces. Compare typed success/error reasons, auth, retry hints, result references and ordered events. Resume SSE and gRPC at the same cursor and compare delivery, including expired cursors. |
| ES-09 Isolation | Check cross-tenant, same-tenant different principal and distinct-source cases for inputs, workspace, artifacts, budgets, credentials and caches. Confirm revocation on resume. Enable arbitrary code only after backend isolation and recovery pass on the target environment. |
| ES-10 Wake and scaling | Drop and duplicate wake, start at zero, interrupt storage, and recover by rescan without duplicate execution. Record depth, wait, CPU, memory, pools and saturation. With worker slots limiting, measure improved completion rate and queue age on two workers. |
