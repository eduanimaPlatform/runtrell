#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

suite=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd "$suite/../../.."
peer=$(mktemp -d)
trap 'rm -rf -- "$peer"' EXIT

(
    cd "$suite/vendor"
    sha256sum --check SHA256SUMS
    tar -xzf vscode-debugadapter-testsupport-1.68.0.tgz -C "$peer"
)

cargo build -p runtrell-testkit --locked --example dap_interop_adapter
target=$(cargo metadata --locked --no-deps --format-version=1 |
    node -p 'JSON.parse(require("node:fs").readFileSync(0, "utf8")).target_directory')
node "$suite/launch.cjs" "$peer/package" "$target/debug/examples/dap_interop_adapter"
