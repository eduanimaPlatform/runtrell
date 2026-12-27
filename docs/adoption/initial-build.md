# Initial build comparison

## Upstream baseline

The original source was Rig v0.45.0 at
`98ed06d7f1c911e6e4c7fdb5d690093bc964c514`. These are historical baseline results.
The run-only baseline still depended on core and HTTP code, including providers,
and differs from the independent extraction.

| Baseline command | Result |
| --- | --- |
| `cargo build --locked -p rig-agent --no-default-features` | Passed |
| `cargo build --locked -p rig-agent` | Passed |
| `cargo test --offline -p rig-agent --lib` (run-only baseline) | 104 unit tests passed |
| `cargo test --offline -p rig-agent --doc` (run-only baseline) | 13 doctests passed, including 4 compile-fail tests |
| `cargo test --locked -p rig-core --lib --tests -- --test-threads=4` | 1,507 unit and 33 integration tests passed |
| `cargo test --locked -p rig-agent --lib --tests -- --test-threads=4` (upstream configuration) | 391 unit and 17 integration tests passed. Two tests requiring API credentials were ignored. |

The baseline used Rust 1.98.0, aarch64-apple-darwin, LLVM 22.1.8,
`CARGO_BUILD_JOBS=4`, `CARGO_INCREMENTAL=1`, and
`CARGO_TARGET_DIR=$TMPDIR/rig-target`. Upstream declared Rust 1.97.1, which
was unavailable for this run. The original lockfile SHA-256 is
`733c427ab5decd124dacaff1d5d1855a83ce05ee4827e9b64935edea8ea3d6bd`.

## Extraction environment and lockfile

The extraction pinned toolchain 1.98.0 and workspace rust-version 1.98.
It used rustc 1.98.0 (88d9e12ae 2026-08-18),
cargo 1.98.0 (797e8a9bc 2026-08-05), LLVM 22.1.8, and aarch64-apple-darwin.
Cargo used `$PWD/target` and resolved dependencies offline from the existing
cache. The extracted lockfile was resolved from the original lockfile for the
new workspace before the locked build. Its SHA-256 is
`95e6ee824111d0c9092edb30b7080c8eb28ad24b2e703a6f9f49acbc9c0a45b6`.
New external entries were lazy_static 1.5.1, smallvec 1.16.4, and thread_local
1.1.10, in the test-only tracing-subscriber dependency closure.

## Initial extraction results

| Command | Exit | Result |
| --- | ---: | --- |
| `cargo build --workspace --locked` | 0 | Passed |
| `cargo test --workspace` | 0 | 334 unit tests, 5 integration tests, and 53 doctests passed, including 4 compile-fail tests. No failures or ignored tests. |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | No warnings |
| `cargo fmt --check` | 0 | Passed |
| `cargo tree` | 0 | Zero rig-* dependencies |
| `cargo run --example host_driven` | 0 | A fake lookup produced a structured decision without file, sandbox, or network access. |
| `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --offline` | 0 | Passed |

The unit tests covered 104 run cases and 230 adopted core cases, including one
new JSON rewrite test. Five integration tests covered the host contract.
The 13 run doctests were inherited, and another 40 covered core. The
[test map](test-map.md) traces the selected contracts to the upstream tests.

The extraction run left Linux, WASM, Rust 1.97.1, real providers, databases,
durable storage, shared budgets, external operation recovery, real sandboxes,
finalization, and performance unverified. These results describe the initial
extraction. See the [requirements trace](../design/requirements-trace.md) for
current verification.
