# On-demand execution in Runtrell (2e)

## rt-3h: Unconfirmed Linux stops and concurrent execution

The Linux supervisor waits up to the request's `stop_ms` for stop confirmation. Kill, empty-group check, or usage-read failure or timeout records `Unknown` / `STOP_UNCONFIRMED` with fsync while holding the operation lock. No receipts are issued for unconfirmed resources, including CPU and PID. Later `stop` calls recheck the same cgroup inode and join barrier. If writing fails, the existing state, such as Running, remains unreclaimed. The controller waits for all resource receipts.

Process spawning, cancellation and cgroup monitoring, kill, waiting for an empty group, usage reads, output collection, and record fsync run on blocking workers. Asynchronous process and pipe waits remain on Tokio. Locks are scoped to operations. Acquisition, start preparation, lookup, unmount, and deletion also use blocking workers. Unit tests cover these boundaries. They do not establish forced interruption of synchronous syscalls or performance improvements on Linux.

Lock contention alone cannot confirm `start`. After Ready is saved and acquisition closes its FD, another Run's child can temporarily retain the same open file description between fork and exec. When contention occurs in Ready, start retries asynchronously and applies the remaining wall budget and context deadline to preparation and the watchdog. Cancellation and expiry return errors and preserve reservations and receipts. Retries succeed idempotently only with durable Running, Collecting, stopped, or reclamation evidence. Acquiring and Unknown do not confirm start. After locking, start rereads the record to prevent duplicate execution. Unit tests reproduce contention with a duplicated FD and fake supervisor. The on-Linux concurrency test covers duplicate starts, immediate transitions, and exactly one output per Run. Stop remains subject to its original bound.

## Scope and acceptance criteria

Run admission and lookup allocate no execution environment. A code request enters existing dispatch as a Sandbox operation and reserves hierarchical budget and shared capacity first. ExecutionLedger separately records acquisition intent, pinned input, cancellation, stop, per-resource reclamation, and cost. The memory adapter shares state only within an instance. PgStore persists ledger updates on database COMMIT. Ledger durability and backend rediscovery are separate contracts.

Acquisition is idempotent under a stable operation key. Use that key to rediscover a lost reply. A resource acquired after cancellation is destroyed before it runs. An unconfirmed acquisition may still hold resources. The Sandbox operation remains Accepted or Unknown until execution results, stop, reclamation, and cost evidence are reconciled. Workspace copies merge using the input snapshot CAS in `DataStore.merge`. Failed collection preserves output without overwriting a newer workspace.

## Initial backends

Small trusted calculations and structural transforms use ordinary trusted Rust tools through common dispatch. Version 2e removed the 2d `RegisterBackend`, `Program::Registers`, `Instruction`, `evaluate`, and fuel. Requests that need CPU, RAM, or forced-stop guarantees beyond those of a shared process require a compatible isolated backend.

Lifecycle tests use `runtrell-testkit`'s `FakeExecutionBackend`, which simulates lost acquisition replies, delays before or after acquisition, running state, cleanup failure, and unknown costs without evaluating the program.

Untrusted code runs in a process backend. On macOS, sandbox-exec uses a deny-default profile with a read-only runtime, writable private scratch, no network, and no fork. On Linux, bubblewrap requires user, mount, PID, and network namespaces, private scratch, an explicit read-only runtime, and die-with-parent. The host supplies external tooling. Missing tools prevent startup. Container, VM, and cloud backends can implement the same contract.

Ubuntu 23.10 and later can deny capabilities inside unprivileged user namespaces (`kernel.apparmor_restrict_unprivileged_userns=1`). bubblewrap then fails before the program starts, for example with `loopback: Failed RTM_NEWADDR: Operation not permitted`. Load an AppArmor profile that allows `userns` for the bubblewrap executable. Do not turn the restriction off for the whole host, and do not run the payload without the network namespace.

## Enforcement capabilities

