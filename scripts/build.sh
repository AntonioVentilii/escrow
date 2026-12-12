#!/usr/bin/env bash
set -euo pipefail

# Usage: scripts/build.sh [--candid-metadata]
#
# --candid-metadata adds the public `candid:service` metadata that
# `dfx deploy` adds on its own, so a wasm installed as is (the release
# asset) still shows its interface to dfx, the dashboard and Candid UI.
# It needs ic-wasm (`scripts/setup ic-wasm`, version in dev-tools.json).

candid_metadata=false
for arg in "$@"; do
  case "$arg" in
  --candid-metadata) candid_metadata=true ;;
  *)
    echo "ERROR: unknown argument '$arg'" >&2
    exit 1
    ;;
  esac
done

wasm=target/wasm32-unknown-unknown/release/escrow.wasm

cargo build --locked --target wasm32-unknown-unknown --release -p escrow

if [[ "$candid_metadata" == true ]]; then
  ic-wasm "$wasm" -o "$wasm" metadata candid:service -f src/escrow/escrow.did -v public
fi

gzip -c "$wasm" >"$wasm.gz"
