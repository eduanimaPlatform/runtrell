# Provenance and independent maintenance

Runtrell adopted selected implementation and test files from
[Rig](https://github.com/0xPlaygrounds/rig) v0.45.0, commit
`98ed06d7f1c911e6e4c7fdb5d690093bc964c514`, into `runtrell-protocol`.
The [adoption manifest](adoption-manifest.md) and
[snapshot inventory](snapshot-files.json) record the original paths and hashes
and the current derived paths. The [snippet inventory](snippet-sources.json)
records relocated helpers, including the range copied from each source file.

`snapshot_sha256` hashes the original copied bytes and matches
`source_sha256`, the hash of the full upstream file. `extracted_sha256` and
`extracted_lines` record the initial extraction after attribution, modification,
and formatting. These historical values remain fixed as derived files evolve.

## Verification

`cargo run -p xtask -- hashes` checks the origin headers, copyright, and MIT and
Apache-2.0 notices of the 74 derived files. It also verifies the pinned hash of
`LICENSES/MIT-Rig.txt`. The initial extraction hashes are historical records.

Set `RIG_SNAPSHOT` to a local checkout of the pinned upstream revision to also
verify the 74 original source hashes. The command reports when this optional
check is skipped. Relocated helpers have their own provenance and hash records.
See the [initial build comparison](initial-build.md) and [test map](test-map.md)
for public summaries of the baseline and test coverage.

## Licensing and dependencies

Rig-derived files retain `Copyright (c) 2024, Playgrounds Analytics Inc.` and
modification and license notices. The full MIT text is in
`LICENSES/MIT-Rig.txt`. Rig supplied no applicable NOTICE for these files.
Runtrell's NOTICE records their origin and scope. New and modified portions are
Apache-2.0, and the original portions retain their MIT license. Crate packages
include their applicable LICENSE, NOTICE, and MIT text. See the
[reuse map](reuse-map.md) for the relationship between inherited and modified code.

The runtime uses protocol types internally and exposes its own public contracts
to hosts. See the [README](../../README.md) and
[requirements trace](../design/requirements-trace.md) for scope and verification
of the runtime, Workspace and Artifact storage, PostgreSQL, and execution
backends. Protocol `Done` identifies a candidate for completion. External effects,
settlement, and Run success require their own evidence.

The initial upstream snapshot is fixed. Runtrell maintains its own fixes, builds,
toolchain, and independent dependencies. It has its own API, package names, and
storage formats.