| Limit | macOS ProcessBackend | Linux ProcessBackend (limited configuration) |
|---|---|---|
| Isolation | Seatbelt deny-default permits the `(literal "/")` read needed by dyld, including the root directory listing. Child paths require separate rules | Bubblewrap namespaces, required for start |
| CPU | Helper `RLIMIT_CPU` with fork denied | Aggregate CPU requests rejected |
| RAM | Requests rejected because `RLIMIT_AS` is ineffective | Process-tree limits rejected |
| PID | Fork denied, one process | Quota requests rejected |
| Total disk | Quota requests rejected | Quota requests rejected |
| Per file | Requests rejected. Append exceeded the limit in testing | Helper `RLIMIT_FSIZE`, unverified on Linux |
| Wall time | Watchdog kills and waits, subject to host scheduling | Same watchdog, with namespace exit stopping descendants |
| Output | One third of the byte budget each for stdout, stderr, and collected files. Excess kills the process or prevents collection | Same |
| Network | Denied | Network namespace without external connectivity |

The wall watchdog depends on the host scheduler. Failed process startup never falls back to host execution. Linux jobs requiring aggregate CPU, RAM, PID, or disk limits need a cgroup or quota-capable backend.

## Resource ledger and credentials

CPU and PID require confirmed stop. Memory requires verified reclamation, including unmount and cgroup deletion for Linux tmpfs. Disk and Volume require deletion. ExternalCost is released by a cost receipt or, after physical reclamation, by [closing the attempt against its reservation and retained usage](api.md). The latter preserves the original cost observation. Dropping a future, expiry, or Run cancellation alone releases nothing. Environments are never reassigned across Runs. Backend and ledger state can be queried independently, and reconciliation after interrupted cleanup is idempotent.

Setup, dependency acquisition, and installers follow ordinary execution requirements, reservations, deadlines, and network policy. The initial backends deny network access and pass no credentials, stdin, or TTY. Interactive requests are rejected. A program that waits despite null stdin reaches its wall timeout. The child gets a cleared environment with private `HOME`, `TMPDIR`, and `PATH` values. There is no shared cache or API for passing broad tenant or administrator secrets.

## Execution and status lookup

1. The host calls `freeze_workspace` with authenticated `Access`, reads each file by revision, and rechecks the final snapshot before pinning the copy.
2. `Runtime.execute_backend` reserves a Sandbox intent, all ancestor budgets, and a shared slot. It saves an acquisition intent with a stable operation ID in ExecutionLedger before acquiring.
3. Before start, it rechecks cancellation, deadline, owner, and policy. If acquisition loses its reply, it looks up the same ID and starts the original Ready environment only after fencing.
4. The supervisor runs independently of the caller. State moves from Running to Collecting (process stopped, output pending), Stopped, Reclaiming, and Destroyed. Stop and disk release are distinct. The request and allowed helper, launcher, and executable hashes pin the code and runtime. Executable hashes are checked again before start.
5. Calling `execute_backend` again with the same request looks up, cleans up, and settles the original operation. Accepted or Unknown keeps slot and budget reservations until all resources qualify for release. A management worker finds incomplete rows with `ExecutionLedger.pending`.
6. Collect only logical input paths and explicit `output_paths`. Open every component with `NOFOLLOW`, check regular-file status, `nlink=1`, and byte limits, and record deletions in the manifest. Apply saved copies with `merge_process_copy` or host-generated changes with `merge_copy`, both using CAS. Execution, Workspace save, and Run success have separate receipts.

The initial backends wait in Ready and allocate one execution per operation, then destroy it. They do not pool idle environments. Use `Runtime.cancel_backend` for cancellation. Ordinary `Runtime.cancel` alone does not confirm physical Sandbox stop.

`acquire_ms`, `stop_ms`, and `cleanup_ms` bound acquisition, stop requests, and cleanup lookups. Acquisition also respects the original Run deadline. Timeouts return Unknown and retain reservations. Management reconciliation can continue without extending the original Run deadline or funding new work. Future timeouts cannot forcibly interrupt synchronous filesystem syscalls or an unavailable host scheduler.

The ProcessBackend mutex protects short state updates. Copying, command hashing, output collection, and directory removal run outside it so a file operation cannot serialize cancellation across Runs.

## Measured platform limits

Seatbelt forbids nested isolation in restricted macOS environments, returning `sandbox_apply: Operation not permitted`. The real isolation tests are marked ignored and require explicit execution on a suitable host.

