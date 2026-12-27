# Verify a Runtrell adoption

The [release compatibility manifest](consumer-compatibility.json) records the crate
set, release version, PostgreSQL control and queue schema, and workspace
payload schema expected by this source release.

Initialize a fresh workspace payload for schema 4. Existing schema 3
payloads require reinitialization. Preserve originals in the host file service
and link their immutable versions when rebuilding the workspace. Workspace payload
schema remains 4 in 0.13.0-rc.17.

Initialize PostgreSQL control and queue schema 13 in an empty schema with
`PgStore::initialize` or `runtrell_service::Store::initialize` before serving
traffic. Earlier schema versions are rejected. The store persists when a
terminal run can next be acquired for settlement. Custom recovery loops pass their current
Unix millisecond time to `PgStore::recovery_candidates(now)`. A direct claim
before that time returns `Error::Pending("terminal settlement")`.

Starting with 0.13.0-rc.15, allow terminal model failures to reach the
application while unresolved usage remains reserved for settlement. The
model outcome retry window is 120 seconds. Review per-send timeouts and worker
lease and drain durations together with the absolute run deadline.

Starting with 0.13.0-rc.16, hosts that validate or process individual PDF
pages can reuse one parsed original with
[`document_view::PdfPages`](../design/document-view.md#extracting-individual-pages).
Page selection may serialize different bytes. Recreate saved selection
descriptors that include hashes or lengths after upgrading.

Starting with 0.13.0-rc.17, pass the same authorized `BodySource` to the
workspace store used by standard file tools. Search follows page cursors
even when a page has no matches. See the
[workspace scan budget](../design/workspace.md#external-bodies-data-schema-4).

For phased workloads, confirm the host operation in
`Finalizer::complete_phase` using the supplied stable operation ID.
Use `Finalizer::prepare_next_phase` for phase fencing, deletion and input
projection after the seal. See [multi-phase completion](../design/completion.md).

For worker drain, expose a worker-local `DispatchStop` from
`Policy::dispatch_stop` and request it when the worker stops accepting work.
Yield the claim when `drive_claimed` returns or direct dispatch reports
`Error::WorkerStopping`. Managed adapters must
gate the actual request body on `ManagedSend::begin_body` to extend this
guarantee through the transport boundary.

1. Start from a trusted Runtrell release checkout. Record the repository URL, the
   release tag, and its resolved commit. Confirm the trusted tag and checkout
   resolve to the same commit. Pin direct Git dependencies to the full commit
   with Cargo's `rev` field and commit the resulting consumer `Cargo.lock`.

   ```sh
   RUNTRELL_COMMIT=$(git -C "$RUNTRELL_CHECKOUT" rev-parse "$RUNTRELL_TAG^{commit}")
   test "$(git -C "$RUNTRELL_CHECKOUT" rev-parse HEAD)" = "$RUNTRELL_COMMIT"
   test -z "$(git -C "$RUNTRELL_CHECKOUT" status --porcelain)"
   ```
2. Update the direct dependencies together. For a package that declares its
   Runtrell crates in the same dependency table, let Cargo update their manifest
   entries and resolve their lockfile in one command.

   ```sh
   cargo add --git "$RUNTRELL_GIT_URL" --rev "$RUNTRELL_COMMIT" \
     runtrell runtrell-postgres
   ```

   Pass the exact list of crates declared by that package and review the resulting
   manifest and lockfile diff together. With workspace-inherited dependencies,
   update the pins in the workspace dependency table and run
   `cargo update --workspace` from the workspace root.

   In each consumer workspace, check its lockfile with the release checkout.
   List the Runtrell crates that workspace is expected to use. The URL must match
   the Git source URL form recorded by Cargo, without the `git+` prefix, query,
   or commit fragment.

   ```sh
   cargo run --manifest-path "$RUNTRELL_CHECKOUT/Cargo.toml" -p xtask --locked -- \
     consumer-pin Cargo.lock "$RUNTRELL_GIT_URL" "$RUNTRELL_COMMIT" \
     runtrell runtrell-postgres
   ```

   The check takes the release version from the trusted checkout and checks the
   version, explicit full `rev`, and resolved Git commit of every Runtrell crate
   present in the lockfile.
   It fails if a required crate is missing, the lockfile has multiple copies, or
   a path, registry, or other source replaces a Runtrell Git dependency.
3. Run `cargo build --workspace --locked` and `cargo test --workspace --locked`
   with the deployment features in each consumer workspace. Run the consumer's
   host integration and workflow acceptance tests with fake external
   counterparts and a disposable database initialized with the manifest schema.
   Exercise admission, restart and lease handoff, and the persisted application
   result through the shipped integration.
4. Check the consumer code and release artifact inventory for embedded copies
   of the runtime, worker, and persistence implementation. Verify that the
   application connects through the Runtrell SDK and extension contracts.
   Record the lockfile check, acceptance results, consumer artifact identity,
   Runtrell commit, selected features, database schema, and rollout outcome for
   each deployment target. Compare the deployed artifact identity to this record
   to confirm adoption.

The lockfile check verifies dependency resolution. The integration checks,
artifact inspection, and rollout records establish application compatibility and
deployment adoption.
