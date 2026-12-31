# Release manifest and consumer pins

The [release manifest](release-manifest.json) records the crate set, release
version, PostgreSQL schema definitions, and workspace payload schema used
together in this release.

Provision an empty PostgreSQL schema with `PgStore::initialize` for the embedded
runtime or `runtrell_service::Store::initialize` for the execution service.
Startup verifies the installed definition before accepting traffic. Use a fresh
workspace payload for schema 4 and pass the same authorized `BodySource` to
the workspace store used by standard file tools. See the
[workspace scan budget](../design/workspace.md#external-bodies-data-schema-4).

1. Start from a trusted Runtrell release checkout. Record the repository URL, the
   release tag, and its resolved commit. Confirm the trusted tag and checkout
   resolve to the same commit. Pin direct Git dependencies to the full commit
   with Cargo's `rev` field and commit the resulting consumer `Cargo.lock`.

   ```sh
   RUNTRELL_COMMIT=$(git -C "$RUNTRELL_CHECKOUT" rev-parse "$RUNTRELL_TAG^{commit}")
   test "$(git -C "$RUNTRELL_CHECKOUT" rev-parse HEAD)" = "$RUNTRELL_COMMIT"
   test -z "$(git -C "$RUNTRELL_CHECKOUT" status --porcelain)"
   ```
2. Pin the direct dependencies together. For a package that declares its
   Runtrell crates in the same dependency table, use Cargo to resolve the entries together.

   ```sh
   cargo add --git "$RUNTRELL_GIT_URL" --rev "$RUNTRELL_COMMIT" \
     runtrell runtrell-postgres
   ```

   Pass the exact list of crates declared by that package and review the resulting
   manifest and lockfile diff together. With workspace-inherited dependencies,
   set the pins in the workspace dependency table and run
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
   counterparts and a disposable database initialized from the schema definition in the manifest.
   Exercise admission, restart and lease handoff, and the persisted application
   result through the shipped integration.
4. Check the consumer code and release artifact inventory for embedded copies
   of the runtime, worker, and persistence implementation. Verify that the
   application connects through the Runtrell SDK and extension contracts.
   Record the lockfile check, acceptance results, consumer artifact identity,
   Runtrell commit, selected features, and rollout outcome for
   each deployment target. Compare the deployed artifact identity to this record
   to confirm adoption.