With `RLIMIT_FSIZE=4096`, a single 8192-byte write stopped at 4096 bytes with SIGXFSZ. A finite probe with 512 appends of 64 bytes wrote 32768 bytes and exited successfully. macOS therefore rejects per-file limits. A separate busy-loop test with a one-second CPU limit and five-second wall watchdog stopped the loop.

`Runtime::execute_backend` and `Runtime::cancel_backend` obtain execution records from the runtime's `ExecutionStore`. Pass a clone of the runtime's store `Arc` to `ExecutionTool::new` for registered execution. The driver rejects a mismatched store before invoking, reconciling, or cancelling the tool.

Use `ExecutionStore::execution_ledger` to inspect or reconcile records through their owning store. The memory ledger shares the store's transaction lock. The PostgreSQL ledger uses the same database and schema as the Run store. Reservation settlement and transcript purge check those records for unreclaimed executions. See [PostgreSQL](postgres.md) for its transaction boundaries.

The ledger stores the owning Run, operation, pinned request including runtime and Workspace input, revision, cancellation request, latest observation, and per-resource release conditions and receipts. `pending()` returns unreclaimed rows. CAS rejects altered requests or conditions, rolled-back cancellation or receipts, different resource identities, and stale revisions.

## Backend rediscovery contract

A new backend client looks up by saved owner, operation, and runtime version and reconciles only after verifying the original resource and request. Lookup mechanics, resource generations, authority, and receipt evidence are backend-specific. A missing lookup or disconnect cannot establish absence, stop, or deletion. Recovery never allocates a replacement or reassigns an environment whose deletion remains unconfirmed.

Separate `FakeExecutionBackend` clients share a `FakeExecutionRegistry` as external inventory, allowing reclamation tests after recreating a management worker and backend client. Another test verifies that losing the registry leaves Unknown. Cloning a memory ledger tests shared state. A fresh PgStore can find rows through `pending()` independently of backend registry durability.

ProcessBackend keeps its registry in memory. After registry loss, the original identity cannot be verified, so it quarantines the environment as Unknown. It leaves leftover directories untouched and does not adopt, delete, or reassign them. PID alone is insufficient because it may be reused. Durable generation and ownership evidence for process rediscovery remain open. The host keeps Tokio alive until the supervisor finishes stop and reclamation.

A fresh single-threaded helper enumerates FD numbers in `/dev/fd` on macOS or `/proc/self/fd` on Linux and closes all inherited descriptors except stdio before applying limits and isolation. A test passes a synthetic non-CLOEXEC credential FD and verifies closure. The raw close in the helper is the only unsafe boundary. The helper neither reads nor forwards credential contents.

Blocking workers copy and hash input, collect output files, and remove physical directories. Collection records its result in the registry, so a later lookup can discover completed resource release if the caller times out or drops its future. Collection does not delay publication of the stop receipt.

`Observation.released_resources` supplies individual receipts. Destroyed alone leaves disk and persistent volume reservations in place. If an external backend deletes a node while its volume remains, destroy or lookup can be retried while the Volume receipt is missing. Initial local backends allocate no persistent volumes and explicitly confirm Disk and Volume when scratch is removed. Tests require unconfirmed volumes and unknown costs to remain reserved even after a state transition.

Output budgets include path and manifest bytes. Unchanged input files are omitted after a streaming comparison. The final JSON envelope combining stdout, stderr, and files also respects `output_bytes`. Rejection before start, such as a runtime hash mismatch, records the unused environment as Stopped so cleanup can reclaim it.

The local backends measure the compact JSON result against `output_bytes`. If the process result exceeds the budget, they shorten stderr first and mark the loss with `stderr_truncated`. The observed exit code and reason are retained even if the budget is smaller than the minimum JSON result. In that case the failure reason also records any stderr truncation.

## rt-3b: LinuxBackend (implemented, Linux runtime validation pending)

The optional `LinuxBackend` uses ExecutionBackend, ExecutionLedger, and lazy dispatch. The ProcessBackend capabilities above apply only to the limited process backend. LinuxBackend has the requirements below, and the host supplies explicit resource limits and execution authorization.

