# Workspace, artifacts, validation, and context (data schema 4)

Version 2b replaces the unimplemented WorkspaceStore and ArtifactStore contracts from 2a with `Access` bound to a tenant, Run, and Agent. RunStore, OperationStore, BudgetAuthority, and Scheduler retain their contracts. Access defaults to owner-only. A trusted host can share with a child Run by verifying `RunRecord.parent` and issuing a versioned grant. Read and update grants are distinct, and an update requires a fresh grant.

Each namespace uses manifest revision CAS. Batch writes, deletes, and exact replacements validate every change and commit together. File revisions use the namespace commit revision to prevent ABA. A snapshot hash binds the namespace, revision, and sorted file manifest. Copy collection requires the current manifest to match the pinned input snapshot. Deletions are explicit changes. Unrelated namespaces operate independently.

Staged data cannot be read or finalized. A successful commit publishes `Saved`. The memory backend guarantees this within its process. The local filesystem backend opens every component from the root directory FD with `NOFOLLOW`, and updates fixed-name state files using rename and fsync. It rejects symlinks, hard links, and non-regular files. An OS lock per namespace protects CAS across instances and processes. Logical paths do not map to OS paths, and root configuration also uses component-wise `NOFOLLOW`. Workspace, intermediate and final artifacts, checkpoints, and logs have separate capacity, retention, and deletion policies. Expiry permits deletion.

An artifact holds a saved immutable blob, manifest, and provenance. External references, range reads, and truncation markers keep full bodies out of context. Hosts register Rust validators. Workspace executables cannot serve as validators. Diagnostics carry code, severity, artifact, file, field, span, cause, and hint. Stored validation evidence binds to the target hash, manifest, basis, configuration, and validator version. Within one namespace transaction, the finalizer verifies the current snapshot and trusted receipts and saves a stable completion ID. Structured decisions use the same `Target` without requiring files. Business effects and Run success use the separate 2a barrier.

Context pins the starting revision and high-water mark and retains structured goals, constraints, unfinished operations, and artifacts with provenance. Compaction saves only complete successful replies with CAS. Concurrent appends advance the revision and preserve the original history. Compaction is reserved and recorded as `Compaction` through `Runtime.dispatch` and uses a project-authored prompt. The tool catalog pins a digest of the full descriptors shown to the model, rejects a mismatch with current implementations, and checks current policy on each use. Tools run serially by default and declare conflict scope and revision CAS.

## Initial backend constraints

Logical paths accept portable ASCII letters, digits, and `._-/`. Empty components, `.`, `..`, absolute paths, and backslashes are rejected, as are case-only aliases of files or parent directories. Ordinary uppercase names such as `Cargo.toml` are supported. Multiple exact replacements in one file verify each digest against the original content, apply edits in order in staging, and commit once.

Configure a dedicated local root using its resolved path. The backend rejects
symlinks in the root path. The logical path is independent of the operating
system path. The Run JSON envelope contains each agent's namespace state,
including inline bodies and metadata for external bodies. Its physical key
is derived from the Run handle. The local root requires a valid
`.run-envelope-v1` marker. Initialization takes the `.layout-lock`; use a fresh
root when changing an incompatible layout. The Run lock permits cleanup of
abandoned `stage-*` state files without exposing unpublished state. The local
backend reads the complete metadata envelope. External body ranges are fetched
from the attached body source.

Retention uses the same Unix milliseconds as the 2a clock. `ClassPolicy.retention` is a duration, defaulting to 86_400_000 (one day). `retention_until` and staging `expires_at` use saturating `now + retention`. Deletion becomes eligible at `now >= retention_until`. Finalized output adds the Final policy's retention period, about two days from save time by default. Fake-clock boundary tests live in `crates/runtrell/tests/data.rs`. Class cleanup stays `Pending` while staging or retained or finalized blobs remain. Delete finalized blobs individually under the Final policy. Deleting all Workspace or Checkpoint data requires the owner, expected revision, and an explicit retention boundary. Termination alone authorizes no deletion. Hosts can call `Runtime::compact_context` directly or configure automatic loop compaction with `RunSpec.compaction` and `ModelPort.compaction_limits`. Original history, summary, and effective model input are stored in the same Run checkpoint and restored on resume. Protocol tool processing survives compaction, and summaries stay within their originating Run.

