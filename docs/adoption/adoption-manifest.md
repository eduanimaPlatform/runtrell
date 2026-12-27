# Initial adoption manifest

Upstream: [Rig](https://github.com/0xPlaygrounds/rig), tag v0.45.0, commit
`98ed06d7f1c911e6e4c7fdb5d690093bc964c514`.

The inventory below lists files adopted from the read-only MIT snapshot.
The upstream and initial copy hashes match. The
[snapshot inventory](snapshot-files.json) records full hashes and line counts,
including the historical hash after extraction and modification.

Normal dependencies include zero internal Rig crates. The run module uses
completion, message, conversation, streaming, tool, error, and json_utils in
the same crate. Cross-references among extracted core modules also resolve
locally. test_utils is available under cfg(test). The [test map](test-map.md)
traces inherited tests.

The inventory contains **74 files**, with **30,260 upstream lines** and **28,145
lines after extraction**, including tests, docs, and attribution headers.
For partial extractions, the upstream count covers the entire source file.

| Upstream path | Derived path | Upstream to extracted lines | Internal dependency and tests |
| --- | --- | ---: | --- |
| `crates/rig-agent/src/run/batch.rs` | `crates/runtrell-protocol/src/run/batch.rs` | 94→97 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/calls.rs` | `crates/runtrell-protocol/src/run/calls.rs` | 178→181 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/committed.rs` | `crates/runtrell-protocol/src/run/committed.rs` | 93→96 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/committed/tests.rs` | `crates/runtrell-protocol/src/run/committed/tests.rs` | 177→179 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/mod.rs` | `crates/runtrell-protocol/src/run/mod.rs` | 1812→1789 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/output.rs` | `crates/runtrell-protocol/src/run/output.rs` | 30→33 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/patch.rs` | `crates/runtrell-protocol/src/run/patch.rs` | 181→184 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/patch/tests.rs` | `crates/runtrell-protocol/src/run/patch/tests.rs` | 21→24 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/policy.rs` | `crates/runtrell-protocol/src/run/policy.rs` | 366→369 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/policy/tests.rs` | `crates/runtrell-protocol/src/run/policy/tests.rs` | 212→215 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/prepare.rs` | `crates/runtrell-protocol/src/run/prepare.rs` | 346→347 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/prepare/tests.rs` | `crates/runtrell-protocol/src/run/prepare/tests.rs` | 60→63 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/response.rs` | `crates/runtrell-protocol/src/run/response.rs` | 382→300 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/spec.rs` | `crates/runtrell-protocol/src/run/spec.rs` | 135→128 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/spec/tests.rs` | `crates/runtrell-protocol/src/run/spec/tests.rs` | 72→74 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/streamed.rs` | `crates/runtrell-protocol/src/run/streamed.rs` | 455→458 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-agent/src/run/streamed/tests.rs` | `crates/runtrell-protocol/src/run/streamed/tests.rs` | 634→637 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/tests.rs` | `crates/runtrell-protocol/src/run/tests.rs` | 2282→2261 | Run and core contracts; Inherited tests |
| `crates/rig-agent/src/run/transcript.rs` | `crates/runtrell-protocol/src/run/transcript.rs` | 49→52 | Run and core contracts; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/handle.rs` | `crates/runtrell-protocol/src/completion/handle.rs` | 86→89 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/history.rs` | `crates/runtrell-protocol/src/completion/history.rs` | 1796→1790 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/history/tests.rs` | `crates/runtrell-protocol/src/completion/history/tests.rs` | 1236→1230 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/message.rs` | `crates/runtrell-protocol/src/completion/message.rs` | 1514→1517 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/message/citation.rs` | `crates/runtrell-protocol/src/completion/message/citation.rs` | 368→372 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/message/citation/tests.rs` | `crates/runtrell-protocol/src/completion/message/citation/tests.rs` | 169→172 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/message/identity.rs` | `crates/runtrell-protocol/src/completion/message/identity.rs` | 262→265 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/message/native.rs` | `crates/runtrell-protocol/src/completion/message/native.rs` | 331→334 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/message/native/tests.rs` | `crates/runtrell-protocol/src/completion/message/native/tests.rs` | 209→212 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/message/tests.rs` | `crates/runtrell-protocol/src/completion/message/tests.rs` | 349→352 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/options.rs` | `crates/runtrell-protocol/src/completion/options.rs` | 408→383 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/options/mapping.rs` | `crates/runtrell-protocol/src/completion/options/mapping.rs` | 169→172 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/options/merge.rs` | `crates/runtrell-protocol/src/completion/options/merge.rs` | 959→627 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/options/tests.rs` | `crates/runtrell-protocol/src/completion/options/tests.rs` | 408→441 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/provider_options.rs` | `crates/runtrell-protocol/src/completion/provider_options.rs` | 463→493 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/provider_options/tests.rs` | `crates/runtrell-protocol/src/completion/provider_options/tests.rs` | 741→742 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/request.rs` | `crates/runtrell-protocol/src/completion/request.rs` | 1874→1891 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/completion/request/plain_value_tests.rs` | `crates/runtrell-protocol/src/completion/request/plain_value_tests.rs` | 266→269 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/request/response_identity_tests.rs` | `crates/runtrell-protocol/src/completion/request/response_identity_tests.rs` | 18→21 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/completion/request/tests.rs` | `crates/runtrell-protocol/src/completion/request/tests.rs` | 884→788 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/conversation/aside.rs` | `crates/runtrell-protocol/src/conversation/aside.rs` | 101→104 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/author.rs` | `crates/runtrell-protocol/src/conversation/author.rs` | 122→125 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/lineage.rs` | `crates/runtrell-protocol/src/conversation/lineage.rs` | 41→44 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/mod.rs` | `crates/runtrell-protocol/src/conversation/mod.rs` | 1362→1365 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/note.rs` | `crates/runtrell-protocol/src/conversation/note.rs` | 57→60 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/pairing.rs` | `crates/runtrell-protocol/src/conversation/pairing.rs` | 712→715 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/conversation/pairing/tests.rs` | `crates/runtrell-protocol/src/conversation/pairing/tests.rs` | 423→426 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/conversation/tests.rs` | `crates/runtrell-protocol/src/conversation/tests.rs` | 599→602 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/conversation/turn.rs` | `crates/runtrell-protocol/src/conversation/turn.rs` | 103→106 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/error.rs` | `crates/runtrell-protocol/src/error.rs` | 907→409 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/error/tests.rs` | `crates/runtrell-protocol/src/error/tests.rs` | 665→201 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/id.rs` | `crates/runtrell-protocol/src/id.rs` | 130→133 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/id/tests.rs` | `crates/runtrell-protocol/src/id/tests.rs` | 21→24 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/json_utils.rs` | `crates/runtrell-protocol/src/json_utils.rs` | 448→451 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/json_utils/tests.rs` | `crates/runtrell-protocol/src/json_utils/tests.rs` | 212→215 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/streaming/event.rs` | `crates/runtrell-protocol/src/streaming/event.rs` | 339→342 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/streaming/event/tests.rs` | `crates/runtrell-protocol/src/streaming/event/tests.rs` | 180→183 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/streaming/mod.rs` | `crates/runtrell-protocol/src/streaming/mod.rs` | 308→42 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/streaming/unknown_payload_tests.rs` | `crates/runtrell-protocol/src/streaming/unknown_payload_tests.rs` | 26→29 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/structured_output.rs` | `crates/runtrell-protocol/src/structured_output.rs` | 107→110 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/test_utils/completion.rs` | `crates/runtrell-protocol/src/test_utils/mod.rs` | 583→69 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/test_utils/trace_capture.rs` | `crates/runtrell-protocol/src/test_utils/trace_capture.rs` | 283→287 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/feedback.rs` | `crates/runtrell-protocol/src/tool/feedback.rs` | 213→216 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/feedback/tests.rs` | `crates/runtrell-protocol/src/tool/feedback/tests.rs` | 139→142 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/tool/footprint.rs` | `crates/runtrell-protocol/src/tool/footprint.rs` | 169→172 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/footprint/tests.rs` | `crates/runtrell-protocol/src/tool/footprint/tests.rs` | 136→116 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/tool/output.rs` | `crates/runtrell-protocol/src/tool/output.rs` | 243→246 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/output/debug_tests.rs` | `crates/runtrell-protocol/src/tool/output/debug_tests.rs` | 28→31 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/tool/output/tests.rs` | `crates/runtrell-protocol/src/tool/output/tests.rs` | 68→71 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/tool/result.rs` | `crates/runtrell-protocol/src/tool/result.rs` | 566→566 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/result/tests.rs` | `crates/runtrell-protocol/src/tool/result/tests.rs` | 104→107 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/tool/schema.rs` | `crates/runtrell-protocol/src/tool/schema.rs` | 89→92 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/validate.rs` | `crates/runtrell-protocol/src/tool/validate.rs` | 460→464 | Shared types in the same crate; sibling tests / doctests (see test map) |
| `crates/rig-core/src/tool/validate/tests.rs` | `crates/runtrell-protocol/src/tool/validate/tests.rs` | 159→162 | Shared types in the same crate; Inherited tests |
| `crates/rig-core/src/wire/citation.rs` | `crates/runtrell-protocol/src/completion/message/citation/input.rs` | 68→71 | Shared types in the same crate; sibling tests / doctests (see test map) |

## Partial adoption and relocated helpers

The logic that disables opaque replay in `operation/completion.rs::canonical`
(lines 1195–1203) moved to `completion/request.rs::continued`. The upstream
operation type and driver were outside the adoption scope. Empty ID filtering
from `provider_response.rs::reported` (lines 381–384) moved to
`completion/request.rs`. The HTTP response type was outside the adoption
scope. `tool/schema.rs` retains args_schema for feedback type-validation tests.

New files included `lib.rs`, `completion/mod.rs`, `tool/mod.rs`,
`tests/host_contract.rs`, `examples/host_driven.rs`, workspace and package
manifests, adoption documentation, and Rust verification tasks.
`test_utils/mod.rs` adds the Target type to the inherited refuse_options and
each_set helpers.

The crate declares `MIT AND Apache-2.0` for its MIT-derived and new Apache-2.0
portions. Independent dependencies have their own licenses.