- Requires Linux cgroup v2, a writable delegated subtree with `cpu memory pids`, `cgroup.kill`, `memory.peak`, bubblewrap user, mount, PID, network, IPC, and UTS namespaces, and CAP_SYS_ADMIN in the host mount namespace. Missing capabilities reject execution. Requests require CPU, RAM, PID, and disk bounds. Capability failure during acquisition retains Unknown reservations.
- The host sets `cpu.max` through `LinuxCpuBandwidth { quota_usec, period_usec }`. Tests use `10000 10000`, limiting the group to one CPU of bandwidth. `cpu_millis` sets a cumulative `cpu.stat usage_usec` threshold polled every 10 ms. The kernel enforces bandwidth. Scheduling delays can overshoot the cumulative threshold and wall watchdog. CPU accounting includes staging, launcher, and descendants.
- The backend sets and verifies `memory.max`, `memory.swap.max=0`, `memory.oom.group=1`, and `pids.max`. It records `memory.peak`, `memory.events oom_kill`, and `pids.events max` after stop. Accounting and reclaim follow cgroup semantics, including kernel and tmpfs memory.
- The host mounts scratch as tmpfs with `size=disk_bytes,nr_inodes=4096,mode=0700,nodev,nosuid`. The Rust helper stages inputs inside the cgroup, charging its pages and work to the group. Only `/workspace` is writable and `/tmp` points to it. The root and runtime are read-only. `/dev` contains only explicit device binds. No extra writable tmpfs, host `/etc`, home, cgroup, or management state is exposed. Disk limits bound scratch page allocation. The host separately budgets metadata, management records, Workspace output, and stdout/stderr memory. `disk_bytes` must be a multiple of the host page size. Writes can hit page, inode, RAM, or disk limits. Input and output envelopes each retain their 16 MiB bound.
- `--unshare-all --disable-userns --cap-drop ALL` prevents creating another user namespace to remount the runtime. External network access and credentials are absent. The host supplies immutable read-only `/usr`, `/bin`, `/lib`, and `/lib64` trees without secrets. The host only starts allowlisted executables. Sandboxed code can call tools inside the runtime tree under the same limits.
- The helper applies `RLIMIT_FSIZE` for `file_bytes`. Stdout, stderr, and files use existing byte, `NOFOLLOW`, regular-file, and link-count checks. Helper, launcher, and executable hashes are verified at start, including any optional `ExecutionRequest.executable_hash` against the pinned backend hash. The host maintains runtime tree immutability. Isolation still shares the host kernel.

### Registry-independent rediscovery and reclamation

`root/<SHA256(owner,operation)>/` contains scratch, cancel marker, lock, and `record.json`. The delegated subtree contains `rt-<same ID>`. The root is canonical, owned by the management identity, mode 0700, and on a durable local filesystem accessible from the same mount namespace. Records retain pinned request, owner, operation, runtime version, cgroup inode, scratch mount ID, state, outcomes, usage, and receipts. Updates use a temporary file, fsync, rename, and directory fsync. Records stay outside the sandbox.

The helper checks its parent PID before and after installing parent-death SIGKILL. It takes a dedicated join lock and refuses cgroup entry if a durable cancel marker exists. Stop saves the marker and crosses the same barrier before killing and checking emptiness, preventing late helpers from joining after confirmation. The host budgets trusted helper startup outside the cgroup. Untrusted code starts only after the join.

The backend durably records Running before startup and holds an OS file lock per operation during execution. Another client can read the atomic record and cancel with a durable marker. Stop can kill an identified group even while acquisition holds the operation lock for staging. It returns Pending while acquisition owns record updates and saves receipts on later confirmation. The OS releases the lock on backend process loss. Running never returns to Ready or replays an execution. Partial resource creation without identity evidence stays Unknown.

A recovery worker must hold the current claim and the required management permission. It matches the owner, operation, runtime version and full request in the execution ledger against the backend inventory. Linux confirms CPU and PID release only after the matching cgroup is empty. Memory can remain charged while tmpfs still holds pages. When execution authorization is revoked, the controller may request physical stop of the stored operation under the current claim and the separate `cancel` permission. That path performs no result lookup, output collection, cleanup, settlement or execution.

