# Completion and transcript retention

## Final submission

`RunSpec.completion.mode` defaults to `CompletionMode::FinalSubmission`.
The driver parses the final response, checks `completion.output_schema` when
configured, and calls the registered validator on that same candidate. The
finalizer receives the candidate and its bound validation receipt. The response
that passes validation completes the run.

`completion.provider_format` requests the configured schema on tool-free turns
when the model port advertises support. The driver always checks the configured
schema locally. JSON syntax and schema diagnostics route to a tool-free
format repair. `Validator::repair_target` can select this route for additional
format checks. Workspace repairs keep the run's authorized tools available.
A blocking diagnostic assigned to a host, an operator, or an unknown owner ends
agent repair.

## Validated acknowledgement

Set `completion.mode` to `CompletionMode::ValidatedAck` and set
`completion.validation_tool` to a trusted, offered tool. The tool returns
`ValidationFeedback` with its candidate, the run-bound `ValidationReceipt`,
the version of the state it checked, and a `RepairTarget`. Its result and the
result of `Validator::completion_basis` must describe the same state. Include
all fixed input identities and mutable output versions relevant to acceptance
in that basis. The registered tool and validator enforce access to that state.
A validation tool may also report typed feedback under final submission.

A live pass opens a short request with no tools, history or attachments. The
model acknowledges with `{"acknowledged":true}`. The driver compares the current
basis with the proof again before accepting the acknowledgement. When the basis
changes, the driver reopens validation. An already reserved request retains its
pinned body for reconciliation. The finalizer receives the original candidate
and receipt. When adopting mutable outputs, the finalizer compares the accepted
state with the version it commits, including the owner claim. The proof basis
is available via `RunRecord::validated_ack_basis()`. The success
transition remains fenced by the control store.

The configured validation tool and final validator share the same diagnostic
occurrence counters. A configured validation tool returns format repairs to
the submission surface and Workspace repairs to the authorized catalog. A
rejected validation result is counted when the paired tool answer and repair
state are checkpointed. Adapter and storage failures follow the normal
reconciliation rules.

## Progress during compaction

A trusted `Tool::progress` adapter derives observations from the pinned input
and the settled result. The standard Workspace tools report actual byte
intervals and completed writes, edits and deletes. `document.view` reports
page coverage by fixed source, with page-count inspection tracked separately.
Overlapping intervals on the same revision are merged. A write of previously
seen content at the same path does not advance the progress counter. A first
validation pass for a new
basis and candidate advances it. The checkpoint persists this accounting with
the protocol cursor.

`RunSpec.max_repeated_reads` stops after the configured number of consecutive
completed reads that add no coverage. After a media demotion or completed
compaction, the run can revisit already-covered ranges of the current
revisions it wrote in its own namespace. The checkpoint tracks ranges covered
in that recovery pass. Reading them again counts toward the same limit. An
exempt read leaves the accumulated repeat count and global progress unchanged.
`CompactionPolicy.max_without_progress`
allows that many completed compactions at the same progress point. The run stops if it needs another compaction before new progress. Both are optional. Hosts can match
`Terminal::Stalled(ProgressStop::RepeatedRead | ProgressStop::Compaction)`
and `ProgressStop::Validation` directly.

`CompactionPolicy.preserve_progress` projects read coverage, completed
Workspace changes and outstanding diagnostics. Successful write arguments and
provider envelopes are omitted from the summary model request. The latest
paired tool exchange remains available in the normal model request. The
original history and results remain recoverable until the transcript is purged.

## Purge on terminal transitions

Set `RunSpec.transcript = TranscriptPolicy::PurgeOnSuccess` to remove the run's
persisted input, messages, media references, tool arguments/results, final
submission, validation bodies and compaction summaries. The finalizer must
adopt any required output before the success transaction. Memory and PostgreSQL
commit the purge and the success marker together. PostgreSQL also redacts late
observations and removes reclaimed execution records inside that transaction.
Run identity, terminal state, completion ID, fingerprints for idempotent
retries, the accounting ledger, settlement, usage and timestamps stay
available. A custom ControlStore advertises support through
`RunStore::supports_transcript_purge`. Retained identifiers contain host
metadata only.

`TranscriptPolicy::PurgeOnFailure` purges eligible unsuccessful terminal Runs,
including failure, cancellation, and deadline expiry. It retains successful
transcripts and outputs so a parent can read a successful child's output later.
`TranscriptPolicy::PurgeOnTerminal` applies the same rules on unsuccessful
transitions and also purges at successful finalization. On an unsuccessful
transition, the terminal state and its reason, settlement progress, and
accounting are committed with the purge. `Retain` is the default.