## File tool input bounds

The `runtrell-files-4` descriptors derive their bounds from the connected `StandardToolStore::policy()`.

| tool / field | Declared bounds |
| --- | --- |
| list / limit、search / limit | 1..=max_entries |
| read、artifacts.read / length | 1..=max_read（byte） |
| search / query | Nonempty, at most 4096 UTF-8 bytes, using the same constant as DataStore |
| search / max_bytes | 128..=max_read, with the lower bound shared with DataStore |
| read, write, delete, exact_replace / path | Canonical relative ASCII path, 1..=1024 bytes total and 1..=128 per component |
| write / text | `maxLength` comes from the Workspace class's `max_bytes` |
| exact_replace / edits | 1..=max_edits |
| exact_replace / old_text, new_text | `maxLength` for each uses `max_edit_bytes`. `old_text` must be nonempty |
| revision, offset, expected_revision | Nonnegative `u64`. Write also accepts explicit `null` for `expected_revision` |

JSON Schema `maxLength` measures Unicode characters. It is a necessary bound derived from policy. Runtime still enforces 4096 UTF-8 bytes for the query, `max_edit_bytes` across the combined old and new text of all edits, `max_edit_bytes` for serialized JSON input to each tool, and the class capacity across all workspace files. Schema descriptions state these byte limits. Empty `new_text` and write text are valid. Cursors come from stored pages, and offsets are checked against the current file or blob length. Artifact reads return the stored `ArtifactRef` as is and verify ownership, digest, metadata, and manifest at runtime. Mismatches do not enter argument-range repair.

Model-facing `files.read` and `artifacts.read` project the storage `ByteRange` into `text`, `offset`, `total`, and `truncated`. After the store verifies the reference, ownership, and hash, `artifacts.read` returns text for `text/*`, `application/json`, `application/xml`, `application/*+json`, and `application/*+xml`. PDF, images, and unknown media types yield `BINARY_ARTIFACT` without a body and direct the model to `document.view` or image input. Supported media types yield `NON_UTF8_TEXT` for invalid UTF-8 and `BINARY_TEXT` for controls such as NUL. Host-facing `WorkspaceStore` and `ArtifactStore` retain raw-byte reads. `StoredOutputTool` also projects model previews to UTF-8 text. Serialized JSON is checked against `descriptor.max_output_bytes` before entering history. Model context and budget limits still apply.

Schema failures return through normal tool repair. Runtime `PAGE_LIMIT`, `RANGE_LIMIT`, `SEARCH_LIMIT`, and `EDIT_LIMIT` errors can also be repaired using fixed hints with policy values. DataStore byte limits return `StorageByteLimit` for Workspace, context and artifact writes. Capacity, storage limits, `INPUT_LIMIT`, `SEARCH_MATCH_TOO_LARGE`, authorization, and storage errors are terminal. Tests compare a custom policy's descriptor bounds with DataStore checks, including runtime repair for Unicode byte overflow. Shared Memory and PostgreSQL driver tests repair an empty query after schema rejection and oversized Unicode input after runtime rejection. PostgreSQL provides the control store, and `DataStore::memory` holds file bytes.

`files.exact_replace.expected_revision` is the workspace revision. The revision of each `files.list` entry is the file revision used by `files.read` and `files.write`. A `CONFLICT` returns the current workspace revision and the requested file's digest and revision under the same access grant. With multiple targets, it prioritizes the first edit with a stale digest. Use `files.list` for the remaining revisions and hashes. Retries also use CAS. These values fall within edit authorization, and failures expose no unrelated paths or listings. `MULTIPLE_MATCHES` returns the edit index and match count, including overlaps, and suggests expanding surrounding context. `NO_MATCH` returns the edit index and suggests copying from the current file, including whitespace and newlines. Neither error includes file contents or the submitted search text.

## Backend contract extensions (rt-3c)

