# Reused, changed, and removed components

See the [adoption manifest](adoption-manifest.md) for file provenance and hashes and the [test map](test-map.md) for individual test functions. Adopted behavior is implemented without stubs.

| Disposition | Source component | Result and rationale | Verification |
| --- | --- | --- | --- |
| Inherited | rig-agent/src/run/** | Run logic in the same crate, preserving decisions, tool call and result order, malformed calls, interruptions, Serde, and usage | 104 run unit tests and 13 doctests |
| Changed | run max_turns / RunSpec / PromptError::MaxTurns | Removed the field, API, and check. Shared budgets and deadlines govern ordinary turns before I/O | Red-to-green turn tests, resume and continuation, unknown field rejection |
| Changed | run RUN_FORMAT / Done / Report | Independent format 1. Done and Report are boxed with the same contents. Done represents a candidate | Rejection of old or invalid formats, all run tests |
| Inherited | completion/message, native, citation, identity | Preserved multimodal, opaque, native, finish, and call ID behavior. Moved citation input types from wire into this namespace | Message, native, citation, host opaque round trip |
| Changed | operation/completion::canonical | Moved replay exclusion for opaque content to request::continued. The remaining operation crate was unnecessary | Request and history tests |
| Inherited | conversation/** / pairing | Preserved call/result pairing, repair, edits, author, lineage, and IDs | Conversation and pairing tests |
| Changed | completion/history | Replaced provider WireIds with host-supplied HashMap<CallId,String>, removed catalog facts, and exposed ReplayTarget, Request, Memo, adapt_for, context, and cache_points | All history tests and call ID rewrite |
| Inherited and changed | completion request/response/usage/cost/capabilities | Preserved required-field, finish, aborted, and raw behavior. Moved empty ID handling from HTTP response::reported. The host supplies pricing | Generic request tests, metadata, and unknown usage |
| Inherited and changed | options, mapping, merge, provider_options | Preserved portable options, JSON sections, strict refusals, and merge order. Host-supplied Set, Remove, and MoveLast replace catalog rules, provider rewrites, wire Body conversion, and driver dry runs. Host extensions can use JSON or typed options | Generic options and provider options tests, host JSON rewrite |
| Inherited selectively | streaming event / UnknownPayload | Preserved event order, complete and partial transcripts, and unknown-payload redaction. Excluded stream I/O reader, model driver, and operation fold | Event and unknown payload tests, run assembler, partial failure |
| Inherited | tool result/output/feedback/footprint/schema/validate | Preserved result classification, refusal, side-effect scope, schema validation, and typed argument schemas. Excluded Executor, ToolContext, and serve | Result, output, feedback, footprint, and validation tests |
| Changed | error.rs | Removed VectorStoreError, HTTP and URL types, observation boundaries, and provider envelope decoding. Hosts supply classification, strings, source chain, opaque JSON, and retry verdict. ProviderError::source retains the original inner Arc behavior | Inherited error tests, source regression, host failure metadata |
| Excluded | PromptError::Memory | Conversation memory is outside the extracted contract. RunStore has a separate lifecycle | 104 run tests |
| Excluded | providers/embedding/vector/loaders/rerank/transcription/audio-image generation/client/catalog/driver/operation/wire/serve/telemetry | Core protocol needs none of these transport, dispatch, or telemetry components | Metadata, tree, FORK-04, independent build |
| Added | workspace / host_contract / host_driven | Demonstrates standalone integration and structured decisions without filesystem or Sandbox requirements | Five integration tests and example execution |
| Independent dependencies | serde, schemars, tracing, sha2, and others | Independently maintained and upgradable. Routine protocol dependencies need no Tokio or HTTP transport | Dependency licenses and metadata |

## Retained limitations

Protocol structured output parses JSON and checks top-level required fields. Full JSON Schema validation belongs to the runtime. Exhausted tool-mode repair can leave a best-effort candidate that still requires finalization. The inherited floating-point Cost is informational. The runtime uses a separate integer micro-USD budget ledger. Host adapters own HTTP and progress stream reads, finish handling, and stopping polls after errors. The protocol preserves partial replies, interruption reasons, and tool call/result pairing. Physical stop, resend, and settlement belong to the host or runtime.

## Scope of the initial extraction

The initial extraction left RunStore, OperationStore, BudgetAuthority, Finalizer, host authorization, deadlines, cancellation, and reclamation for later runtime stages. Its verification covers the core extraction. The broader design tracks 81 requirements and 28 scenarios separately.

## runtrell-2a (runtime and shared in-memory adapters)

Version 2a added Apache-2.0 `runtrell`, `runtrell-testkit`, and `xtask`, the driver, public contracts, and shared in-memory adapters. It uses the protocol unchanged for internal decisions. In-memory adapters provide process-local storage.

| Addition or change | Rationale | Acceptance coverage |
|---|---|---|
| Send Done to Finalizer and recheck validation, basis, configuration version, budgets, and cancellation | Protocol best-effort or presence checks still require application finalization | U01/U06, exact budget, partial stream |
| Replace floating-point execution budgeting | Host price snapshots and integer micro-USD, with missing usage distinct from zero | Price, cap, unknown usage, retry |
| Reject malformed or incomplete replies with reasons | Partial arguments cannot execute | stream_partial_never_executes_tools_or_finalizes |
| Remove fixed turn limits, keep bounded retries for physical failures | Ordinary iteration follows budget and deadline | 66 samples, 260 tools, three retry attempts |
| Route model, tool, compaction, child Runs, and retries through dispatch | Persist intent and reserve across all budget ancestors before I/O | all_paid_paths_*, child_runs_* |
| Converge stale owner results through current-owner lookup | External side effects require reconciliation | Ten restart cases, cancellation, deadline |
| Package LICENSE, NOTICE, and LICENSES in crate roots | Cargo packages need their own attribution files | cargo package --list (four packages) |

- `store/tests` covers exclusive claims, stale fences, duplicate request/digest, retained performed attempts, validation and cancellation races, and atomic checkpoints.
- `store/budget_tests` covers shared accounts, reservation reuse, settlement, 50/80/95 warnings, unknown and invalid usage, idempotent settlement, and conflicting settlement rejection.
- `testkit/budget_execution` covers billed failures, settlement and retry, finalization at budget limits, missing prices, partial usage lookups, and resume receipts.
- `testkit/model_notfound_recovery` covers ten cases: resume, finalize, failed, unknown, in_progress, transport, expired, caller_changed, no_policy, and handoff.
- `testkit/acceptance` covers Run and worker changes on shared accounts, continuation beyond removed count limits, common dispatch, cancellation, and resume. Workspace, Sandbox, and Artifact implementation arrived later.
- `agent/tests` covers original operation lookup, authorization rechecks, stale attempt rejection, billed failures, budget limits, rejection of incomplete streams, and CAS for failed compaction and concurrent history changes.

`xtask hashes` checks the attribution headers, copyright and license notices of 74 derived files and the MIT license text. If `RIG_SNAPSHOT` is set, it checks upstream source hashes. Extraction hashes describe the original snapshot.

In 2a, tool authorization denial ends the Run with a reason. An invocation transport error is treated conservatively as an unknown outcome. Adapters explicitly report known failure, charges, and retry eligibility with `ExternalResult::Failed`.

## runtrell-2c (PostgreSQL adapter)

| Addition | Rationale and boundary | Verification |
| --- | --- | --- |
| Adapted Apache-2.0 MemoryStore transitions to PostgreSQL transactions | Preserved public traits while persisting queue order, fairness rotation, ancestor reservations, unknown states, and generation fences. Recovery uses the durable store | Shared runtime, fence, recovery, and retry suites across Memory and PostgreSQL, SQL rollback, independent clients and Runtimes, and recovery after pool recreation |
| Initial PostgreSQL control row lock with FOR UPDATE | Protected ancestor accounts, Runs, operations, slots, and queues in one transaction using generation fences. Schema 2 replaced this layout | 17 PostgreSQL-specific tests and the common contract suite |
| Append-only late_results for stale generations | Returns OwnershipLost without settlement while retaining external evidence for current-owner reconciliation | stale_response_is_durable_observation_without_settlement |

## runtrell-2b (workspace, artifacts, and validation)

| Contract | Verification | Design |
| --- | --- | --- |
| Workspace boundary and CAS | `runtrell/tests/data.rs` covers normalized paths, traversal and link rejection, CAS, manifests, ranges, list, search, capacity, atomic failures, and reopen | Logical paths do not map to disk paths. Namespace state updates are atomic, including exact replacement |
| Workspace save and deletion | `local_reopen_*`, `retention_cleanup_*`, and `same_run_child_agent_*` | Save and deletion are explicit. A terminal Run alone does not discard the Workspace. Claim generations and leases stay in the control store |
| Run and Workspace lifetime | Staging loss and reopen, checkpoint artifacts, and VM-free Runs in `testkit/tests/data_tools.rs` | Physical isolation and worker shutdown have separate ExecutionBackend tests |
| File tools | `testkit/tests/data_tools.rs` covers dispatch, catalog and schema, writes, validation, and external output. `data.rs` covers list, read, delete, search, and editing | File tool types, paths, and limit errors follow the workspace API |
| Artifact validation and finalization | `Target`, `Evidence`, `DataValidator`, `DataFinalizer`, `artifact_basis_*`, `diagnostic_locations_*`, and `same_validator_*` | Checks current manifest, hash, basis, configuration and validator revisions, and trusted save receipts. Hosts supply business validation and finalization |

## runtrell-2c-fix: PostgreSQL schema 2

`crates/runtrell-postgres/src/engine.rs` retained the 2a Apache-2.0 transitions and removed the single control lock and whole-ledger restore. `migrations/0001.sql` initialized schema 2 in an empty database. `src/persistence.rs` implemented scoped Run, attempt, and ancestor-account queries, ascending account locks, bounded permits, and a SKIP LOCKED queue. It required no new dependencies or changes to other crates.

See the [PostgreSQL design](../design/postgres.md) for verification. Coverage included 51 shared cases each on Memory and PostgreSQL, 17 existing PostgreSQL-specific cases, and seven additions. Version 2e added the ExecutionLedger.

## runtrell-2d (isolated process execution)

A dedicated helper applies safe rustix setrlimit before executing the isolation launcher. See [execution](../design/execution.md) for backend capabilities.

| Condition | Verification and scope |
| --- | --- |
| Infinite execution and instruction, heap, and output limits | Version 2e removed the custom VM and fuel contract. Process loop and output tests, helper CPU stop, and unsupported RAM rejection remain. Fake execution does not verify enforcement |
| Wall timeout, PID kill and reap, and scratch deletion | Supervisor kills and waits independently of the caller's future. Tests cover launcher failure, physical scratch deletion, and idempotent destroy. Real isolation conformance requires explicit execution |
| Large stdout and stderr, declared input boundaries | Pipes use bounded buffers. Inputs are pinned and output collection requires NOFOLLOW, regular files, nlink=1, and bounded bytes. Tests cover links, hard links, and capacity |
| OS resource probes | Verified CPU, NOFILE, and FSIZE settings and macOS busy-loop CPU stop. A macOS append exceeded FSIZE, so that file limit is rejected. Linux probes and unsupported AS, NPROC, and tree quotas are tracked separately |
| Cleared parent environment and private working directory | env_clear, private HOME/TMPDIR/PATH, null stdin, and host-provided executable allowlist. Actual isolation of environment, fork, and traversal has separate tests |
| Jobs after timeout | Failed environments cannot be reassigned. Recreated workers repeat lookup and reclamation of the original operation. Unknown costs keep reservations |

The helper closes inherited file descriptors in a single-threaded process through a small unsafe `libc::close` boundary. A synthetic non-CLOEXEC descriptor regression test failed before closure was added and passed after it.

## runtrell-2e (execution lifecycle and ledger)

Version 2e removed RegisterBackend, Program::Registers, Instruction, evaluate, and fuel. Small computations and structural transforms use standard dispatch with trusted Rust tools. Rig-derived code and fixtures and the dependency set were unaffected.

FakeExecutionBackend replaced 12 lifecycle cases from 2d while retaining acquisition, cancellation, delays, unknown cost, and cleanup assertions. The fake does not evaluate programs. Separate client and external-inventory registry objects let the tests verify recovery. See the [test map](test-map.md).

PgStore added ExecutionLedger and the executions table to schema 2's 0001 migration. Memory and PostgreSQL share ExecutionRecord::advance and six contract cases each. PostgreSQL also checks SQL rollback and concurrent CAS. Tests distinguish lookup through a fresh backend client from loss of the entire registry, which leaves Unknown. ProcessBackend tests cover quarantine of leftover scratch. Schema 2 requires a fresh database.
