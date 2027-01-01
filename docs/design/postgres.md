# PostgreSQL adapter

Phase seals are stored on the Run row. The seal transaction retires previous
attempt payloads under the Run lock, releases the old claim and slot, and queues
the handoff. Late observations and reclaimed execution rows are scrubbed in the
same transaction. Child admission uses the same parent lock and scopes identity
to the current phase. The seal and final completion check descendant state
under that parent lock before allowing the conversation to close. See [Intermediate finalization](completion.md#intermediate-finalization).

## Connection pools

Create pools passed to the PostgreSQL adapter or execution service with
`runtrell_postgres::pool_options()`, then apply the host's limits and connection
settings. The release hook discards sessions that still have an open or
failed transaction after pending SQLx work is flushed. The hook sends one
standalone PostgreSQL `DO` statement in PL/pgSQL. The pool role needs the default
`USAGE` privilege on that language. Keep the release hook and leave new
sessions idle after connection setup.

Standalone store transitions use their own transaction as the rollback
boundary. Host-supplied transactions retain an operation savepoint. Service
dispatch retains a savepoint per candidate so a rejected candidate releases
its locks and provisional writes before dispatch considers the next one.

## Storage byte limits

A PostgreSQL trigger or constraint enforcing a limit on stored bodies must
raise SQLSTATE `53400` (`configuration_limit_exceeded`). The adapter's
`storage_error` maps it to `Error::StorageByteLimit` for checkpoint, attempt
and late observation writes. Host-provided PostgreSQL context, Workspace and
artifact stores can use the same mapper. Propagate this error unchanged from
storage and host callbacks. SQLSTATE `55P03` remains a transient lock failure.

The rejected transaction rolls back. For an admitted Run, the driver records
`Terminal::StorageByteLimit` in a separate fenced transition that only updates
terminal metadata and leaves the previous checkpoint and attempt bodies intact.
Unsent attempts release reservations and permits in that transition, including
attempts proved unsent after a recorded send. Existing Run and attempt rows
update only changed columns. A control-only attempt result takes precedence over
the result body and leaves the stored body columns untouched. Explicit transcript
purge and Run erasure remove superseded bodies.

Apply byte accounting to body growth. Permit reductions and deletion as well
as queue cleanup, ownership changes, and control metadata even when the limit
is full. In particular, `runs.transcript_purge`, `attempts.control_result` and
`attempts.usage_receipt` carry purge and accounting metadata. Keep charging
retained bodies until they are removed. Erasure can replace a control result
and its superseded body with a single redacted accounting result. Allow that
rewrite at capacity. A rejected admission has no Run to end.

Provision an empty schema to install the storage control columns and
the late-result rejection status. `PgStore::connect` checks the required
columns and rejects a schema missing any of them.

## Service capacity waits

Schema 10 applies `0007_capacity_wait.sql` to add
`service_runs.capacity_scopes`. The service remembers the operation's
required permit scopes when an intent fails for capacity. The claim query
checks these scopes before ordering eligible work, so workers do not restore
blocked Runs on each scan. Migration `0010_capacity_deadline.sql` lets a Run
wake at its deadline or the earliest applicable operation limit while permits
are still held. The operation limit also stops admission at that time. It
includes the preparation deadline, the current expiry of a resource being
extended, and the recovery window for a request with a proof or a proven
replay. Lookup-only requests wake on the other applicable limits or permit
availability. An attempt timeout starts when the reservation is made and
applies to send-slot acquisition for that attempt.

Fresh initialization installs the capacity fields. Permit allocation remains
atomic and fences still check the claim generation.
Admission and permit releases send PostgreSQL
notifications on commit. Workers use a dedicated listener connection and
recheck the durable queue on a timer. The notification connection needs
PostgreSQL session affinity for `LISTEN`.

## Model outcome recovery

`PgStore::initialize` applies `0006_outcome_retry.sql` when provisioning the schema.
`attempts.superseded_by_outcome_retry` records that a
separately reserved attempt can supply the logical result. The original attempt
remains available for reconciliation. Read-only `PgStore::connect` checks for
the column, so initialize the schema with an owner role before connecting
workers. Transcript erasure and phase handoff still require complete settlement
of the original attempt.

## Owner commands

Fresh initialization applies `0001.sql`, `0002_owner_receipts.sql` and
`0003_erasure.sql` in the same transaction. Read-only `connect` requires
`owner_receipts` and the Run `erasure` column.

## Run erasure

In an embedded host, the host authorizes the root before calling
`PgStore::erase_run`. The operation locks the root and descendants in
breadth-first parent order. It validates terminal state, expired ownership,
confirmed or unneeded cleanup and settlement, settled attempts, and reclaimed
execution inventory before changing the tree. A settled attempt can still carry
an external job ID. When a Run fails with retained effects, stop and cleanup
remain pending until the host confirms both. The predicate
`run_has_retained_effects(text, text, boolean)` includes execution inventory by
default. Ordinary termination and the erasure preflight pass `false` because
they track physical reclamation separately. The first synchronous
transaction marks each Run `pending`, scrubs Run and attempt bodies, deletes
late results and reclaimed executions, and releases leftover lifetime slots
and queue permits.
`pending` fences normal Run access and execution/late-result writers. The host's
complete idempotent `RunPayloadStore` then erases every tree member; only after
that succeeds does a second transaction mark them `done`. A failure leaves
`pending` for retry with the same complete backend set. See
[Run erasure](erasure.md) for the ownership boundary and retained accounting data.
For separate service logins, use the
[execution-service database roles](#execution-service-database-roles).

`owner_receipts(key PRIMARY KEY, receipt JSONB)` stores causal evidence,
independent of subsequent Run state. The adapter INSERTs/SELECTs these rows and,
during Run erasure, redacts opaque SVG provider JSON from settlement receipts.
The UPDATE/DELETE trigger permits only the exact deterministic redaction while
the matching Run has pending erasure or phase purge. It rejects other rewrites,
including identical values. Hosts must authorize tenant access for inspection
and manage retention. There is no receipt garbage collection API.

Both owner operations serialize by schema + command key using a transaction advisory
lock before reading the receipt, including an absent key. An existing receipt is
checked and returned without consulting or locking the current Run or accounts.
For a new key, the established session → Run → sorted budget account lock order
is retained, and outstanding operations and relevant slots are loaded under the
Run lock. Resume evaluates cancellation/revision/hold/claim/deadline/operations and
budget checks after acquiring those locks, then saves the effect and receipt in
that transaction. Other Runs/keys do not share a global owner lock.

`resume_held_in` and `settle_recovered_in` use the same transition as the standalone
methods. They release a savepoint on success, leaving outer COMMIT/ROLLBACK to the
host, so a host audit INSERT may commit with the runtime effect/receipt. Errors roll
back that savepoint. Standalone methods use READ COMMITTED; hosts using stronger
isolation must handle serialization errors/retry their outer transaction. Receipt
lookup after a crash does not imply the outer transaction committed until the
receipt is visible from an independent connection.

The attempt record stores model and compaction input as JSON text inside the
request column. Reading an attempt restores the input from that text so that
JSONB key ordering and numeric normalization cannot change bytes used by a
recovery proof.

Storage failure events are emitted at the PostgreSQL adapter boundary. Each event records a static operation identifier, a five-character SQLSTATE when available, an allowlisted failure class, and a generated correlation ID for that diagnostic event. The public storage errors carry no diagnostic payload; hosts must attach a safe request/run correlation field on the active tracing span when they need to group events across a request. The adapter does not log SQL text, bound values, database message or DETAIL, error Display/Debug output, connection strings, or input data.

`Error::TransientStorage` covers every `sqlx::Error::Io`, including name
resolution failures and unexpected EOF when a connection closes. It also covers
pool acquisition timeout and selected SQLSTATEs for connection loss or temporary
unavailability, lock unavailability, serialization failure, and deadlock.
`Error::Storage` covers permanent or unclassified failures, including a closed
pool, configuration, TLS, protocol and decode errors, and constraint violations.
The service worker keeps polling after transient claim acquisition failures and
returns permanent failures to the host. Lease renewal retries transient failures
with a short backoff bounded by the last confirmed lease deadline, including time
spent waiting on storage. A successful renewal updates that deadline. At expiry
the worker drops the handler future and makes no further renewal attempt.
Takeover uses the persisted lease expiry, which can be later if renewal committed
without confirmation. PostgreSQL preserves pending reconciliation and capacity
accounting across the fenced takeover.
A permanent storage error during renewal stops the handler and is returned to
the host. For other writes, classify replay safety
separately and look up the stable operation identity when the outcome is unknown.

The ERROR event target is `runtrell_postgres::storage`, with the fixed message `storage failure` and fields `operation`, `sqlstate` (empty when unavailable), `class`, and `correlation_id` (UUID). Classes are limited to `constraint`, `data_exception`, `transaction`, `connection`, `database`, `pool`, `configuration`, `decode`, `serialization`, and `conversion`.

The host owns the `PgPool` and tracing subscriber. It must disable sqlx statement logging on its connection options and filter out sqlx's own log targets from ordinary logs; those upstream events can contain SQL or PostgreSQL NOTICE text outside this adapter's control. Keep `runtrell_postgres::storage` enabled. No dynamic identifiers or request values may be passed as adapter operation names.

For example, a `tracing_subscriber::filter::Targets` filter can set `sqlx` to `LevelFilter::OFF` while enabling `runtrell_postgres::storage` at `LevelFilter::ERROR`. The `sqlx` target prefix covers query and `sqlx::postgres::notice` events. `storage_canary_host_filter_suppresses_sqlx_query_and_notice` exercises this at a TRACE default level with both canary SQL and a PostgreSQL warning.

Provision the database layout in an empty schema. The Run and checkpoint wire schema is version 1.

Call `PgStore::initialize` with a schema owner role to install the schema definition, store
the capacity configuration and seed shared permits in one transaction. The
transaction also records the fingerprint of the installed catalog definition
in the `schema_config` table comment. Service initialization includes
admission and event DDL in that transaction. On an existing installation,
initialization verifies the definition and schema ownership before updating
capacity, without replaying DDL. To change capacity on an existing
installation, stop processes using the old configuration and call
`initialize` with the new settings. Then
attach all processes with the new settings. Held permits count against the new
limit until released by their normal lifecycle. Parked capacity waits are
eligible to retry with the new settings.

Schema names use ASCII letters, digits and underscores, begin with a letter
or underscore, have at most 63 bytes and cannot begin with `pg_`. The adapter
validates and quotes identifiers and binds values. The host supplies the pool
and manages the PostgreSQL deployment.

The nullable `runs.settlement_retry` record tracks the next settlement claim. A terminal
Run with outstanding settlement is immediately eligible for its first recovery
claim. Each such claim records the earliest time of the next claim and doubles
the interval, starting at 4 seconds and capped at 120 seconds. A live lease
still takes precedence. The PostgreSQL service scheduler skips these Runs
until they are due. An embedded host can pass its Unix millisecond clock to
`PgStore::recovery_candidates(now)`. A direct claim made before the stored time
returns `Error::Pending("terminal settlement")`. When all operations settle,
the store clears the retry record. Operation reservations, lookup evidence,
and owner-authorized settlement retain their existing lifecycle.

## Connecting to an existing schema and required privileges

`connect(pool, schema, capacity)` verifies the schema definition and matching
capacity in `schema_config`. It compares the catalog definition with the
fingerprint recorded during initialization. The comparison covers relation,
column, constraint, index, view, routine and trigger definitions. Hosts can
grant access and add independent tables after installation without changing
the fingerprint. Changes to runtime objects, such as triggers on
runtime tables, are checked. An installation without the recorded definition
requires an empty schema initialized with this release.

Foreign keys to installed tables from tables added after installation are refused.
Runtime columns, defaults and checks cannot depend on user-defined types
(including domains), functions or operators. Aggregate routines in the
runtime schema are refused. Installed runtime functions use a fixed
`pg_catalog, pg_temp` search path.

Use separate PostgreSQL roles for admission, execution, and schema ownership.
The admission login can insert initial queued Runs and can cancel or erase
existing Runs through narrowly scoped functions. The database derives lifecycle
fields for those operations. The trusted worker role can write execution
outcomes. A compromised admission login can still cancel or erase Runs. The
service authenticates and authorizes its callers before invoking those operations.

### Trusted host DDL

A host that adds tables, constraints, functions or triggers to the runtime
installs them with `runtrell_service::Store::initialize_with_schema`. Runtime,
service and host DDL run in one transaction, and `{{schema}}` in the host DDL is
replaced with the quoted schema name. The host DDL and the resulting catalog are
part of the recorded definition. `initialize_with_schema`,
`connect_with_schema`, `connect_trusted_with_schema` and `verify_schema` refuse
another host DDL, and every start refuses drift of a host object installed this
way. `initialize` and `connect` are the same calls with no host DDL.
`PgStore::initialize` and `PgStore::connect` attach to the runtime of any
installation. They verify the whole recorded catalog but do not compare the
host DDL text. The rules above for column types, expressions, aggregates and
`PUBLIC` `SECURITY DEFINER` functions apply to host objects too, so a host
revokes `PUBLIC` execution from its `SECURITY DEFINER` functions, trigger
functions included.

The installation records which relations and routines belong to the runtime and
service. The admission privilege check protects those. It also rejects writes on
any view or relation with a rule that uses one of those relations, because
PostgreSQL applies such access with the owner's rights. Privileges on other host
objects are accepted. The host remains responsible for what its objects do with
the owner's rights:

- trigger functions, on runtime tables (they run for every write, including
  those of `admit_run` and `cancel_run`) and on host tables that a restricted
  login can write, in particular `SECURITY DEFINER` ones;
- `SECURITY DEFINER` functions that it grants to a restricted login;
- what views let a login read;
- host DDL that changes runtime objects, such as a referential action on a
  runtime table that follows writes to a host table.

Schema `CREATE`, ownership of any relation or routine in the schema, elevated
role attributes and roles reachable by `SET ROLE` are rejected for host objects
as well.

A host whose own admission process writes runtime state, for example one that
embeds `PgStore` next to the service, opens the service with
`Store::connect_trusted_with_schema`. That call does not check the privileges of
the login, and the host is responsible for confining it.

Open the execution service with `runtrell_service::Store::connect` using the
admission login. Hosts using `PgStore` for admission call
`verify_admission_privileges` at startup. The check rejects direct Run and
journal writes, broad privileges on the installed schema, and privileges
inherited or accessible through role changes. Use the same restricted login
for every connection in the pool. Run owner initialization separately.

| Condition | Result |
|---|---|
| The schema, `schema_config` table or config row is missing | `NotFound` |
| Missing schema `USAGE` or `schema_config` `SELECT` | `PermissionDenied` |
| The recorded definition is absent or differs from the release, the supplied host DDL or the catalog | `Unsupported("postgres schema")` |
| Runtime schema contains an aggregate routine or a column, default or check depends on a user-defined type, function or operator | `Unsupported` with the reason |
| Supplied capacity differs from stored capacity | `Conflict` |
| Invalid schema identifier or permit-backed capacity above `bigint` | `Invalid` before SQL execution |

`connect` requires only these two privileges. CREATE, ALTER, ownership, and superuser access are unnecessary.

- `USAGE` on the target schema
- `SELECT` on `<schema>.schema_config`

Subsequent operations require privileges on their tables. For example, `get` needs `SELECT` on `runs`, mutations need the applicable `INSERT` and `UPDATE`, and permit acquisition needs `SELECT`, `INSERT`, and `UPDATE` on `capacity_slots` because tenant and Run permits are seeded on demand. Grant the operator role only permissions required for its commands. `tests/connect.rs` checks on real PostgreSQL that after owner initialization a dedicated LOGIN role without CREATE, ALTER, or ownership can connect, that schema configuration, capacity, and DDL are unaffected, and that mismatches are rejected.

### Service wait privileges

An `AFTER UPDATE` trigger clears capacity wait fields on the Run's first terminal
transition, in the same transaction and for the same tenant and Run. This
covers cancellation and deadline expiry, including an unleased Run.
The API authorizes the tenant, principal and request source before cancellation.
An API that only admits, reads and cancels service Runs needs no direct
`UPDATE` on `service_runs` or `EXECUTE` on either wait function.
Both `initialize` and `connect` reject `PUBLIC` execution privileges on any
`SECURITY DEFINER` routine in the runtime schema.

### Execution-service database roles

Initialize the schema as its owner. Use separate logins for admission, workers
and the payload executor. Grants can go directly to a login or through
membership. The admission service rejects write access to runtime tables and
unexpected access to privileged functions, including grants usable through
inheritance or `SET ROLE`. Revoke previous grants before applying this matrix.

`admit_run` derives the tenant and principal from the authenticated service's
specification. It issues the Run ID and records the registration, queue entries
and initial event atomically. Replays with the same tenant, principal, source,
key and digest return the original ID, including at capacity. The database
serializes new admissions and applies global, tenant and principal limits.
Canceled Runs awaiting their configured transcript purge count toward these
limits until the purge is recorded or the Run is scrubbed by erasure.
The admission function checks the JSON shape and numeric bounds of both the
requested and effective runtime specifications, including nested types. An
integer field requires an integer in the persisted JSON representation.
Each specification allows up to 127 nested JSON containers, including the
specification object itself. Arbitrary JSON numbers must round to a finite
binary64 value when read by the runtime.
Invalid specifications fail with SQLSTATE `22023` before the Run is inserted.
A holder of the admission login can cause real submissions, cancellations and
erasure requests on behalf of a Run owner. The service authenticates that owner.
Admission can read status columns and events. Specification bodies and ownership
bindings are available through the result and admission functions for an exact
tenant, Run, principal and source. Direct reads of payload columns, including
through dependent views, are rejected when the restricted service connects.

`cancel_run` checks the registered tenant, Run, principal and source. It locks
the Run tree and its attempt records before deriving cleanup requirements.
Budget account creation can insert only a new account with empty accounting
counters. The account lock function locks its ancestor chain in account ID order.
`request_service_erasure` checks the same ownership binding and stores the
terminal Run tree in `run_erasure_requests`. A trusted worker calls
`PgStore::stage_erasure` to fence the tree and scrub the SQL copies. A payload
executor calls `PgStore::erase_staged_payloads` with the root and all external
payload backends. It reads the saved list, deletes the payloads and passes the
same list to `finish_run_erasure`. The function also checks the stored SQL
copies, including attempt request fields, all result copies and the redactable
fields of owner receipts. New Run or attempt columns must be classified in
this check before a staged erasure can complete. A Provider ambiguity retains
its reason and an erased diagnostic marker.
Hosts with SQL payloads can enforce their deletion as part of the marker update.
The payload executor reports deletion from any external store. Retry an incomplete request with the same root. The erasure marker
becomes `pending` when SQL scrubbing is staged and `done` after payload deletion.

If a saved specification is unreadable, dispatch logs the Run ID. It can close
the Run and release the queue and Run permits after locking the row and
confirming that delivery, stop, cleanup and settlement are resolved, any
attempts are settled without outstanding evidence, and any executions are
reclaimed. A child Run or a permit other than the Run's lifetime permit blocks
closure. Closure preserves accounting records. When the failure policy calls for a
transcript purge, dispatch applies the same purge as normal terminal writes.
If the purge cannot commit, subsequent scans retry it independently of Run
capacity.

Workers are trusted to write execution and accounting state within the schema.
The worker changes an admitted attempt request through a checked function for
preparation, re-admission or redaction. Database triggers fence writes to erased
Runs and their stored copies under the owning Run lock.

Worker IDs and generations distinguish concurrent claims. Use separate schemas
for workers that must be isolated from each other.

#### Table, view and sequence privileges

The owner has all object privileges. `-` denotes no privilege.
Abbreviations are S (SELECT), I (INSERT), U (UPDATE), D (DELETE) and
USAGE (sequence usage). Parentheses restrict a grant to the listed columns.

| Object | Admission | Worker | Payload executor | Owner |
|---|---|---|---|---|
| schema_config | S | S | S | all |
| runs | - | S,I(handle spec request_spec service_root schema revision sequence owner generation state checkpoint cancel stop cleanup settlement settlement_retry delivery output receipt completion phase transcript_purge request_fingerprint),U(handle spec request_spec service_root schema revision sequence owner generation state checkpoint cancel stop cleanup settlement settlement_retry delivery output receipt completion phase transcript_purge) | - | all |
| sessions | - | S,I,U | - | all |
| budget_accounts | - | S,I,U | - | all |
| attempts | - | S,I,U(state result control_result usage_receipt settled unknown_usage send_generation send_worker send_count replay_proof_generation created_at finished_at usage_observations unsettled_result lookup_failure recovery retired approvals superseded_by_outcome_retry body_admission releases accepted_external_id) | - | all |
| attempt_accounts | - | S,I,D | - | all |
| budget_entries | - | S | - | all |
| slots | - | S,I,U,D | - | all |
| queue_tenants | - | S,I,U | - | all |
| queue_entries | - | S,I,U,D | - | all |
| queue_entries_position_seq | - | USAGE | - | all |
| capacity_slots | - | S,I,U(holder) | - | all |
| late_results | - | S,I,U,D | - | all |
| queue_policy | - | S,U | - | all |
| executions | - | S,I,U,D | - | all |
| owner_receipts | - | S,I,U(receipt) | - | all |
| allowance_periods | - | S,I,U(consumed) | - | all |
| allowance_receipts | - | S,I | - | all |
| service_runs | - | S,I(tenant run_id source ready_at),U(last_claim takeovers ready_at yield_revision capacity_scopes capacity_deadline) | - | all |
| service_runs_position_seq | - | USAGE | - | all |
| service_admission_gate | - | - | - | all |
| run_erasure_requests | - | S | - | all |
| service_admissions | - | - | - | all |
| service_events | - | - | - | all |

#### Function execute privileges

The owner can execute all functions. The projection, retained-effect and
receipt-redaction helpers and the receipt immutability trigger have public
execution access. The retained-effect helper reads through the caller's table
privileges. PostgreSQL invokes trigger functions through installed triggers.

| Function | Admission | Worker | Payload executor | Owner |
|---|---|---|---|---|
| erase_svg_reported | yes | yes | yes | yes |
| erase_receipt_payload | yes | yes | yes | yes |
| immutable_owner_receipt | yes | yes | yes | yes |
| set_service_capacity_wait | - | yes | - | yes |
| clear_terminal_service_wait | - | - | - | yes |
| service_run_spec_valid | - | - | - | yes |
| create_budget_account | - | yes | - | yes |
| lock_budget_account | - | yes | - | yes |
| run_has_retained_effects | yes | yes | yes | yes |
| guard_erased_run_write | - | - | - | yes |
| update_attempt_request | - | yes | - | yes |
| create_service_run | - | - | - | yes |
| lock_run_tree | - | - | - | yes |
| request_run_erasure | - | - | - | yes |
| lock_erasure_targets | - | yes | - | yes |
| stage_run_erasure | - | yes | - | yes |
| ready_erasure_targets | - | - | yes | yes |
| run_erasure_copies_absent | - | - | - | yes |
| erased_run_spec_is_scrubbed | - | - | - | yes |
| erased_usage_is_scrubbed | - | - | - | yes |
| erased_attempt_is_scrubbed | - | - | - | yes |
| unresolved_restore_runs | - | - | - | yes |
| finish_run_erasure | - | - | yes | yes |
| service_snapshot | yes | yes | yes | yes |
| service_record_event | - | - | - | yes |
| admit_run | yes | - | - | yes |
| owned_service_admission | yes | - | - | yes |
| owned_service_result_run | yes | - | - | yes |
| owned_service_events | yes | - | - | yes |
| owns_service_run | - | - | - | yes |
| request_service_erasure | yes | - | - | yes |
| clear_run_spec_transcript | - | - | - | yes |
| cancel_run_tree | - | - | - | yes |
| cancel_run | yes | - | - | yes |

#### Admission grants

```sql
GRANT USAGE ON SCHEMA runtime TO runtime_api;
GRANT SELECT ON runtime.schema_config TO runtime_api;
GRANT EXECUTE ON FUNCTION
    runtime.admit_run(jsonb,jsonb,text,text,text,text,text,text,numeric),
    runtime.cancel_run(text,text,text,text),
    runtime.owned_service_admission(text,text,text,text),
    runtime.owned_service_result_run(text,text,text,text),
    runtime.owned_service_events(text,text,text,text,bigint),
    runtime.request_service_erasure(text,text,text,text) TO runtime_api;
```

#### Worker grants

```sql
GRANT USAGE ON SCHEMA runtime TO runtime_worker;
GRANT SELECT ON runtime.schema_config, runtime.budget_entries TO runtime_worker;
GRANT SELECT,
    INSERT (handle, spec, request_spec, service_root, schema, revision, sequence, owner,
        generation, state, checkpoint, cancel, stop, cleanup, settlement, settlement_retry,
        delivery, output, receipt, completion, phase, transcript_purge, request_fingerprint),
    UPDATE (handle, spec, request_spec, service_root, schema, revision, sequence, owner,
        generation, state, checkpoint, cancel, stop, cleanup, settlement, settlement_retry,
        delivery, output, receipt, completion, phase, transcript_purge)
    ON runtime.runs TO runtime_worker;
GRANT SELECT, INSERT, UPDATE ON runtime.sessions, runtime.budget_accounts,
    runtime.queue_tenants TO runtime_worker;
GRANT SELECT, INSERT,
    UPDATE (state, result, control_result, usage_receipt, settled, unknown_usage, send_generation,
        send_worker, send_count, replay_proof_generation, created_at, finished_at, usage_observations,
        unsettled_result, lookup_failure, recovery, retired, approvals, superseded_by_outcome_retry,
        body_admission, releases, accepted_external_id)
    ON runtime.attempts TO runtime_worker;
GRANT SELECT, INSERT, UPDATE, DELETE ON runtime.slots, runtime.queue_entries,
    runtime.late_results, runtime.executions TO runtime_worker;
GRANT SELECT, INSERT, DELETE ON runtime.attempt_accounts TO runtime_worker;
GRANT SELECT, UPDATE ON runtime.queue_policy TO runtime_worker;
GRANT SELECT, INSERT, UPDATE (holder) ON runtime.capacity_slots TO runtime_worker;
GRANT SELECT, INSERT, UPDATE (receipt) ON runtime.owner_receipts TO runtime_worker;
GRANT SELECT, INSERT, UPDATE (consumed) ON runtime.allowance_periods TO runtime_worker;
GRANT SELECT, INSERT ON runtime.allowance_receipts TO runtime_worker;
GRANT SELECT, INSERT (tenant, run_id, source, ready_at),
    UPDATE (last_claim, takeovers, ready_at, yield_revision, capacity_scopes, capacity_deadline)
    ON runtime.service_runs TO runtime_worker;
GRANT USAGE ON SEQUENCE runtime.queue_entries_position_seq, runtime.service_runs_position_seq
    TO runtime_worker;
GRANT EXECUTE ON FUNCTION runtime.set_service_capacity_wait(text,text,text,numeric,numeric,jsonb,numeric),
    runtime.create_budget_account(text,text,text,jsonb,jsonb),
    runtime.lock_budget_account(text,text),
    runtime.update_attempt_request(text,jsonb) TO runtime_worker;
GRANT SELECT ON runtime.run_erasure_requests TO runtime_worker;
GRANT EXECUTE ON FUNCTION runtime.lock_erasure_targets(text,text),
    runtime.stage_run_erasure(text,text,jsonb) TO runtime_worker;
```

#### Payload executor grants

```sql
GRANT USAGE ON SCHEMA runtime TO runtime_eraser;
GRANT SELECT ON runtime.schema_config TO runtime_eraser;
GRANT EXECUTE ON FUNCTION runtime.ready_erasure_targets(text,text),
    runtime.finish_run_erasure(text,text,jsonb) TO runtime_eraser;
```

## Schema and query scope

| Table | Authoritative data and indexes |
|---|---|
| executions | Owning Run and operation composite PK, pinned request and Workspace input JSONB, numeric revision, cancellation intent, latest observation, per-resource conditions and receipts, and reclamation status. Partial index for unreclaimed rows |
| schema_config | Configured capacity and definition metadata in the table comment. Normal updates do not lock this row. `initialize` can change capacity |
| runs | Original `request_spec` before inherited deadline, effective spec, per-Run revision, generation, owner and lease, checkpoint, terminal, stop, reclamation, settlement, delivery, and receipt state. Tenant/ID PK, unique tenant/principal/request key, parent index, and unfinished Session sequence index |
| sessions | Unique tenant/Session key, admission sequence, and `context_revision` |
| attempts | Stable attempt ID, intent and request, send generation and count, result, external ID, usage observations, and `unsettled_result`. Unique Run/operation key/attempt, direct Run FK, and unsettled Run index. A logical operation can have multiple paid attempts |
| budget_accounts | Parent account, limit, reserved and used `Amount`, unknown count, exhaustion, and delivered warning thresholds per token and cost axis |
| attempt_accounts | One attribution row per distinct reserved account, including the Run account, selected shared accounts, and all their ancestors. The composite primary key and foreign keys preserve the association, and the account index supports account-level lookup. |
| budget_entries (view) | Joins attribution rows with attempts to report reserved amounts, usage, and settlement state. Read current balances from `budget_accounts`. |
| slots | Holder key, kind, tenant, and Run. Unique key and Run/kind lookup index |
| capacity_slots | Finite permits by scope and ordinal, with holder. Global, tenant, and Run scopes per operation kind and global and tenant queue scopes. Partial free-permit index and holder index |
| queue_entries | Stable key, insertion sequence, tenant, priority, and deadline. Indexes for tenant/priority/order and deadline |
| queue_tenants / queue_policy | Tenant candidates, last tenant, and consecutive priority selections. Used for dispatch ordering |
| late_results | Observations keyed by attempt, stale generation, worker, and digest, with time, result, and rejection status |
| attempts.recovery | `settle_recovered` audit evidence, including prior usage, pricing, new usage, amount, and time. JSONB or NULL |
| attempts.superseded_by_outcome_retry | Separates settlement of an unknown attempt from selection of the logical result. |

Unreleased attempts carry their reservation generation and fixed preparation
limit in `attempts.body_admission`. The first body release and zero-usage
settlement use the same Run and attempt locks. An expiry sweep rechecks eligible
rows under those locks before returning account reservations and slot permits.
Claim takeover and service handoff also settle unreleased attempts under the
Run lock.

Entity-specific columns replace the single `records(kind,key,data)` ledger for revisions, generations, sequences, times, and state. Structured specs, checkpoints, messages, requests, results, and `Amount` use JSONB. Generated columns project tenant, admission key, Session, parent, and owner from their authoritative values.

Updates are scoped to the target Run. Dispatch and observation read the target
attempt. Reservation reads the attempts for the logical operation. Recording
results reads the target and the Run's unsettled attempts. Finalization and
listing read the Run's attempts. Budget updates read the accounts participating
in the transition. Session checks read the session and at most one earlier
unfinished Run. Cancellation propagation reads the target subtree.
`queue_len`, `slot_count`, and `recovery_candidates` explicitly query across Runs.

## Lock order

1. Take an admission-identity advisory lock for start or child admission.
2. Lock participating Session rows for new work or finalization. Child admission locks the parent and child Sessions in ascending ID order.
3. Lock each target Run with `FOR UPDATE`. Cancellation, deadline or budget termination, and propagation of unsuccessful phased-parent termination lock from parent to child. Each child lookup follows its parent's lock acquisition. Child admission also locks the parent, preventing gaps in subtree discovery.
4. Lock the participating budget accounts with one `SELECT … FOR UPDATE` in
   ascending account ID order. New reservations expand account chains through
   immutable parent links. Settlement uses the account IDs stored on the attempts.
5. Lock affected slots, queue entries, and capacity permits. Direct slot operations also take an advisory lock scoped to the slot key.

Checkpoint and renewal need no account or capacity locks. Runs share no global update lock. `initialize` uses the schema advisory lock only for DDL initialization. `connect` takes no advisory lock.

Capacity allocation takes free permits in global, tenant, and Run order using
`FOR UPDATE SKIP LOCKED`. If it finds none, it waits up to the lock timeout
of five seconds for a locked free permit. If none is available after waiting,
allocation returns `Backpressure`. SQL and timeout failures follow the
classification above. Failed updates roll back partial allocations before
returning. Allocation does not wait for occupied permits or shared counters.
Initialization creates the global permits. Tenant and Run permits are created
only for the required scope. Release locks the holder's permits in scope and
ordinal order. Lease expiration alone does not release permits.

Expired and regular entries are selected with `FOR UPDATE SKIP LOCKED`. Standard dispatch also takes the dedicated `queue_policy` row with `SKIP LOCKED` to preserve tenant round-robin and the cross-tenant streak of priority selections. Dispatch returns `None` while another dispatcher holds that row, and workers can poll again. Only queue ordering is serialized in a short transaction. Run updates, admission, budgets, and slot operations skip that row. An entry locked by another transaction does not prevent selection of other free entries.

## Transaction and persistence boundaries

| Boundary | Committed together |
|---|---|
| Admission | Request equivalence, Run, Session sequence, bounded queue, and permit |
| Child admission | Parent claim fence, pinned input equivalence, and cancellation, terminal, deadline, Session, tenant, and account checks for new children. Child Run, queue and permit, ChildRun slot, and accepted parent result containing child ID. Reuses start in the same transaction with no external send |
| Claim | Owner, generation and lease, Run revision, active slot, and queue removal |
| Renew | Current owner, generation, and expiry checks under the Run lock, followed by extension of only `lease_until`. Returns `Released` if a same-claim phase seal can be verified. Run revision is preserved |
| Begin | Current owner, cancellation, deadline and Session checks, reservations for all ancestors, attempt intent, attribution, and kind-specific slot |
| `mark_pending_send` | Current owner and new-work fences, send generation and count, and replay guarantee generation, scope, and expiry |
| Result | Idempotent matching settlement, conflicting settlement rejection, result and usage, ancestor settlement and unknown state, slot release, and delivery state |
| Wait | Waiting state and release of the parent's active Run slot and permit. ChildRun and paid operation slots and unsettled reservations remain held |
| Checkpoint | Schema validation, Run revision CAS, history, and cursor |
| Finalize | Open-operation, budget, receipt, hash, basis, configuration, and validator version checks, then Session context, completion, output, and Run terminal state |
| Cancellation and reclamation | Descendant propagation, queue removal, and separate cancellation, stop, and cleanup state. Unsettled reservations remain held |

Parent policy authorization runs outside the transaction. `admit_child` distinguishes new admission from lookup of existing requests. Settlement after cancellation or expiry continues under the owner fence. A phased parent can admit or look up children only in an open phase. A child cannot use an ancestor's Session. Ancestor Session and parent relationships are immutable, permitting reads without acquiring ancestor locks in reverse order.

Database transactions close before external model or tool I/O.
`synchronous_commit=on` requires WAL flush before a successful write response.
Use the stable operation identity to look up the outcome of an ambiguous
connection or COMMIT failure. The store does not automatically replay writes.
Write transactions for the ControlStore and ExecutionLedger default to a
five-second lock timeout and a 30-second statement timeout. The host can set
`runtrell.write_lock_timeout` and `runtrell.write_statement_timeout` on its
PostgreSQL session or in the surrounding host transaction. These settings take
PostgreSQL timeout values, for example `'1min'`.
Disk loss, asynchronous failover and exactly-once effects against arbitrary
external APIs remain outside the storage contract.

`record` and `observe_result` from a stale owner durably append to `late_results` and return `OwnershipLost` without changing balances, slots, or success state. Reservation closure reads unreviewed observations under the Run lock. The current claim holder can reconcile a verified result through `record` or reject an observation using `reject_late_result`. Recovery also finds terminal Runs with remaining slots, incomplete cleanup, or unsettled attempts.

If `observe_result` saves a complete Applied or Failed result after verifying current ownership and Run/attempt attribution, dispatch and reconciliation reuse it before lookup. Completeness depends on the pinned request price and quantities and measured usage. Invalid usage is retained as evidence but cannot settle the attempt. Later valid lookup evidence can complete it. Different observations or records cannot replace a complete result, and `proven_unsent` and `mark_pending_send` reject resending it. Only `record` under a revalidated claim and permission settles all ancestors once. Stale `late_results` follow their separate reconciliation path. The DB and ControlStore are trusted, including DB administration.

Current-owner result writes and observations compare evidence while holding the
attempt write lock. A stale lookup cannot downgrade saved evidence. Valid
operation-boundary evidence from an old owner can be appended after settlement
or while the current owner prepares a replay of the same attempt. The append
checks the operation and attempt binding and leaves the ledger intact.
Migration 0013 records the worker on send admission. A delayed accounting-only
receipt can be retained by the worker and generation that released the latest
send while the attempt remains open. The current owner settles that receipt.

The settled result is authoritative. Settlement clears redundant usage
observations and unsettled results. Pending attempts retain partial evidence
across later unknown or accepted observations. The host controls late-result
retention. The `attempt_accounts` rows are inserted in the reservation transaction
for the effective account set and remain through send, recovery, and settlement.
Only the admission of an attempt that its worker released unsent may replace
them, when the shared account selection differs; workers need DELETE on
`attempt_accounts` for that.
Their foreign keys prevent removing referenced attempts or accounts. The Run
and parent-account foreign keys also remain in force. The API keeps the Run
account and account parents fixed. Use `account` or `lock_account_in` for
current balances.
`budget_entries` can report `settled = true` with SQL `NULL` usage for a
replaced attempt settled at its reservation. For reconciliation, attribute
the original reserved tokens, cost, and quantities to each saved account as
used. The view records the absence of a provider usage receipt.

## Validation and performance measurement

The benchmark baseline included 51 shared tests each on Memory and PostgreSQL and 17 existing PostgreSQL-specific tests. Six additions exercised independent Run locks, independent account and permit locks, ancestor reservations across 48 Runs, queue pulls by 16 workers, throughput, and tenant rotation and priority ordering after reopen.

The dedicated PostgreSQL 18.6 benchmark used 24 Runs with 20 renewals each, 480 updates per condition, at concurrency 1, 8, and 24. It measured that environment only. Large long-lived ledgers, DB kill, disk failure, and asynchronous failover were outside this run. Permit rows scale with configured capacity and used scopes. Idle tenant and Run permit rows have no garbage collector.

Normal tests verify the number of renewals, claim identities and lease
deadlines. To compare worker throughput, run the dedicated benchmark below or
run the opt-in one-worker versus two-worker comparison on an idle test host.

```sh
cargo test -p runtrell-postgres --locked --test service_queue -- \
  --exact two_workers_finish_the_same_batch_faster_when_run_slots_limit --ignored --nocapture
```

### Results from 2026-10-25

The dedicated database passed all 102 shared Memory and PostgreSQL cases (51 each, 89.03 seconds) and all 24 PostgreSQL-specific cases. Workspace totals were 609 passed, zero failed, and one ignored real-isolation case. Build, Clippy, formatting, hashes, and `cargo package --list --allow-dirty` passed. The historical hash check verified headers and baseline evidence for 87 adopted files. It checked zero upstream source hashes because `RIG_SNAPSHOT` was unset. Package metadata warnings remained.

With 48 simultaneous reservations, 20 succeeded and 28 returned `ReservationDenied`, holding the shared limit at 400/400. While another transaction held an independent Run row, a different tenant renewed within one second. While an independent account and occupied global permit were locked, another tenant began within one second. Sixteen workers claimed 64 unique queue entries, with no duplicates or leftovers.

Isolated throughput test results for 24 Runs, 20 renewals each, and 480 updates per condition.

| Concurrency | Updates | Elapsed ms | Updates/sec |
|---:|---:|---:|---:|
| 1 | 480 | 3567.939 | 134.53 |
| 8 | 480 | 1025.180 | 468.21 |
| 24 | 480 | 596.839 | 804.24 |

These figures describe the selected test and can differ when the full suite runs concurrently. The benchmark did not isolate all database or process load and establishes no production SLO.

## 2e: Durable ExecutionLedger

PgStore implements `ExecutionStore` and supplies its own `ExecutionLedger` from the same database and schema that store Runs and reservations. `0001.sql` creates `executions`. The ledger commits intent before external acquisition, independently of RunStore and OperationStore writes. If Sandbox admission and reservation committed but intent persistence did not, use the original operation identity to reconcile. Business success and settlement need their own receipts.

Owner, `context_operation`, and request are immutable. Indexed generated owner columns support tenant and Run lookup without loading all records. Insert is idempotent only for equal requests with the same primary key. CAS locks the target row and uses the shared `ExecutionRecord::advance` logic to verify revision, cancellation, observations, and the resource conditions and receipts. The transaction computes `reclaimed` from resources. `pending()` can query a partial index for unreclaimed rows. `resources` holds release conditions and confirmation, and `observation` holds the latest backend and cost evidence. Cancellation alone releases nothing.

Ledger writes use `synchronous_commit=on` and the
[write transaction timeouts](#transaction-and-persistence-boundaries).
SQL failures and unknown COMMIT outcomes return classified storage errors.
Look up the result using the original identity.
The SQL fault-injection hook also applies to ledger inserts and CAS writes.
The ledger is an independent host contract without foreign keys to Runs or
attempts. The host binds the Run and operation and must authorize the claim
separately from ledger operations.

Memory and PostgreSQL share six contract cases covering pinned input and identity, CAS and cancellation, resource receipts, idempotent recovery with a new client, registry loss, and request matching and settlement after dispatch recreation. PostgreSQL also checks rollback on SQL insert or CAS failure and that concurrent same-revision CAS has one winner. See [execution](execution.md) for backend rediscovery. Recreating PgStore leaves a lost ProcessBackend registry unavailable.

## Budget and admission policy

PostgreSQL stores account policy, extra quantity reservations and usage, and
delivered warnings in JSONB columns on `budget_accounts`. A new reservation
locks the Run and selected shared account chains in account ID order, then
saves the effective set in `attempt_accounts` with the intent and balances.
The driver supplies PostgreSQL wall time to the account selector. The store
samples the same clock again with the reservation locks held, so crossing a
period boundary while waiting for locks rolls back the reservation and its
permits. Budget and capacity refusals, including unknown usage, also trigger
reselection if the window has expired. Attempt and lease timestamps use the
runtime clock. Release and settlement lock the stored accounts in the same order. Successful
replacement settlement can also lock the original attempt's accounts.
Run policy lives in the spec. Priority and fairness weight live in
`queue_entries.scheduling`. The scheduler uses the same `budget::queue_index`
as the memory store. Initialize the runtime in an empty schema.

## Host-owned transaction

`lock_account_in`、`start_in`、`admit_child_in`、`create_account_in`、`create_account_with_policy_in`、`terminate_in`、
`lock_account_in`, `start_in`, `admit_child_in`, `create_account_in`, `create_account_with_policy_in`, `terminate_in`, and `finalize_in` can join `&mut sqlx::Transaction<'_, Postgres>`. Use `RunSpec.account` to select an existing account and `RunSpec.parent` for parentage. Independent later Runs can share the account. An identical admission under the same key returns the same Run. A differing request returns `Conflict`. The store compares the original `request_spec` before applying inherited deadlines so the original child request can be replayed. `admit_child_in(tx, claim, operation_key, spec, now)` applies the normal parent fence, pinned input comparison, slot reservation, and parent operation update inside one savepoint. It pins the input digest on the parent's ChildRun operation and stores the effective admission spec on the child's `request_spec`. Admission identity uses a JSON tuple of parent Run ID, stored operation key, and original request key. For phased parents, the stored key includes the phase. These APIs share transitions, locks, and persistence with the trait methods.

The host can issue its own SQL in the same transaction and then commits or rolls it back. A successful API call stages writes until commit. On failure, its savepoint rolls back partial updates. The host rolls back the outer transaction if any part of its workflow fails. Outer rollback discards staged accounts, Runs, queue, and permit changes before reservations or external I/O start. `terminate_in` follows the unsuccessful termination contract, and `finalize_in` requires the established conditions for validated success.

Use an initialized store for the same database and namespace and a normal READ COMMITTED transaction. Follow the lock order throughout. The API sets `synchronous_commit=on`, `lock_timeout=5s`, and `statement_timeout=30s`. Keep those settings through commit and close the transaction before external I/O.

`lock_account_in(tx, tenant, id)` locks the target and every ancestor with `FOR UPDATE` in account ID order, returning the target Account with tenant, persisted explicit policy, limits, and current balances. A tenant mismatch returns `PermissionDenied`, and absence returns `NotFound`. Locks remain until outer commit or rollback.

Transactions modifying existing Runs follow Session, Run, then account lock order. Lock the existing Run before locking accounts for operations such as `finalize_in`. If an account is locked before `start_in`, admit only an independent Run that needs no existing parent or Session lock. The same transaction can use its own uncommitted new account or Run. Keep additional account hierarchies in lock order.

`child_restart_across_processes` calls standard `spawn_child` and `admit_child_in`, then uses SIGKILL from another process while the outer transaction holds uncommitted child, parent operation, queue, and slot writes. Acquisition of the parent row lock proves rollback is complete, and the test checks for partial remnants. It also kills after commit before reply, and after child success before parent join, adoption, and settlement. Independent processes and pools recover the same child ID, saved completion, one parent finalization, and paid settlement for both Runs. Synchronization uses database evidence.

## Local test database reclamation (2026-10-27)

See [local validation](../../README.md#local-validation) for ownership, setup, reclamation, environment, and the 18 validation commands. The baseline was `cb9b22c` with Rust 1.98.0, PostgreSQL 18, and local `/dev/shm=1 GiB`. All 18 commands succeeded. Two additional test repeats brought the total to 20 successful invocations. Formatting and default and feature workspace Clippy passed after the final runner change.

Workspace tests ran in default, features, default, features order.

| Checkpoint | Maintenance DB schemas | Client connections including observer | Suite-owned DBs remaining | libtest passed / failed / ignored |
|---|---:|---:|---:|---|
| Before | 323 | 1 | 0 | — |
| Default 1 | 325 | 18 | 0 | 816 / 0 / 12 |
| Features 1 | 324 | 9 | 0 | 881 / 0 / 13 |
| Default 2 | 323 | 1 | 0 | 816 / 0 / 12 |
| Features 2 | 323 | 9 | 0 | 881 / 0 / 13 |

Other jobs on the shared server contributed to total schema and connection changes. Every suite ended with zero owned databases and zero connections to those databases, and the original schema names were preserved. The same 11 containers and 34 volumes were present before and after. Libtest totals include child output and overlapping feature runs. The 1,697 successes per pair and 3,394 across both pairs are invocation totals. Unique test identities were not counted, and ignored isolation tests are excluded from passing totals.

Separate probes ran normal exit, ordinary failure, and SIGABRT twice each and reclaimed all owned databases. A Rust panic returned 101 and left no database. After killing only the runner with SIGKILL, a later invocation protected the live child's database. It reclaimed it after the child was also killed. The runner preserved other active suites, matching-prefix databases lacking ownership, and intents for another endpoint. It recovered both a complete intent with an uncommented database and an intent before creation. These probes cover process stops around database creation.


### Runner regression tests

CI explicitly runs `cargo test -p runtrell-postgres --locked --example test_db_runner` after building the runner. The [runner test module](../../crates/runtrell-postgres/examples/test_db_runner/tests.rs) verifies the following behavior separately from the historical manual probes.

| Behavior | Test and checks |
|---|---|
| Exact ownership marker | `accepts_only_exact_ownership_marker` accepts only a complete match and rejects other formats |
| Relative target directory | `entrypoint_resolves_relative_target_from_crate_directory` resolves the repository-relative target from the crate working directory used by Cargo, without a database |
| Parent SIGKILL and surviving child | `live_child_survives_other_runner_then_sigkill_is_reclaimed` kills the runner, verifies another runner preserves the living child's DB, then reclaims the DB and intent after the child exits |
| Between CREATE and COMMENT | `creation_gap_requires_lock_and_exact_intent` creates an uncommented DB, preserves it during the creation lock or intent mismatch, and reclaims it on an exact match after lock release |
| Failure and active connections | `ordinary_failure_cleans_up_but_active_connection_reports_cleanup_failure` preserves child exit code 37 and reclaims when possible. Active connections yield cleanup failure and preserve the DB until a later invocation after disconnection |
| Foreign marker and owner | `foreign_marker_and_other_owner_are_preserved` tests both reclamation and the runner against dedicated fixtures. Only those fixtures are deleted afterward |

Database tests are serialized within the module. Child runners do not invoke Cargo. See [local validation](../../README.md#local-validation) for build order, Unix, and `CARGO_TARGET_DIR` requirements. Fixture names and comments identify test records. Reclamation checks endpoint, owner, advisory lock, process liveness, active connections, and intent. It leaves active sessions connected and does not use FORCE DROP.

Cargo starts these tests from the crate directory. The runner resolves relative `CARGO_TARGET_DIR` from the repository root so it can find the built binary from that entry point.

On 2026-10-27, a local run based on `4331b3a` passed all 18 documented commands plus the explicit runner test with six passes, zero failures, and zero ignored tests. It used macOS, Rust 1.98.0, disposable PostgreSQL 18.6, `CARGO_INCREMENTAL=0`, and a pinned Rig snapshot. A fresh checkout passed all six cases with absolute and relative `CARGO_TARGET_DIR`. A missing build produced an explicit failure. The relative-path regression test failed before the fix and passed with it. The run left no suite DB, dedicated role, or intent and preserved the existing maintenance DB schema list.

## Shared allowance ledger

`allowance_periods` stores the initial quantity and consumption for each
provider allowance, opaque scope and billing period. `allowance_receipts`
stores the amount allocated per receipt. All consumption of a period locks its
row and commits the balance and receipt together. For certified provider
settlement, the transaction locks the Run and budget accounts before debiting
the allowance, then commits the new receipt with the attempt and account
settlement. See the [worker grants](#worker-grants) for access to the ledger.

## Execution-service dispatch

`PgStore::start_service_in` registers service work in the host's admission
transaction. Pass the authenticated request source and namespace the existing
request key by source. A worker can claim registered Runs, including automatically
registered children. Use `PgStore::start_in` for applications that drive their
own Runs through the embedded runtime.

Start `run_worker` with a bounded control pool and give its handlers a separate
bounded pool. Use the same Unix-millisecond clock as the runtime. A wake
notification prompts a scan. Periodic scans also recover work when a notification
is missed or an owner expires. See the [worker grants](#worker-grants) for
dispatch privileges. A handler should reopen the shared state, apply its
authorization policy and use `Runtime::drive_claimed` for runtime steps. Return a
`WorkerYield` only after checkpoint and workspace changes are durable and any
outstanding external effects are recoverable. Acquire a `WorkerResources` permit
for each memory-intensive stage and retain it until the stage actually ends.

## Service benchmark

On Linux, start an isolated PostgreSQL 18 server with
`shared_preload_libraries=pg_stat_statements`. Use a disposable database whose
role can install the extension. Build the release test and run it with one
available CPU (CPU 0 in this example).

```sh
cargo test --release -p runtrell-postgres --locked --test service_queue --no-run
RUNTRELL_TEST_DATABASE_URL=postgres://localhost/runtrell_bench \
  taskset -c 0 cargo test --release -p runtrell-postgres --locked --test service_queue \
  --config 'target."cfg(unix)".runner=["env"]' -- \
  --exact benchmark::postgres_service_benchmark --ignored --nocapture
```

The default workload is 64 admitted Runs, one worker, a 100 ms fake model
delay, a three-second lease, and one settled model operation per Run. Set `RUNTRELL_BENCH_RUNS` to
change the workload. The timed window includes claims, lease renewal, model
dispatch and settlement, completion, and worker handoff. The control pool has
two connections and the handler pool has eight. Report several samples.

To measure wire round trips, pass the emitted test executable to
`cargo run -p xtask --locked -- postgres-round-trips /absolute/path/to/service_queue-HASH`.
Use a disposable PostgreSQL URL with host `127.0.0.1`. This measures the
server's `ReadyForQuery` replies for worker connections between counter
snapshots. It includes driver exchanges such as prepares and checkout pings.
Use the direct benchmark for timing comparisons since the proxy adds latency.

`pg_stat_statements` measures database SQL calls. The WAL delta covers the disposable cluster, so keep other traffic off it. Final
state and checkpoint sizes report stored payloads. SQLx acquire time includes
waiting for an available connection and its checkout checks. Worker CPU time
comes from the Linux scheduler for the single current-thread Tokio runtime.
