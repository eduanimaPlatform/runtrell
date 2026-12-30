# Deployment acceptance

Use this runbook on a Linux Kubernetes or K3s test deployment with disposable
PostgreSQL, shared body storage and synthetic inputs. The
[requirements trace](../design/requirements-trace.md) records the row status.
The [service contract](../design/execution-service.md#acceptance-tests) and
[requirements catalog](../requirements/catalog.json) define the requirements.
This runbook also checks fresh schema initialization (F03/A15 deployment portions).
Record pass, fail or blocked per row, with UTC timestamps and evidence paths.

## Prepare the target

Use a dedicated cluster or test context, namespace, PostgreSQL instance,
schema, body store, telemetry destination and fake external service. Confirm
the context and namespace before each fault. Use a single-instance PostgreSQL
StatefulSet with a persistent volume and no automatic failover for the outage
test. Keep API, worker, database and fake service in separate workloads. Map
worker SIGTERM to the stop signal passed to `run_worker`. Use a new worker
identity per Pod and an empty local workspace on replacement. The worker
needs shared durable state, separate bounded control and handler pools, and
one listener connection. Set resource requests and limits and enable CPU
and memory collection.

Runtrell supplies library entry points. Bring the target host's actual API,
worker, initializer, scaling controller and telemetry, plus a deterministic
test profile. The profile must support the following controls in its disposable
fixture. Record the real invocation, image digest and configuration for each:

- A fixture client that submits named workload cases as specified below using
  ProtoJSON and the host's test authentication. Use two tenants, two principals
  within one tenant, and two authenticated sources for one principal. Keep
  credentials in the host's normal client configuration.
- Gates that hold or release a named step, report when it is reached and
  record operation keys, send counts, lookups, applied effects and settlements.
  Keep the fake service journal outside worker Pods. Include a case that commits
  a fake effect and drops the response, while supporting authoritative lookup.
- Test builds or switches for stopping only worker wake delivery (both
  listener-to-worker and local wake), staging a fenced stale checkpoint and
  finalization attempt, and holding cleanup or settlement. Gates must leave
  the ordinary admission, capacity, lease and persistence paths in use.
- An initialization Job calling `runtrell_service::Store::initialize` with the
  deployed capacity configuration. API and workers should connect through
  their regular startup paths. Prepare an approved earlier or deliberately
  incompatible test build as called for below.

The commands use that profile through a local executable named by
`FIXTURE`. Adapt the following small command interface to the host's actual
client and deployment controls before the run. A missing control blocks the
case that needs it. See the
[shared-state OCI fixture](../../crates/runtrell-postgres/tests/service_oci.rs)
and [service conformance tests](../../crates/runtrell-service/tests/conformance.rs)
for repository examples of composition.

| Invocation | Contract |
| --- | --- |
| `"$FIXTURE" submit ACTOR CASE KEY` | Print only the Run ID on HTTP 202. Support `held`, `quick`, `mixed`, `lost-reply`, `private`, `correlated` and `churn` cases as described below. Keep original request bytes for a same-key retry. |
| `"$FIXTURE" api ACTOR METHOD PATH` | Print HTTP status, relevant headers and response, without credential material. For events, use a bounded capture. |
| `"$FIXTURE" wait RUN STEP` | Wait with a finite timeout for an observed fixture gate or committed state. Fail on timeout. Steps used below include `claimed`, `effect-applied`, `parked`, `executing`, `checkpointed` and `terminal`. |
| `"$FIXTURE" gate RUN STEP hold\|release` | Hold or release the named gate. Arm gates before submission via the selected case defaults. |
| `"$FIXTURE" wake auto\|manual\|mute` | `auto` enables zero-to-active scaling and normal wake. `manual` disables automatic replica adjustment and restores wake. `mute` keeps manual replica control and drops worker wake while periodic scans continue. |
| `"$FIXTURE" stale RUN` | Attempt checkpoint and finalization via normal fenced storage APIs using retained synthetic claim data from the old generation. |
| `"$FIXTURE" revoke ACTOR RUN` | Revoke the fixture actor's input and credential grants through host policy. |
| `"$FIXTURE" read ACTOR RUN RESOURCE` | Exercise the host's normal access path for the named resource and report authorization and audit outcome. |
| `"$FIXTURE" load CASE COUNT` | Run a fixed, ordered workload manifest with fresh keys, emit IDs and timestamps, and wait for terminal results within a finite timeout. |

Use Bash, `kubectl`, `psql`, and the fixture client. Set `CTX`, `NS`,
`SCHEMA`, `WORKER_CONTAINER` and `FIXTURE` for the test. The examples use
Deployments `api` and `worker`, Service `postgres`, StatefulSet `postgres`
and worker label `app=worker`; map these to the test manifests. Configure
`psql` out of band to use a read-only role on this PostgreSQL instance,
through a separate terminal running `port-forward` if necessary.

```bash
set -euo pipefail
: "${CTX:?}" "${NS:?}" "${SCHEMA:?}" "${WORKER_CONTAINER:?}" "${FIXTURE:?}"
k() { kubectl --context "$CTX" --namespace "$NS" "$@"; }
sql() { psql -X -w -v ON_ERROR_STOP=1 -v schema="$SCHEMA" "$@"; }
k get deployment api worker
k get statefulset postgres
k get pods -l app=worker -o wide
```

Before running, record the source revision, deployed image digests, node
architecture, schema, replica counts, worker slots, poll interval, lease
duration, drain deadline, termination grace and scaling SLO. Require
termination grace to exceed the configured drain deadline plus shutdown
overhead. Record the workload seed and numeric limits for eligible wait,
throughput, queue age, CPU, RSS, DB connection use, log rate and retention.
Define sampling intervals and recovery margins in advance. Use a fresh
schema or fresh keys per repetition, and compare equal workload mixes and
resource settings. Capture previous container logs immediately after a crash
and preserve the fake service journal across retries.

Use this read-only snapshot before a fault, during it when storage is
available, and after recovery. Set `RUN` to the returned ID. Repeated samples
and timestamped claim logs are needed to establish ordering.

```bash
sql -v run="$RUN" <<'SQL'
BEGIN READ ONLY;
SELECT clock_timestamp(), version FROM :"schema".schema_config;
SELECT tenant, id, generation, owner_worker, owner_generation, lease_until,
       revision, completion, stop, cleanup, settlement
  FROM :"schema".runs WHERE id = :'run';
SELECT tenant, run_id, sequence, snapshot->>'state' AS phase
  FROM :"schema".service_events WHERE run_id = :'run' ORDER BY tenant, sequence;
SELECT tenant, run_id, operation_key, attempt, external_id, send_generation,
       send_count, settled, unknown_usage
  FROM :"schema".attempts WHERE run_id = :'run' ORDER BY tenant, operation_key, attempt;
COMMIT;
SQL
```

## ES-02 — Stop, drain and crash recovery

**Setup.** Disable autoscaling. Start one worker with one Run slot. Submit
`held` (pauses immediately after acquisition) and `quick` under separate keys.
Wait for the held Run's `claimed` gate and record its owner and lease. Select
its Pod as `OWNER` from its owner identity and Pod logs.

**Inject.** Run `k delete pod "$OWNER" --wait=false` with normal grace while
the other Run is queued. Let the held handler respond to stop at its safe
boundary. Repeat with new keys, with the handler held past its drain budget
and with an abrupt process kill. In the kill trial, on a fixture image where
the worker is PID 1 and the image provides the command, use the following.
A disconnected exec session is expected; verify the termination separately.

```bash
k exec "$OWNER" -c "$WORKER_CONTAINER" -- sh -c 'kill -KILL 1'
```

After the held Run is owned, start a distinct ready successor with an empty
local workspace. Use the test profile to inhibit claims from further
container starts in the original Pod for this trial. Capture the old and
winning Pod UIDs and both generations.

**Observe and pass.** Logs identify stop receipt, claims, handoff and process
exit. The stopping worker makes no claim after stop, reaches a safe committed
handoff within the configured drain bound when cooperative, and exits within
termination grace. The replacement resumes the same Run from shared state
within the agreed handoff bound. Without release, the new generation claims
at or after the previous lease expiry, within one poll interval plus the
recorded scheduling margin once a replacement is ready. The queued Run also
finishes, and the old generation produces no further committed progress.

## ES-04 — Fairness and bounded resources

**Setup.** Use two workers with independent pools. Configure explicit
source, shared principal, tenant, global and cross-kind provider quotas.
Define a `mixed` manifest with a hot source, a quiet source sharing its
principal, a quiet principal in that tenant and a quiet tenant. Include
ordered same-priority work per lane, model and tool operations in one
provider quota group, and a parent with a child in a separate single shared
Run-slot subtrial.

**Inject.** Run `"$FIXTURE" load mixed "$COUNT"` with a sustained hot source
and periodic quiet probes. Gate provider responses long enough to saturate
that quota, then release them. In the subtrial have the parent admit a child
through the normal runtime and wait at the join.

**Observe and pass.** Record admission decisions, eligible and claim
timestamps, parent and child IDs, provider concurrency by group and kind,
pool use and wait, slot use, RSS and CPU. Eligible quiet work meets the
recorded wait bound, and equal-priority eligible Runs are claimed FIFO within
their lane (use claim order, not finish order). The two sources cannot bypass
the shared principal limit. Aggregate in-flight sends stay within quota
across kinds and connections. The child progresses after the parent yields
the sole Run slot and the parent resumes. Connections and memory stay within
predeclared bounds, and renewals and control operations remain responsive.

## ES-06 — Stale generation and uncertain effect

**Setup.** Use `lost-reply` to commit an intermediate file and Artifact in
shared storage, apply one fake external effect, withhold its reply and park
the handler before finalization. Record file and Artifact digests, operation
key, generation, lease and initial accounting. Save the old claim in the
test fixture before killing its worker.

**Inject.** After `"$FIXTURE" wait "$RUN" effect-applied`, kill the owner as
in ES-02. Wait for a distinct Pod to claim a higher generation. Run
`"$FIXTURE" stale "$RUN"` while the replacement holds the current lease,
then release replacement progress with
`"$FIXTURE" gate "$RUN" finalization release`. Fetch the result twice with
`"$FIXTURE" api a GET "/v1/runs/$RUN/result"`.

**Observe and pass.** The fenced checkpoint and delayed finalization are
rejected without changing the successor's revision, result or publication.
The replacement verifies the same intermediate digests, looks up the original
operation key and applies no second effect. Compare the attempt rows with the
fake effect journal, the host publication journal and the usage ledger.
Exactly one effect, one business publication and one settlement commit occur.
Repeated result reads return the same completion ID and fixed Artifact
references.

The contract workflow exercises both OCI process-loss fixtures with Ubuntu
24.04 and 26.04 worker images against the same PostgreSQL 18 service. The
worker checks its release and database version. Both images use the runner's
kernel. Target worker identity, storage and journals still need the trial
above.

## ES-07 — Cancellation during dispatch and finalization

Use the target execution backend and a fixture operation that stays active
until stopped. Pause at dispatch and finalization in separate trials. Race
cancellation against release of each gate, force a worker takeover while
reconciliation is pending, and repeat cancellation on the replacement.
Record stop and collection evidence from the backend as well as the status
and attempt rows. Require one terminal outcome, one settlement, no repeat
send, and no remaining execution resources. The local database race covers
the durable outcome; backend stop and collection depend on the target.

## ES-09 — Host authorization and isolation

**Setup.** In actor `a`'s tenant, create a `private` Run and synthetic
distinct input, Workspace and Artifact markers with isolated accounting and
fake credential routing. Use `a-alt` for that same principal through another
source, `a-peer` for a second principal in the same tenant and `b` for a
different tenant. Configure an explicit allow/deny policy for each actor and
resource, including one intentionally shared input. Warm caches as `a`.

**Inject.** Exercise the policy boundary against the warmed state and then
revoke the grant while the Run is parked.

```bash
for actor in a a-alt a-peer b; do
  for resource in input shared-input workspace artifact budget credential cache; do
    "$FIXTURE" read "$actor" "$RUN" "$resource"
  done
  "$FIXTURE" api "$actor" GET "/v1/runs/$RUN"
  "$FIXTURE" api "$actor" GET "/v1/runs/$RUN/result"
  "$FIXTURE" api "$actor" GET "/v1/runs/$RUN/events"
done
"$FIXTURE" wait "$RUN" parked
"$FIXTURE" revoke a "$RUN"
"$FIXTURE" gate "$RUN" resume release
```

**Observe and pass.** Each result matches the predeclared policy. Unauthorized
readers receive no private marker, Artifact reference, budget or credential
data, cached response or unauthorized existence signal. Check that only the
allowed account is charged and that resumed work reauthorizes before accessing
revoked data or dispatching with a revoked route. For arbitrary-code profiles,
run the isolation and recovery suite under OPS-07 on the target backend.
Give the sandbox a fixture-owned readable marker and use separate synthetic
markers for restricted inputs, another Run, credential routing and a test
control endpoint. Record the allowed read and the denied accesses from the
isolated payload, plus the absence of any control or accounting change.

## ES-10 — Wake, PostgreSQL outage and scale-out

**Setup.** Use a fixed batch of `quick` work with deterministic duration, and
one slot per worker. Keep shared capacity above two workers' requirements.
Save exact request bytes and keys. Record depth, oldest eligible wait, replica
events, CPU/RSS, pool use and saturation at the same cadence in each trial.

**Inject and verify.**

1. With manual scaling, run `k scale deployment/worker --replicas=0` and wait
   for all workers to exit. Run `"$FIXTURE" wake auto`, verify replicas stay
   at zero when idle, then submit `quick` as `a`. The controller starts a
   worker without manual scaling, and the same admitted ID finishes within
   the zero-to-active SLO. Record the durable receipt and scale reason.
2. With one ready worker, run `"$FIXTURE" wake mute` before submitting a
   fresh `quick` Run. Verify a wake was dropped and the worker was idle
   before submission. Require a poll-driven claim within one poll interval
   plus margin. Restore normal wake using `"$FIXTURE" wake manual`. Submit
   another Run using the `held` case, wait for its claim and send duplicate
   notifications in separate transactions while the Run is held. Use a
   test SQL role on the same database as the listener.

   ```bash
   for _ in 1 2 3; do
     sql <<'SQL'
   SELECT pg_notify('runtrell_service_ready', :'schema');
   SQL
   done
   ```

   Release the held step. Require completion with one admission and one
   effect per Run, and no duplicate concurrent claim. Count notification
   deliveries and claims separately.
3. With an admitted Run durably parked, run
   `k scale statefulset/postgres --replicas=0` and wait for the database Pod
   to disappear and a reachability probe from the API environment to fail.
   Retry an original submission and attempt a fresh key while disconnected.
   Verify transient service errors (HTTP 503, `store_unavailable`, retry hint
   when the API is reachable) and no false success. Restore PostgreSQL with
   `k scale statefulset/postgres --replicas=1`; wait for readiness on the
   same PVC, then release the gate and retry both keys with exact original
   bytes. The original ID survives and the fresh key resolves to one
   admitted Run. Reconciliation resumes within the recorded outage recovery
   bound without duplicate effects or settlement. Restore the database
   promptly if the trial fails partway.
4. With manual scaling, run `k scale deployment/worker --replicas=1`, wait
   for readiness and run `"$FIXTURE" load quick "$COUNT"`. Repeat with
   `--replicas=2`, both workers ready, and a fresh identical batch. Verify
   both workers claim work. With worker slots saturated and remaining shared
   headroom, require increased completion rate and reduced queue age by
   the predeclared margins over repeated trials. Record admission and
   completion totals and reconcile every ID.

## OPS-01 — Correlation

**Setup.** Submit `correlated` with a fake model call, tool attempt, external
job, Sandbox execution, Artifact creation and measured usage.

**Inject.** Drop the first external response after application using the
fake service gate from ES-06. Wait for reconciliation and completion.

**Observe and pass.** Starting with only the Run ID, join structured logs,
traces, attempts and result references to the model request, tool operation,
attempt, job, Sandbox execution, Artifact revision and usage entry. The IDs
link across the lost reply and lookup. Check the tool send and publication
counts against the independent journal.

## OPS-02 — Operational telemetry

**Setup.** Capture baseline host metrics and structured events. Include
separate API, pool, worker, scaler and fake-service samples.

**Inject.** Use the quota gate from ES-04, the crash from ES-06 and the
outage and scale tests from ES-10. Hold cleanup and settlement with fixture
gates, then release them.

**Observe and pass.** Match waiting and retry reasons, queue depth and oldest
eligible wait, admission rejection, active leases, local and shared capacity,
pool use/wait, quota wait, takeover, uncertain operations, terminal reasons
and outstanding cleanup/settlement to the timed fault, SQL samples and
fixture counts. CPU, RSS and wake/scale signals identify the affected workload.
Pending items stay visible until resolution and gauges return to baseline
after drain.

## OPS-03 — Bounded and authorized telemetry

**Setup.** Use short test retention, a log-volume budget, bounded label
cardinality and an authorized observer plus a principal without access.
Configure `churn` to generate more than 256 distinct committed lifecycle
changes on a single service Run.

**Inject.** Run `"$FIXTURE" load churn "$COUNT"` at the configured test rate.
Disconnect and reconnect an authorized watch with a retained cursor and then
with a cursor older than the journal. Attempt the same watch and telemetry
queries as the unprivileged principal. Wait through the test retention
window and query again.

**Observe and pass.** Measure log bytes/rate, series cardinality and collector
CPU/RSS under load. All stay within their configured bounds and control
operations retain their latency budget. The SQL snapshot shows at most 256
journal events per Run and the authorized watch resumes in order or gets a
cursor error and uses canonical status. Unauthorized telemetry queries
return no protected records. Data beyond the configured retention window is
unavailable through the applicable store and collector.

## OPS-04 — Versions bound to each Run

**Setup.** Publish two test configuration revisions and record the SDK,
host build, tool, profile, model settings, execution runtime, validator and
schema pins. Admit `held` under the first revision.

**Inject.** Hold the Run across a compatible worker change from OPS-06.
Submit `quick` after selecting the second configuration revision through
the host's normal rollout path.

**Observe and pass.** Join admission and durable Run records, the result's
input and configuration revisions, schema version and release inventory.
Every required version resolves for both Runs. Resuming the first Run keeps
its frozen versions; the second records the new configuration.

## OPS-05 — Distribution inventory

**Setup.** Prepare a release manifest mapping consumers and container roles
to checked source revisions, package versions and expected immutable images.
Use the [consumer pin checker](../adoption/consumer-compatibility.md) for
applicable Rust consumers.

**Inject.** Roll out the test worker image using the command in OPS-06 and
capture Pod identities before and after. Repeat the inventory for API and
runner roles in each target consumer deployment.

**Observe and pass.** Compare release records with the live Deployments and
Pod image IDs. Each ready consumer maps to an approved source pin and package
set. Record every rollout target, observed digest and any lagging replica.

## OPS-06 — Rollout and drain

**Setup.** Start old workers with a queued Run and a held Run at a durable
checkpoint. Pin both the old and candidate image digests. Set the Deployment
strategy and grace to allow orderly handoff.

**Inject.** Use the existing release process to update the worker template
and capture rollout status. Repeat on a fresh fixture with a candidate whose
runtime contract is incompatible with the queued Run.

```bash
k set image deployment/worker "$WORKER_CONTAINER=$CANDIDATE_IMAGE"
k rollout status deployment/worker --timeout=180s
```

**Observe and pass.** For compatible versions, claims stop on each retiring
worker and admitted Runs drain or resume on a successor within the recorded
SLO. Check checkpoints, frozen versions and completion IDs. For the
incompatible trial, record the explicit rejection or reasoned disposition;
require no silent resume and no loss of queued state. Preserve the rejection
logs, then restore the original pinned compatible image and verify the
queued Run is recoverable.

## OPS-07 — Fault coverage and fresh schema

**Setup.** Create a dedicated empty schema name for this trial, with no
prior Runtrell tables. Prepare the one-shot initializer Job manifest
(`INIT_MANIFEST`) targeting that name, and API and worker manifests targeting
the same name. Keep a separate disposable clone for the incompatible startup
trial.

**Inject.** Start the API and worker against the empty schema before running
initialization. Capture startup failures, then run the prepared initializer
and bring the API and worker up through their ordinary startup mechanism.

```bash
sql -c 'SELECT current_database()'
k apply -f "$INIT_MANIFEST"
k wait --for=condition=complete job/runtrell-init --timeout=180s
sql <<'SQL'
SELECT version FROM :"schema".schema_config WHERE singleton;
SQL
```

Submit `quick`, replay the same key and verify the status and result.
Repeat initialization through a fresh Job against the same schema to
check safe re-entry. Test an incompatible older schema in the other clone
using the candidate startup paths and capture the rejection. Follow the
fault trials in ES-02, ES-06, ES-09, ES-10 and OPS-06. For an advertised
Sandbox profile, run the applicable target isolation and recovery fixtures
identified by the [isolation workflow](../../.github/workflows/ci.yml).

**Observe and pass.** Startup before initialization fails explicitly, the
initializer creates schema 13 for this baseline, and both roles connect
after it. The canary and its replay produce one durable admission and
completion. Reinitialization preserves the canary. Incompatible startup
does not serve against or change the older schema. Record the fixture
versions, fault commands and outcomes, including tests skipped for profile
or platform. The target Linux result and any separately required macOS
evidence have distinct acceptance records.

## OPS-08 — Rebuild and deployed artifact identity

**Setup.** Use the release build recipe with an immutable source revision,
locked dependencies, pinned toolchain and base image digests. Include the
[dependency inventory](../adoption/dependency-licenses.md), adopted source
inventory, runtime dependencies and license notices in release evidence.

**Inject.** Rebuild and publish to the disposable registry through the
target's release workflow. Roll a canary worker to the rebuilt digest using
OPS-06. Submit `quick` and retain the result.

```bash
k get pods -l app=worker -o jsonpath='{range .items[*]}{.metadata.uid}{"\t"}{range .status.containerStatuses[*]}{.name}{"="}{.imageID}{" "}{end}{"\n"}{end}'
```

**Observe and pass.** The release inventory links source, build recipe,
toolchain, resolved packages, base images, license records, platform and
published digest. Ready Pods resolve to the approved platform image or
runtime image identity documented for that registry digest. The canary Run
is linked to that release and its fixed result digest matches the fetched
Artifact bytes. Record both build outputs and explain any digest difference
using build provenance. Apply byte-for-byte equality if the release claims
reproducible images.

## Execution and provider acceptance

- **A26.** On each advertised backend, revoke the grant while acquisition is
  gated before the environment becomes usable. Then run a separate trial
  that revokes a retained environment after a different worker takes over.
  Release the gate and record the bound process identity, stop confirmation
  and reclamation of its mounts, execution group or equivalent resources.
  Require any attempted continuation to be refused and all resources
  belonging to the revoked execution to be collected. The local policy
  fixtures observe calls into the backend; physical reclamation depends on
  the target backend.
- **RES-06.** On the target host, record management CPU and memory headroom
  and the maximum acceptable control latency before the trial. Fill all
  execution permits with active, acquiring or cleanup-pending environments.
  Include idle prewarmed environments if supplied. Sample management CPU,
  RSS and control latency while cancelling one environment. Verify that
  stop, collection and permit release stay within the declared bounds and
  that only the reclaimed permit admits a waiting environment. The local
  permit test cannot measure host headroom.
- **RES-07.** Exercise the host's automatic reviewer launches and enumerate
  its routed compaction, review and media operations, including enabled
  retries. Match each outgoing attempt to its priced reservation and
  settlement. To verify retries inside the provider, correlate provider
  request IDs with usage and billing exports from the target account and
  reconcile the totals, including incomplete responses. Loopback fixtures
  see sends from the adapter and the usage returned to it. The application
  owns the automatic reviewer launch and the provider owns its internal
  retry and billing records.
- **SEC-02.** On Ubuntu 24.04 and 26.04 hosts, run the named Linux isolation
  suites from the [workflow](../../.github/workflows/ci.yml), including the
  unprivileged process test and acquisition crash cases. Prepare AppArmor
  user namespaces, bounded tmpfs and a writable delegated cgroup v2 subtree
  on each host, and require every named result and group reclamation. On
  macOS run the named Seatbelt suite and record the same result checks
  where applicable. OCI worker images cannot exercise a different host
  kernel, AppArmor configuration or Seatbelt.

## Close the run

Restore wake mode and replica counts, clear all gates, and confirm there
are no outstanding test leases, fake jobs or cleanup items. Preserve
sanitized evidence before removing the disposable namespace, database,
registry artifacts and fixture storage through the target's normal teardown.
Record why any required control or observation was unavailable. Only mark
rows passed after reviewing their evidence against the stated criteria.
