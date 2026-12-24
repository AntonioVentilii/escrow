#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

print_help() {
  cat <<-EOF

	Generates the Candid interface of the canister from its code.

	Usage: $0 [--check | --help]

	Options:
	  --check  Change nothing, and fail if the committed interface is not the one the code gives.
	  --help   Show this help message and exit.

	EOF
}

case "${1:-}" in
--help)
  print_help
  exit 0
  ;;
--check | "") ;;
*)
  print_help
  exit 1
  ;;
esac

WASM=target/wasm32-unknown-unknown/release/escrow.wasm
DID=src/escrow/escrow.did

cargo build --locked --target wasm32-unknown-unknown --release -p escrow

# Written beside the committed file and moved over it only once it is complete: a failed build or
# extraction must leave the interface as it was.
generated="$(mktemp "$DID.XXXXXX")"
trap 'rm -f "$generated" "$generated.did"' EXIT
candid-extractor "$WASM" >"$generated"
npx prettier --stdin-filepath "$DID" <"$generated" >"$generated.did"

if [[ "${1:-}" == "--check" ]]; then
  diff -u "$DID" "$generated.did" || {
    echo "ERROR: $DID is not what the code gives. Run 'npm run did' and commit it."
    exit 1
  }
else
  mv "$generated.did" "$DID"
fi
