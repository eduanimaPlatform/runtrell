# Dependencies and licenses

## Rig-derived code

MIT. Copyright (c) 2024, Playgrounds Analytics Inc. The original text is in `LICENSES/MIT-Rig.txt` and has the same SHA-256 as the upstream root LICENSE, `42cf0f78132fe1de338cbff947bf5b9f7d2d8a377cb827c9df9e90b4b9499ef7`. New and modified portions are Apache-2.0. The crate as a whole declares `MIT AND Apache-2.0`.

## Transitive dependency licenses at extraction

The counts follow the resolve graph from the root crate in `cargo metadata --locked --format-version 1`. Runtime includes normal and build dependencies. Tests also include dev dependencies. Packages are counted by name and version, with native and all-target metadata reported separately. These manifest declarations cover the initial extraction and provide no assurance about distribution licensing or builds on other targets.

| Set | External packages | Unknown license | Internal Rig crates |
| --- | ---: | ---: | ---: |
| all-targets/runtime | 79 | 0 | 0 |
| all-targets/tests | 112 | 0 | 0 |
| native/runtime | 42 | 0 | 0 |
| native/tests | 72 | 0 | 0 |

| Name | Version | Declared license | Set |
| --- | --- | --- | --- |
| anyhow | 1.0.104 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| autocfg | 1.5.0 | Apache-2.0 OR MIT | all-targets/tests, native/tests |
| base64 | 0.22.1 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| bit-set | 0.8.0 | Apache-2.0 OR MIT | all-targets/tests, native/tests |
| bit-vec | 0.8.0 | Apache-2.0 OR MIT | all-targets/tests, native/tests |
| bitflags | 2.13.1 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/tests |
| block-buffer | 0.10.4 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| bumpalo | 3.20.2 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| cfg-if | 1.0.4 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| cpufeatures | 0.2.17 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| crypto-common | 0.1.7 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| digest | 0.10.7 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| dyn-clone | 1.0.20 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| equivalent | 1.0.2 | Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| errno | 0.3.14 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| fastrand | 2.4.1 | Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| fnv | 1.0.7 | Apache-2.0 / MIT | all-targets/tests, native/tests |
| foldhash | 0.1.5 | Zlib | all-targets/runtime, all-targets/tests |
| futures-core | 0.3.34 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| futures-task | 0.3.34 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| futures-util | 0.3.34 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| generic-array | 0.14.7 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| getrandom | 0.3.4 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| getrandom | 0.4.2 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| hashbrown | 0.15.5 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| hashbrown | 0.17.0 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| heck | 0.5.0 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| id-arena | 2.3.0 | MIT/Apache-2.0 | all-targets/runtime, all-targets/tests |
| indexmap | 2.14.0 | Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| itoa | 1.0.18 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| js-sys | 0.3.106 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| leb128fmt | 0.1.0 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| libc | 0.2.186 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| linux-raw-sys | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/tests |
| log | 0.4.33 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/tests |
| memchr | 2.8.0 | Unlicense OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| nu-ansi-term | 0.50.3 | MIT | all-targets/tests, native/tests |
| num-traits | 0.2.19 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| once_cell | 1.21.4 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| ppv-lite86 | 0.2.21 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| prettyplease | 0.2.37 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| proc-macro2 | 1.0.106 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| proptest | 1.11.0 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| quick-error | 1.2.3 | MIT/Apache-2.0 | all-targets/tests, native/tests |
| quote | 1.0.45 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| r-efi | 5.3.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | all-targets/tests |
| r-efi | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later | all-targets/runtime, all-targets/tests |
| rand | 0.9.4 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| rand_chacha | 0.9.0 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| rand_core | 0.9.5 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| rand_xorshift | 0.4.0 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| ref-cast | 1.0.25 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| ref-cast-impl | 1.0.25 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| regex-syntax | 0.8.10 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| rustix | 1.1.4 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/tests, native/tests |
| rustversion | 1.0.22 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| rusty-fork | 0.3.1 | MIT/Apache-2.0 | all-targets/tests, native/tests |
| schemars | 1.2.1 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| schemars_derive | 1.2.1 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| semver | 1.0.28 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| serde | 1.0.228 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| serde_core | 1.0.228 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| serde_derive | 1.0.228 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| serde_derive_internals | 0.29.1 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| serde_json | 1.0.150 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| sha2 | 0.10.9 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| sharded-slab | 0.1.7 | MIT | all-targets/tests, native/tests |
| slab | 0.4.12 | MIT | all-targets/runtime, all-targets/tests |
| smallvec | 1.16.4 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| syn | 2.0.117 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| syn | 3.0.3 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| tempfile | 3.27.0 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| thiserror | 2.0.18 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| thiserror-impl | 2.0.18 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| thread_local | 1.1.10 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| tracing | 0.1.44 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| tracing-attributes | 0.1.31 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| tracing-core | 0.1.36 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| tracing-log | 0.2.0 | MIT | all-targets/tests, native/tests |
| tracing-subscriber | 0.3.23 | MIT | all-targets/tests, native/tests |
| typenum | 1.20.0 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| unarray | 0.1.4 | MIT OR Apache-2.0 | all-targets/tests, native/tests |
| unicode-ident | 1.0.24 | (MIT OR Apache-2.0) AND Unicode-3.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| unicode-xid | 0.2.6 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| uuid | 1.26.1 | Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| valuable | 0.1.1 | MIT | all-targets/runtime, all-targets/tests |
| version_check | 0.9.5 | MIT/Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| wait-timeout | 0.2.1 | MIT/Apache-2.0 | all-targets/tests, native/tests |
| wasip2 | 1.0.3+wasi-0.2.9 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wasip3 | 0.4.0+wasi-0.3.0-rc-2026-01-06 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wasm-bindgen | 0.2.129 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| wasm-bindgen-macro | 0.2.129 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| wasm-bindgen-macro-support | 0.2.129 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| wasm-bindgen-shared | 0.2.129 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests |
| wasm-encoder | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wasm-metadata | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wasmparser | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| web-time | 1.1.0 | MIT OR Apache-2.0 | all-targets/runtime, all-targets/tests, native/runtime, native/tests |
| windows-link | 0.2.1 | MIT OR Apache-2.0 | all-targets/tests |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 | all-targets/tests |
| wit-bindgen | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-bindgen | 0.57.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-bindgen-core | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-bindgen-rust | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-bindgen-rust-macro | 0.51.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-component | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| wit-parser | 0.244.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | all-targets/runtime, all-targets/tests |
| zerocopy | 0.8.50 | BSD-2-Clause OR Apache-2.0 OR MIT | all-targets/tests, native/tests |
| zerocopy-derive | 0.8.50 | BSD-2-Clause OR Apache-2.0 OR MIT | all-targets/tests |
| zmij | 1.0.21 | MIT | all-targets/runtime, all-targets/tests, native/runtime, native/tests |