Standard tools depend on WorkspaceStore, ArtifactStore, and evidence traits. `Saved` becomes visible after verifying the immutable blob against its manifest. `Finalized` becomes visible after saving a commit marker that verifies the current version, hash, and stored evidence. Blob persistence, manifest publication, evidence storage, finalization marker, and Run termination are ordered boundaries. Adapters use CAS at each boundary and retry lookups with the same ID after lost responses. Staging records have an owning namespace and expiry. The owner can collect unfinalized staging after expiry. Staging GC must leave finalized data intact.

The shared evaluator validates JSON Schema Draft 2020-12 and checks formats. References are limited to fragments within the same document. Unknown formats or keywords, other drafts, external references, and unsupported vocabularies are configuration errors. Diagnostic `path` and `schema_path` are instance and schema JSON Pointers. Hosts supply business criteria and repair classifications.


Namespace data schema 4 records each staged item's owner, ID, body descriptor,
class and expiry. `staged` reopens a token and `save` retries publication under
the same ID. Explicit staging cleanup removes expired unpublished metadata.
Hosts coordinate object-store cleanup with the metadata lifecycle, including
keeping live operation receipts available across worker loss.

`NamespaceBackend` uses CAS on the opaque Run envelope. A separate body source
can hold original and generated bodies. A Run erasure publishes an empty
namespace set and durable tombstone. Later data transactions return `Closed`.
A lost acknowledgement can be reconciled by observing or retrying the
tombstone. An object put and the metadata CAS have separate commit boundaries.

External `NamespaceBackend` cannot enumerate stored keys. The Run envelope format requires a fresh backend prefix isolated from legacy namespace keys, or an empty backend. Reusing the prior prefix would make old bodies undiscoverable and impossible to erase through this backend. Payloads specify the Run envelope schema and reject other formats.

## Raw-byte storage with stable IDs (rt-3f)

`ArtifactStore::stage_named` accepts raw bytes and a host-provided `ArtifactSpec` with a nonempty namespace-local ID, media type, and `DataClass`. `save` publishes `Saved`. `StandardToolStore` combines this with `WorkspaceStore`. IDs are opaque and do not become OS paths. A stage retry with the same ID, bytes, media type, and class returns existing staging, and a save retry returns the original `ArtifactRef`. Changed bytes or metadata yield `Conflict`. Retries preserve expiry, manifest, and revision. An already saved ID can be staged again with the same content, and save returns the existing artifact. Random-ID stage and put use `application/octet-stream`. `store_output` uses `application/json`.

Stable IDs are scoped to a tenant, Run, and Agent namespace. The same string in another namespace refers to an independent artifact and confers no access to the original. `stage_named` is owner-only. Explicit sharing still permits reads.

After a stage or save response, reopening a client resumes the same ID from persisted state. The same ID can also be retried after an external CAS response is lost. Durability depends on the backend. Expired unpublished staging removed by GC and explicitly deleted artifacts no longer retain ID records. Reopening Memory reconnects to shared in-process state. Local and fake external stores share client reopen tests. A separate Local test exits a child without destructors immediately after each stage or save reply and reopens from another process. SIGKILL and power loss are outside those tests. PostgreSQL provides the control ledger only.

Schema 3 introduced explicit media types in `Staged` and `ArtifactRef`.
Schema 4 retains these fields and can persist external body metadata. The
control and checkpoint schema versions are independent.

## rt-5: Selected copies for code execution

`ExecutionTool.files` is an exact set of logical paths. Only selected files are read and passed to the environment. `ExecutionRequest.workspace_base` pins the full-workspace CAS baseline, `input` pins the selected manifest, and `input_files` pins its bytes. The implementation checks namespace, revision, manifest membership, and each file's hash and bytes, and compares the full snapshot before and after reading. Low-level `freeze_workspace` supplies the entire workspace, so `input` itself serves as its CAS baseline.

Only paths explicitly listed in `outputs` are accepted. After stop, bounded output is saved first as a stable-ID Intermediate Artifact and merged with full-workspace CAS. Conflict, cancellation, or revoked access returns `saved=false` with `save_error` and preserves the artifact and execution ledger copy. `saved=true` includes the saved workspace revision and file manifest. If a worker stops after the merge but before recording the operation result, recovery never reruns the payload. If retrying save against the original CAS conflicts, it reports the save status as unconfirmed and preserves saved content. Artifact retention follows the host's `StoragePolicy`.

