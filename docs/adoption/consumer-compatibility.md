# Verify a Runtrell adoption

The [release compatibility manifest](consumer-compatibility.json) records the crate
set, release version, PostgreSQL control and queue schema, and workspace
payload schema expected by this source release.

Initialize a fresh workspace payload for schema 4. Existing schema 3
payloads require reinitialization. Preserve originals in the host file service
and link their immutable versions when rebuilding the workspace. The
PostgreSQL control and queue schema version remains 10.

Starting with 0.13.0-rc.15, allow terminal model failures to reach the
application while unresolved usage remains reserved for settlement. The
model outcome retry window is 120 seconds. Review per-send timeouts and worker
lease and drain durations together with the absolute run deadline.

Starting with 0.13.0-rc.16, hosts that validate or process individual PDF
pages can reuse one parsed original with
[`document_view::PdfPages`](../design/document-view.md#extracting-individual-pages).
Page selection may serialize different bytes. Recreate saved selection
descriptors that include hashes or lengths after upgrading.

1. Start from a trusted Runtrell release checkout. Record the repository URL, the
   release tag, and its resolved commit. Confirm the trusted tag and checkout
   resolve to the same commit. Pin direct Git dependencies to the full commit
   with Cargo's `rev` field and commit the resulting consumer `Cargo.lock`.

   ```sh
   RUNTRELL_COMMIT=$(git -C "$RUNTRELL_CHECKOUT" rev-parse "$RUNTRELL_TAG^{commit}")
   test "$(git -C "$RUNTRELL_CHECKOUT" rev-parse HEAD)" = "$RUNTRELL_COMMIT"
   test -z "$(git -C "$RUNTRELL_CHECKOUT" status --porcelain)"
   ```
2. In each consumer workspace, use Python 3.11 or later to check its lockfile.
   List the Runtrell crates that workspace is expected to use. The URL must match
   the Git source URL form recorded by Cargo, without the `git+` prefix, query,
   or commit fragment.

   ```sh
   python3 "$RUNTRELL_CHECKOUT/tools/check-consumer-pin.py" \
     Cargo.lock "$RUNTRELL_GIT_URL" "$RUNTRELL_COMMIT" \
     runtrell runtrell-postgres
   ```

   The check takes the release version from the trusted checkout and checks the
   version and exact Git commit of every Runtrell crate present in the lockfile.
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
