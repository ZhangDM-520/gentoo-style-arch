#!/usr/bin/env bash
set -uo pipefail

# Thin shim forwarding to the native Rust implementation (`gsa --abi-need-check`).
if [[ -n ${GSA_TEST_GSA_BIN:-} && -x $GSA_TEST_GSA_BIN ]]; then
    gsa_bin=$GSA_TEST_GSA_BIN
else
    gsa_bin=/usr/bin/gsa
fi

exec "$gsa_bin" --abi-need-check "$@"