Linux records a recovered stop as `RECOVERED_STOP_RESULT_UNKNOWN` because the original exit reason, stdout and stderr cannot be reconstructed. A later authorized lookup can collect bounded file output if the original mount identity still matches. The recovery context carries all permissions required by the originating call. The controller rechecks them after each backend lookup, before destroy, before saving artifacts or applying output to the Workspace, and before settlement. Registered execution reconciliation requires `execute` and `reconcile`. When `Runtime::cancel` enters reconciliation, the context also carries `cancel`. Linux durably records pending collection and any available exit metadata before collecting files. Normal completion and stop recovery use the same collection path. File output must be collected or its permanent loss recorded before scratch can be reclaimed. If files exceed the output budget, collection records `OUTPUT_LOST` and preserves the available process result, including its exit status, reason and stderr. A retryable collection error preserves both the pending record and scratch for the next attempt.

`destroy` records Reclaiming durably after verified stop. It performs a normal unmount without lazy detach and confirms the mount ID is gone, scratch is removed, and the cgroup deleted before releasing Memory, Disk, and Volume. Reclamation retries survive interruption. A Destroyed tombstone retains the original reference for repeat acquisition. A verified Destroyed record also lets repeat destroy return Confirmed if another Run's fork temporarily holds an inherited lock FD. Unfinished records return Pending on contention. Corrupt records and identity mismatches return errors. Record deletion and retention require a host policy that prevents future readmission of the operation.

Corrupt records, mismatched runtime versions, requests, cgroup inodes, or mount IDs, and resources without records remain quarantined as Unknown. `inventory().execution == None` indicates quarantine. Name matches alone provide no ownership evidence without an acquisition intent, dedicated management area, and recorded acquisition phase. A host reboot, lost management filesystem, or changed mount namespace may prevent reconstruction of presence or deletion receipts. The record complements the ledger's atomic reservation, owner fencing, and cost settlement. Local execution reports zero external cost.

### Optional Python execution (disabled by default)

The `runtrell` feature `python` exposes builders in `execution::python::{PythonRuntime,DependencyPolicy}`. Rust manages execution and the host supplies a separate Python interpreter process for selected requests.

The host supplies a pinned absolute path, exact `major.minor.patch` version, and executable SHA-256. Builder and backend both verify the hash. The sandbox checks the version before running the script with `-I -B`. The host prepares the interpreter, standard library, and packages in a read-only `/usr` tree. Individual executables outside that tree can be bound read-only. Virtual environments and external library trees require explicit preparation.

Pass the pinned `input` and `input_files` from `freeze_workspace` to `PythonRuntime.request((snapshot, files), script, output_paths, limits, PreparedOnly)` and call `Runtime.execute_backend`. `merge_process_copy` saves using the original snapshot CAS. Python success, collection, Workspace save, stop, and deletion have separate receipts. A save conflict preserves the output copy in the management record.

`PreparedOnly` is the default and uses preinstalled packages without network or credentials. `Fetch { network_allow, credential_scopes, budget_micro_usd, deadline_ms }` is a policy type reserved for future use. It currently rejects with `PYTHON_DEPENDENCY_FETCH`. Future fetching would require the same reservation, network, credential, resource, deadline, and cost controls.

### GitHub-hosted CI acceptance boundary

- The management UID must be able to traverse the state root (`RUNTRELL_LINUX_STATE_ROOT`) and every ancestor without CAP_DAC_OVERRIDE. Bubblewrap resolves the scratch source after entering the payload user namespace. On 2026-10-25, a hosted runner with a mode 0750 home produced `Can't find source path ... Permission denied`. CI uses `/var/lib/runtrell-ci-state` owned by root with mode 0700. Production needs the same traversal property.

[Public CI](../../.github/workflows/ci.yml) uses a separate real-isolation job on `ubuntu-24.04`. Standard contract jobs use a disposable PostgreSQL 18 service and run unit, integration, documentation, public example, trace, and hash checks with and without Python. Seatbelt runs separately on `macos-latest` using hosted runners and public dependencies.

Linux CI creates `/sys/fs/cgroup/runtrell-ci` with sudo and enables `cpu memory pids` in the parent and delegated subtree. The management process stays outside the delegated subtree. The backend joins helpers to per-operation child groups. Its supervisor needs host-mount-namespace CAP_SYS_ADMIN to mount and unmount the requested tmpfs. The child `runtrell-exec-limit` joins the cgroup, stages input, configures rlimits, and execs bubblewrap. Rust builds as the ordinary user. Only isolation test management uses sudo.

