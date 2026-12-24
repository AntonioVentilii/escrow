#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

# Generates the Candid interface of the canister from its code.

WASM=target/wasm32-unknown-unknown/release/escrow.wasm
DID=src/escrow/escrow.did

cargo build --locked --target wasm32-unknown-unknown --release -p escrow

# Written next to the committed file only once it is complete: a failed build or extraction must leave
# the interface as it was.
generated="$(mktemp)"
trap 'rm -f "$generated" "$generated.did"' EXIT
candid-extractor "$WASM" >"$generated"
npx prettier --stdin-filepath "$DID" <"$generated" >"$generated.did"
mv "$generated.did" "$DID"
