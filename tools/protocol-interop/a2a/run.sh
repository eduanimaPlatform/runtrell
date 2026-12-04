#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu

repo=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
requirements="$repo/tools/protocol-interop/a2a/requirements.txt"
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
python3 -m venv "$temp/peer"
python="$temp/peer/bin/python"

if [ -n "${RUNTRELL_A2A_WHEELS:-}" ]; then
    wheels=$RUNTRELL_A2A_WHEELS
else
    wheels="$temp/wheels"
    "$python" -m pip --isolated --disable-pip-version-check download --only-binary=:all: --require-hashes \
        --requirement "$requirements" --dest "$wheels"
fi
"$python" -m pip --isolated --disable-pip-version-check install --no-index --find-links "$wheels" \
    --only-binary=:all: --require-hashes --requirement "$requirements"

cd "$repo"
RUNTRELL_A2A_PYTHON="$python" cargo test -p runtrell-testkit --locked --test a2a_sdk -- \
    --ignored --exact a2a_v1_python_sdk_reads_text_results_over_jsonrpc_and_sse