An unsuccessful transition retains the transcript if a phase handoff remains
pending, any attempt still requires settlement or external lookup, a descendant
has yet to finish or reconcile, or an execution has yet to be reclaimed.
Descendant readiness is checked before any cascade in the same transaction.
In these cases the transition still commits, and the host can use Run erasure
later when recovery is complete. A storage byte limit also retains the last
committed bodies so the limit can be diagnosed without another body write.
A settled attempt records the storage-limit cause in its operation state. If
saving the Run's terminal state fails, the next worker uses that cause and
finishes the Run without repeating the send or settlement.

Purging deletes the checkpoint and records the request fingerprint and any
completion fingerprint on the Run. `RunRecord::transcript_purged()` exposes
that state. After successful
purge the host reads its adopted output from its own store. Child admission
retains the identity and fingerprint needed for idempotence.

Workspace files, external context stores, staged document or artifact outputs,
host exports and provider retention have separate ownership. Hosts can use the [Run erasure](erasure.md)
workflow to delete run-owned Workspace and artifacts. Physical media, WAL,
backups and provider archives follow the host's storage retention policy.

## Intermediate finalization

Set at least two ordered `PhaseConfig` entries in `RunSpec.phases` to give
one Run multiple conversations. Each entry supplies a unique ID, a completion
policy and a tool allowlist. An empty allowlist gives a tool-free phase. Use
`RunRecord::active_phase()` to select validation rules and workspace grants.
Tool adapters also check the current claim and scope saved results to the phase.
The runtime intersects the allowlist with live host authorization.

The runtime checkpoints a passing intermediate submission and calls
`Finalizer::complete_phase` under the current claim. A host can use this hook
to perform an owner operation before the phase is sealed. Return success once
the owner confirms its receipt. Use the supplied operation ID to look up or
retry the same operation if the outcome is unknown, and the claim to fence
host-side writes. The operation ID and validated candidate survive lease
takeover. A hook error leaves the phase open with its input and checkpoint
available for retry. The runtime reuses the saved validation receipt when it
retries the hook. The default hook succeeds for hosts with no such operation.

After the hook succeeds, the control store seals the validated output and receipt,
purges the phase transcript, retires operation payloads and fences the old claim
in one transaction. A new claim resumes from the seal. The host fences the
retired generation, acknowledges deletion of phase-owned copies outside the
control store and builds the next phase's explicitly authorized input. The
runtime opens a fresh conversation only after this acknowledgement commits.
Artifact references in the sealed output identify immutable, readable content.

Run identity, budget, cumulative usage and attempt timing survive the boundary.
Only the host-projected input and the next phase's configured and authorized
tools enter the new conversation. The last phase uses the Run's regular finalizer
and terminal transcript retention policy.

Use `Runtime::spawn_child` and `Runtime::join_child` with a current parent
claim and a stable logical operation key. The store scopes the key to the
open phase, so a replacement worker can recover the same child within that
phase and a later phase starts with a fresh namespace. A child inherits the
parent's budget account and the earlier deadline. Its input comes from its
own specification.

A seal or final completion waits for all descendants to reach terminal
outcomes with settlement, stop and cleanup resolved, and for the parent's
child admissions to settle. Cancel a child explicitly if the phase no longer
needs its result, then reconcile and retry completion. Parent cancellation
and non-success termination stop new work in descendants, with outstanding
work still subject to reconciliation. Sealing retires the parent operations;
child records retain their own transcript policies. The host must include any
child-owned payloads and grants that require phase erasure in its purge hook.
A phased parent's cancelled, expired, pending-purge and terminal states
prevent admission and join; use reconciliation for outstanding settlement.

`Runtime::drive` returns the Run at `Finalizing` after the intermediate seal.
The store queues the same Run and releases the active slot. A worker claims it
again and calls `drive`, which invokes `Finalizer::prepare_next_phase` with
the pending seal. Implement this hook with idempotent deletion and grant
revocation for every phase-owned backend. It can place fresh phase data under
a distinct workspace and return its authorized input and image references.
Separate `DataStore` instances can isolate phase-owned workspaces and use
`DataStore::erase_run` against the retired workspace. Return `Error::Pending`
while deletion is unconfirmed. Retry the Run with the same seal and a valid
claim. A cancelled or expired Run can confirm purge without opening the next
conversation.

Seals retain the artifact and validation identity until Run erasure. Progress,
repair diagnostics, continuation, compaction, prepared requests and old tool
bodies are cleared from the active conversation and its replay paths.
Sealing requires settled attempts. PostgreSQL also checks that recorded
executions have been reclaimed. Provider copies and physical storage retention
follow the policies of their owners.