`document.view` can open a logical Workspace file at its listed revision.
Its ordinary tool result supplies a fixed reference for authorized model input.
See [document views](document-view.md) for the input shape and media handling.


## External bodies (data schema 4)

A host can retain immutable input versions in its file service and link them
with `DataStore::link_external`. The namespace stores the opaque version ID,
byte length, SHA-256 and media type. The Run, agent, logical path and revision
remain the workspace authorization and concurrency boundary. Register the source
using `DataStore::with_body_source`. A host authenticates the original version
and checks its actor's access before linking. Model input cannot create links.

Implement `BodySource::read_range` using the trusted `Access::actor()` and
`Access::namespace()` to authorize the exact version at the file service on
each call. Handle a zero-based, end-exclusive byte interval and return exactly
that interval with a bounded response and deadline. Use `PermissionDenied` for
denial, `NotFound` for an absent version, `Conflict` for a version or integrity
mismatch, and `Storage` for transport or service failures. A source never
receives provider credentials or model-chosen URLs.

Configure the store with `DataStore::with_preparation_budget` using the same
budget as the worker. Before calling a source, the store reserves space for
the result and the source's peak working set. Override
`BodySource::read_peak_bytes` when the source uses more memory than the chunk
it returns. The estimate must cover both verified reads and cache misses for
the declared body size. The source receives a borrowed `MemoryReservation`
and can share it with work that outlives the callback.

Workspace and artifact range reads return a `ByteRange` that owns the
reservation, and full-body reads return `PreparedBytes`. Consume a borrowed
slice or transfer the entire result. `PreparedBytes::into_parts` separates
its bytes and reservation for callers that need to move both into their own
type. When a higher-level operation has already reserved its peak, use
the reserved read method to pass the same reservation. A cache can retain
bytes and their reservation as one entry. For an exclusively held reservation,
`MemoryReservation::split_off` transfers permits to the cache entry so the
remainder can return to the worker. Evict entries before waiting for capacity
they occupy. Fence old fills at ownership handoff, and keep a cache entry's
reservation alive while a reader still shares its bytes.

The source must serve the exact immutable version for every range. Runtrell
verifies the full length and SHA-256 before exposing bytes on the first read
of a version in a `DataStore`. A bounded cache shared by its clones remembers
successful verification per namespace and body identity. While an entry is
cached, Runtrell trusts the version and fetches only the requested interval,
checking the length of each chunk. Reading the entire body still fetches every
byte. Eviction requires full verification again, and concurrent first reads
may each verify the same version. Snapshots and namespace authorization do not
call the body source.

Attaching a body source sets the inline cap to the configured maximum range
length by default. Override it with `DataStore::with_inline_body_limit`. New
workspace writes above the cap need a link. Larger artifacts spill into the
same object store. Implement
`BodySource::put` as an idempotent immutable write for the version ID
Runtrell supplies. `Staged::body` may be inline or external. Small
checkpoint receipts use their separate class capacity. If a host implements
`BodySource::delete`, it should invoke it only after checking that staged
and saved metadata no longer reference the derived version. Reclaim
unreferenced puts with host-side lifecycle management, including puts whose
namespace CAS failed. Linking, unlinking and erasing run metadata do not
delete the host's original file versions.

Workspace listing includes linked versions by path and reads only metadata.
Text search considers inline and linked bodies in path and line order. The
same namespace grants apply, and the body source authorizes each external range.
Search uses the verified range reader and never writes linked content into the
workspace. It skips bodies that are not UTF-8 or that contain a NUL byte.
Exact replacement still requires an inline entry.

Each search page scans at most the configured Workspace class capacity
(16 MiB by default), including bytes read to verify an external version.
Each external range is limited by `StoragePolicy::max_read`. A page can be
empty and still have a continuation cursor when it reaches the scan budget.
A single body larger than the scan budget returns `SEARCH_SCAN_LIMIT`. Use
the cursor from the previous page with the same query and workspace revision.
The separate `max_bytes` argument limits the serialized result page.

Create a fresh namespace store for schema 4 and relink originals before
starting new Runs. Schema 3 metadata is rejected. PostgreSQL control and
queue schema 13 is initialized separately. Neither the range source nor a PostgreSQL body
table is required for hosts using inline storage only.