The payload runs with `--unshare-user`, UID and GID 65534, `--cap-drop ALL`, helper `no_new_privs`, disabled nested user namespaces, read-only runtime, and isolated networking. It cannot access management state, credentials, or cgroup FS. `linux_payload_has_no_privileges` requires actual execution, the expected UID and GID, zero in all five capability sets, NoNewPrivs=1, and a user namespace distinct from management. The host kernel remains shared.

`xtask isolation-tests linux default|python` lists 9 default and 11 Python integration tests, including environment and delayed helper rejection and Python result lookup after real execution. `xtask isolation-tests linux-acquisition default|python` lists three required acquisition-crash unit tests per feature, for totals of 12 and 14. CI runs each independently with `--exact --include-ignored --test-threads=1`. `xtask isolation-results` verifies named `ok` results and exactly one pass, zero failures, and zero ignored tests per run. It rejects missing or unregistered names, skips, failures, and empty results. Child crash output stays in libtest capture. Lines such as `CANCELLED_BEFORE_JOIN` do not count as results. Feature suites are checked separately. macOS verifies two Seatbelt tests with `cargo test -p runtrell --test execution -- --ignored`.

Required assertions cover baseline execution, CPU threshold, OOM, PID quota, ENOSPC, output limits, network and write denial, descendant stop, rediscovery after another process stops, idempotent reclamation, and Python artifact save. Missing environment settings fail the suite. The tests assert payload execution and actual enforcement in addition to named result checks.

Production acceptance independently verifies the kernel, immutable runtime, delegation, tmpfs authority, durable management filesystem, mount namespace, and reclamation from another management process. It also verifies real provider usage and cost reconciliation. DB kill, power loss, failover, and sustained load remain unverified. Hosted runs establish the contract only on their recorded revision and infrastructure.

### Linux production supervisor and acceptance criteria

The trusted boundary comprises the supervisor embedding LinuxBackend and its `runtrell-exec-limit` and bubblewrap children. The supervisor mounts scratch directly and needs more than cgroup delegation. A host-supplied management binary can run from a systemd unit's `ExecStart` with pinned paths for cgroup root, state root, helper, and launcher, plus authenticated requests, an executable allowlist, and limits. The supervisor starts the helper as a child with no setuid bit. Keep the management service, helper control arguments, records, and cgroup root inaccessible to the payload.

Use a dedicated service identity, mode 0700 state directory, and a subtree with `Delegate=cpu memory pids`. Keep the supervisor outside per-operation groups. Grant management CAP_SYS_ADMIN in the mount namespace and only powers needed for bubblewrap, UID/GID mapping, signaling, and file ownership. Bound capabilities with `CapabilityBoundingSet` or equivalent. Verify the minimum set against the service identity, kernel, and bubblewrap version. Recovery processes must join the same mount namespace when using `PrivateMounts` or an equivalent. The state root must remain traversable when bubblewrap drops privileges.

Production payloads require a user namespace, UID and GID 65534, empty capability sets, no_new_privs, disabled nested user namespaces, isolated networking, and read-only runtime. Mount management stays outside the payload. Validate the intended production privileges in a dedicated Linux environment using these checks.

- Compile `cargo test -p runtrell --test linux_execution --no-run`, adding `--features python` for that configuration.
- Set `RUNTRELL_LINUX_TEST=1`, `RUNTRELL_CGROUP_ROOT`, and `RUNTRELL_LINUX_STATE_ROOT` in a dedicated environment with cgroup v2, mount authority, user namespaces, and an immutable runtime.
- Run each test from `cargo run -p xtask -- isolation-tests linux default` (or `python`) using `--exact NAME --include-ignored --test-threads=1`. The `stopped` helper checks CPU and PID release while Memory and Disk remain reserved. `destroyed` checks Memory and Disk release after unmount and cgroup deletion. The controller waits for complete reclamation.
- Confirm eight concurrent Runs execute and reclaim independently with `linux_concurrent_runs_reclaim_independently`.

### Reclaiming partial acquisitions (REC-05/06 and SBX-07)

After the ExecutionLedger commits acquisition intent, the backend records the owning Run, operation, pinned request, planned cgroup name, scratch path, and resource set before creation. It uses fsync, rename, and directory fsync and syncs the root after creating a child directory. Stable identity derives from Run and operation, so repeat acquisition does not create another environment.