At extraction, normal dependencies excluded Tokio, HTTP, and native transports. The inherited diagnostic events use tracing without a telemetry backend. Only inherited tests use tracing-subscriber and proptest. Cargo metadata and cargo tree show zero rig-* dependencies (FORK-04). Manifests have no patches or Git dependencies, and the repository has no submodules. Cargo.lock pins independent dependencies.

Direct dependencies provide message, state, and option serialization and JSON helpers (serde and serde_json), structured output and schemas (schemars), typed errors (thiserror), multimodal history (base64), canonical fingerprints (sha2), call and message IDs (uuid and fastrand), and conversation timestamps (web-time). The table preserves declared AND and OR license terms.

## Filesystem dependencies

`runtrell` uses `rustix 1.1.4` with the fs feature for safe Rust calls to NOFOLLOW, openat, flock, rename, and fsync. Its declared license is `Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT`. `tempfile 3.27.0` is a dev dependency (MIT OR Apache-2.0). The extraction counts above do not include the current workspace or runtrell-postgres.

## Process supervision dependencies

The process supervisor uses `tokio 1.54.1` (MIT), with `signal-hook-registry 1.4.8` (MIT OR Apache-2.0). The rustix process feature supplies setrlimit and exec for the dedicated helper. The helper alone uses `libc 0.2.186` (MIT OR Apache-2.0) to close inherited raw file descriptors. The library forbids unsafe code.


## Schema evaluator

The schema evaluator uses `jsonschema = { version = "0.49", default-features = false }`, locked to 0.49.9, with MIT licensing and MSRV 1.85. See the [0.49.9 documentation](https://docs.rs/jsonschema/0.49.9/jsonschema/) and [upstream repository](https://github.com/Stranger6667/jsonschema). Default HTTP, file resolver, and TLS features are disabled. Runtrell rejects unknown keywords, external references, and other dialects before handing instance evaluation to jsonschema.

Manifest license declarations for the dependencies introduced with the evaluator follow.

| Package | Version | Declared license |
|---|---|---|
| ahash | 0.8.12 | MIT OR Apache-2.0 |
| aho-corasick | 1.1.5 | Unlicense OR MIT |
| borrow-or-share | 0.2.4 | MIT-0 |
| bytecount | 0.6.9 | Apache-2.0/MIT |
| data-encoding | 2.11.1 | MIT |
| email_address | 0.2.9 | MIT |
| fancy-regex | 0.19.2 | MIT |
| fluent-uri | 0.4.1 | MIT |
| foldhash | 0.2.0 | Zlib |
| fraction | 0.15.4 | MIT OR Apache-2.0 |
| jsonschema | 0.49.9 | MIT |
| jsonschema-regex | 0.49.9 | MIT |
| jsonschema-value | 0.49.9 | MIT |
| micromap | 0.3.0 | MIT |
| num | 0.4.3 | MIT OR Apache-2.0 |
| num-bigint | 0.4.8 | MIT OR Apache-2.0 |
| num-cmp | 0.1.0 | MIT/Apache-2.0 |
| num-complex | 0.4.6 | MIT OR Apache-2.0 |
| num-rational | 0.4.2 | MIT OR Apache-2.0 |
| outref | 0.5.2 | MIT |
| referencing | 0.49.9 | MIT |
| regex | 1.12.3 | MIT OR Apache-2.0 |
| regex-automata | 0.4.18 | MIT OR Apache-2.0 |
| strum | 0.28.0 | MIT |
| strum_macros | 0.28.0 | MIT |
| unicode-general-category | 1.1.0 | Apache-2.0 |
| uuid-simd | 0.8.0 | MIT |
| vsimd | 0.8.0 | MIT |