Dedicate the state root and delegated cgroup subtree to this backend. Prevent third-party creation, replacement, and reuse from a different state root. Recovery requires the same boot and mount namespace. The intent pins boot ID and mount namespace inode and quarantines mismatches. Within this ownership boundary, the backend can verify a planned cgroup that was created before its inode was saved. For scratch, it checks the planned path, operation-specific tmpfs source, and filesystem type. Any saved inode or mount ID must match.

Inventory distinguishes partial acquisition intents, including cases where no resources exist yet, from Unknown records with missing intent, corruption, or identity mismatches. A management worker obtains the current owner fence, reconciles Run, operation, and request with `ExecutionLedger.pending`, and records missing identities under the operation lock before stop and destroy. Partial acquisitions are cleanup-only and incomplete staging is never collected as output. Confirmed absence can release CPU and PID. Memory, Disk, and Volume require verified unmount, scratch removal, and cgroup deletion. Recovery is restartable and idempotent. Unknown ownership keeps resources quarantined and reserved.

`linux_acquisition_crash_after_cgroup`, `linux_acquisition_crash_after_mount`, and `linux_acquisition_crash_before_identity_record` exit a test child at acquisition boundaries. A fresh backend must rediscover, reconcile the ledger, stop, unmount, delete, issue receipts, and tolerate duplicate reclamation. Fault injection is test-only. Linux execution evidence is still required before unattended production use of this backend. Model generation and regular tools without code execution have separate acceptance criteria.

### macOS descendant execution

Seatbelt denies fork. macOS ProcessBackend rejects `ExecutionRequest.requires_descendants=true` with Unsupported before acquiring resources. `real_isolation_loop_output_fork_env_and_workspace_boundaries` verifies rejection and lack of acquisition. Its Linux fork branch confirms that a descendant acquires an exclusive workspace file lock and that the deadline releases it. Seatbelt also denies undeclared fork attempts. Declaring descendants does not relax isolation.

## rt-5: Agent-facing ExecutionTool

The optional `execute` tool accepts `{program:{Process:{executable,args}},files:[...],outputs:[...]}`. The host pins executable and argument policy (`ArgumentPolicy::Any` or a finite `Exact` allowlist), isolation, resources, timeout, output, reservation, and summary size in `ExecutionToolConfig`. Model input cannot change those settings. With the Python feature, it also accepts `{program:{Python:{script:"job.py"}},files:["job.py"],outputs:[...]}` and uses the executable, version, and hash pinned through `ExecutionTool::python(PythonRuntime)`. The script is a selected Workspace file. Dependencies and credentials are not provisioned automatically.

Common dispatch first checks authorization and atomically reserves Sandbox capacity and hierarchical budgets, operation intent, and Run and tool deadlines. Acquisition follows input pinning and ExecutionLedger intent persistence. Start rechecks owner fence, Run state, policy, and cancellation and requires `backend.supports` for all limits. Construction, ToolSet selection, and ordinary Run admission allocate no environment.

The existing controller coordinates stop observations, resource receipts, deletion, and cost settlement. Accepted or Pending operations hold reservations until every receipt arrives. Recovery looks up the original operation without replacement or replay. A Ready environment after a lost acquisition reply can be cancelled and reclaimed. A current owner can clean up after cancellation or expiry. Stale owners are rejected.

Results carry exit status, bounded stdout and stderr previews with truncation markers, an `ArtifactRef` for full JSON output, a failure code, and Workspace save state. Model-visible envelopes report process failures and save conflicts. Execution and save succeed together only when `failure=null` and `saved=true`. Backend exit, artifact save, Workspace save, physical stop, reclamation, and business completion are separate boundaries. A save conflict after artifact creation preserves the output. Lost output, unknown cost, and unconfirmed stop cannot settle as successes.

`linux_execution_tool_saves_and_reclaims` and `macos_execution_tool_saves_and_reclaims` are ignored by default and required by CI. They cover selected input, real backend execution, artifact and Workspace CAS, and full reclamation. Linux requires 9 default or 11 Python integration tests plus three acquisition-crash tests. macOS requires two tests. Acceptance requires recorded execution for the target platform.
