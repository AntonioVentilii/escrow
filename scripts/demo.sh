#!/usr/bin/env bash

set -euo pipefail

cd "$(dirname "$(realpath "$0")")/.." || exit

print_help() {
  cat <<-EOF

	Runs the escrow end to end on a local replica, with a real ICRC ledger
	and throwaway identities, and prints every balance as it moves:

	  1. a deal both parties sign Yes: the recipient is paid;
	  2. a deal they disagree on: an arbitrator panel decides it;
	  3. a tip nobody claims: the payer is refunded after the timeout.

	Everything runs in a throwaway dfx project with its own identities
	(temporary DFX_CONFIG_ROOT): the replica starts with --clean and stops at
	the end, and the repo's dfx.json and your identities are not touched.
	Takes about two minutes, mostly waiting for the dispute windows.

	Usage: scripts/demo.sh [--help]
	EOF
}

case "${1:-}" in
--help)
  print_help
  exit 0
  ;;
"") ;;
*)
  print_help
  exit 1
  ;;
esac

# ---------------------------------------------------------------------------
# Output helpers
# ---------------------------------------------------------------------------

step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
say() { printf '   %s\n' "$*"; }
# Runs a command silently, and shows what it said when it fails.
quietly() {
  "$@" >"$WORK/output.log" 2>&1 || {
    cat "$WORK/output.log" >&2
    return 1
  }
}

# ---------------------------------------------------------------------------
# The throwaway folder, removed with the replica in it when the demo ends.
# ---------------------------------------------------------------------------

WORK="$(mktemp -d)"
STARTED_REPLICA=false
cleanup() {
  if [[ "$STARTED_REPLICA" == true ]]; then
    (cd "$WORK" && dfx stop >/dev/null 2>&1) || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# Build the escrow and fetch the ICRC ledger: the same pinned release the
# integration tests use, read from the test fixture so the version and hash
# live in one place.
# ---------------------------------------------------------------------------

REPO="$(pwd)"
step "Building the escrow canister"
quietly ./scripts/build.sh
ESCROW_WASM="$REPO/target/wasm32-unknown-unknown/release/escrow.wasm"
say "built $ESCROW_WASM"

FIXTURE=src/escrow/tests/it/utils/icrc_ledger.rs
LEDGER_TAG="$(sed -n 's/^const LEDGER_RELEASE_TAG: &str = "\(.*\)";$/\1/p' "$FIXTURE")"
LEDGER_SHA="$(sed -n 's/^const LEDGER_WASM_SHA256: &str = "\(.*\)";$/\1/p' "$FIXTURE")"
LEDGER_DIR="$REPO/target/.icrc1-ledger-cache/$LEDGER_TAG"
LEDGER_WASM="$LEDGER_DIR/ic-icrc1-ledger.wasm"
if [[ ! -f "$LEDGER_WASM" ]]; then
  step "Downloading the ICRC ledger ($LEDGER_TAG)"
  mkdir -p "$LEDGER_DIR"
  curl --silent --show-error --fail --location \
    --output "$LEDGER_DIR/ic-icrc1-ledger.wasm.gz" \
    "https://github.com/dfinity/ic/releases/download/$LEDGER_TAG/ic-icrc1-ledger.wasm.gz"
  echo "$LEDGER_SHA  $LEDGER_DIR/ic-icrc1-ledger.wasm.gz" | shasum -a 256 -c - >/dev/null
  # The tests read the same cache and trust the file they find there, so it
  # only gets its name once it is whole.
  gunzip -c "$LEDGER_DIR/ic-icrc1-ledger.wasm.gz" >"$LEDGER_WASM.tmp"
  mv "$LEDGER_WASM.tmp" "$LEDGER_WASM"
fi

# ---------------------------------------------------------------------------
# A throwaway dfx project next to the repo: both canisters are declared
# there, so the repo's dfx.json and your dfx identities stay untouched.
# ---------------------------------------------------------------------------

export DFX_CONFIG_ROOT="$WORK/config"
export DFX_WARNING=-mainnet_plaintext_identity
# Every call below must hit the throwaway local replica, whatever network
# the caller's environment selects.
export DFX_NETWORK=local

# The ledger wasm embeds its Candid interface; extract it so dfx can type
# the calls.
python3 -I - "$LEDGER_WASM" >"$WORK/ledger.did" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
def leb(i):
    value = shift = 0
    while True:
        byte = data[i]
        i += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, i
i = 8
while i < len(data):
    section = data[i]
    size, i = leb(i + 1)
    end = i + size
    if section == 0:
        name_len, j = leb(i)
        if data[j:j + name_len].endswith(b"candid:service"):
            sys.stdout.write(data[j + name_len:end].decode())
            break
    i = end
PY

jq -n --arg escrow_wasm "$ESCROW_WASM" --arg escrow_did "$REPO/src/escrow/escrow.did" \
  --arg ledger_wasm "$LEDGER_WASM" --arg ledger_did "$WORK/ledger.did" \
  --argjson local "$(jq '.networks.local' dfx.json)" '{
    version: 1,
    canisters: {
      escrow: { type: "custom", wasm: $escrow_wasm, candid: $escrow_did, metadata: [{ name: "candid:service" }] },
      ledger: { type: "custom", wasm: $ledger_wasm, candid: $ledger_did, metadata: [{ name: "candid:service" }] }
    },
    networks: { local: $local }
  }' >"$WORK/dfx.json"
cd "$WORK"

if dfx ping local >/dev/null 2>&1; then
  echo "A local replica is already running on the demo's port. Stop it with 'dfx stop' first." >&2
  exit 1
fi

step "Starting a clean local replica"
STARTED_REPLICA=true
quietly dfx start --clean --background
say "replica up"

for name in admin payer recipient arb1 arb2 arb3; do
  quietly dfx identity new "demo-$name" --storage-mode plaintext
done
quietly dfx identity use demo-admin
principal_of() { dfx identity get-principal --identity "demo-$1"; }
ADMIN="$(dfx identity get-principal)"
PAYER="$(principal_of payer)"
RECIPIENT="$(principal_of recipient)"

step "Installing the escrow and a demo ICRC ledger"
quietly dfx deploy escrow
ESCROW="$(dfx canister id escrow)"
say "escrow $ESCROW"

FEE=10000
account() { echo "record { owner = principal \"$1\"; subaccount = null }"; }
quietly dfx deploy ledger --argument "(variant { Init = record {
  minting_account = $(account "$ADMIN");
  fee_collector_account = null;
  transfer_fee = $FEE;
  decimals = opt 8;
  max_memo_length = null;
  token_symbol = \"DEMO\";
  token_name = \"Demo Token\";
  metadata = vec {};
  initial_balances = vec {
    record { $(account "$PAYER"); 1_000_000_000_000 };
    record { $(account "$RECIPIENT"); 1_000_000_000_000 };
  };
  feature_flags = opt record { icrc2 = true };
  maximum_number_of_accounts = null;
  accounts_overflow_trim_quantity = null;
  archive_options = record {
    num_blocks_to_archive = 1_000;
    trigger_threshold = 10_000;
    max_message_size_bytes = null;
    cycles_for_archive_creation = null;
    node_max_memory_size_bytes = null;
    controller_id = principal \"$ADMIN\";
    more_controllers = null;
    max_transactions_per_response = null;
  };
} })"
LEDGER="$(dfx canister id ledger)"
say "ledger $LEDGER (symbol DEMO, fee $FEE)"

# ---------------------------------------------------------------------------
# Call helpers
# ---------------------------------------------------------------------------

escrow() {
  local who="$1" method="$2" arg="$3"
  dfx canister call --identity "$who" escrow "$method" "$arg" --output json
}
ledger() {
  local who="$1" method="$2" arg="$3"
  dfx canister call --identity "$who" ledger "$method" "$arg" --output json
}
balance() { ledger demo-admin icrc1_balance_of "($(account "$1"))" | tr -d '"_'; }
approve() {
  ledger "$1" icrc2_approve "(record { spender = $(account "$ESCROW"); amount = $2 : nat })" >/dev/null
}
# The escrow answers a refusal with `Err`, which dfx does not count as a failure.
check_ok() { jq -e 'has("Ok") or error("unexpected reply: \(.)")' >/dev/null; }
ok_field() { jq -r ".Ok.$1 // error(\"unexpected reply: \\(.)\")"; }
# Thousands separators without depending on the system locale.
grouped() {
  local n="$1" out=""
  while ((n >= 1000)); do
    out=",$(printf '%03d' $((n % 1000)))$out"
    n=$((n / 1000))
  done
  echo "$n$out"
}
signed() {
  if (($1 < 0)); then echo "-$(grouped $((-$1)))"; else echo "+$(grouped "$1")"; fi
}
snapshot() {
  PAYER_BEFORE="$(balance "$PAYER")"
  RECIPIENT_BEFORE="$(balance "$RECIPIENT")"
}
show_changes() {
  say "payer $(signed $(($(balance "$PAYER") - PAYER_BEFORE)))   recipient $(signed $(($(balance "$RECIPIENT") - RECIPIENT_BEFORE)))   $*"
}
deal_args() {
  echo "(record { amount = $1 : nat; asset = variant { Icrc = principal \"$LEDGER\" }; expires_at_ns = $2 : nat64; payer = $3; recipient = $4; title = null; note = null; panel_size = null })"
}
now_ns() { echo "$(($(date +%s) * 1000000000))"; }

AMOUNT=1000000000
# Generous allowances: the canister pulls only what the deal needs.
ALLOWANCE=2000000000
DAY_NS=86400000000000

# ---------------------------------------------------------------------------
# Setup: short dispute windows and three arbitrators
# ---------------------------------------------------------------------------

step "Accepting the demo ledger, configuring 20-second dispute windows and registering three arbitrators"
escrow demo-admin admin_add_allowed_ledger "(record { ledger = principal \"$LEDGER\" })" | check_ok
CONFIG="$(dfx canister call escrow config |
  sed -E 's/evidence_window_ns = [0-9_]+/evidence_window_ns = 20_000_000_000/; s/voting_window_ns = [0-9_]+/voting_window_ns = 20_000_000_000/')"
dfx canister call escrow update_config "$CONFIG" --output json | check_ok
for arb in arb1 arb2 arb3; do
  escrow demo-admin admin_register_arbitrator "(record { \"principal\" = principal \"$(principal_of "$arb")\" })" | check_ok
done
say "fees: $(escrow demo-admin get_fees '()' | jq -c .)"

new_funded_deal() {
  approve demo-payer "$ALLOWANCE"
  local id
  id="$(escrow demo-payer create_deal "$(deal_args "$AMOUNT" "$(($(now_ns) + DAY_NS))" null "opt principal \"$RECIPIENT\"")" | ok_field id)"
  approve demo-recipient "$ALLOWANCE"
  escrow demo-recipient consent_deal "(record { deal_id = $id : nat64 })" | ok_field status >/dev/null
  echo "$id"
}
status_of() { escrow demo-payer get_deal "($1 : nat64)" | jq -r '.Ok.status | keys[0]'; }

# ---------------------------------------------------------------------------
# 1. Both parties sign Yes
# ---------------------------------------------------------------------------

step "1. A deal both parties sign Yes"
say "amount $(grouped "$AMOUNT"), ledger fee $(grouped "$FEE") per transfer or approval"
snapshot
DEAL="$(new_funded_deal)"
say "deal $DEAL created by the payer and accepted by the recipient: $(status_of "$DEAL")"
escrow demo-recipient sign_yes "(record { deal_id = $DEAL : nat64 })" | check_ok
say "recipient signs Yes: $(status_of "$DEAL")"
escrow demo-payer sign_yes "(record { deal_id = $DEAL : nat64 })" | check_ok
say "payer signs Yes: $(status_of "$DEAL")"
show_changes "(net change since before the deal)"

# ---------------------------------------------------------------------------
# 2. A dispute decided by the panel
# ---------------------------------------------------------------------------

step "2. A deal the parties disagree on"
snapshot
DEAL="$(new_funded_deal)"
show_changes "(deal $DEAL funded: amount and reserves deposited)"
escrow demo-recipient sign_yes "(record { deal_id = $DEAL : nat64 })" | check_ok
escrow demo-payer sign_no "(record { deal_id = $DEAL : nat64 })" | check_ok
DISPUTE="$(escrow demo-payer get_deal "($DEAL : nat64)" | jq -r '.Ok.dispute[0]')"
say "recipient signs Yes, payer signs No: $(status_of "$DEAL"), dispute $DISPUTE opened with a random panel"
escrow demo-recipient submit_evidence "(record { dispute_id = $DISPUTE : nat64; note = opt \"Delivered on time, tracking attached.\"; artefact_url = null; artefact_sha256 = null })" | check_ok
say "recipient submits evidence; waiting for the evidence window to close"
sleep 22
for arb in arb1 arb2 arb3; do
  escrow "demo-$arb" cast_vote "(record { dispute_id = $DISPUTE : nat64; vote = variant { ConcludedCorrectly } })" | check_ok
done
say "the three arbitrators vote that the deal concluded correctly; waiting for the voting window"
sleep 22
escrow demo-payer finalize_dispute "(record { dispute_id = $DISPUTE : nat64 })" | check_ok
say "dispute finalized: $(status_of "$DEAL")"
for arb in arb1 arb2 arb3; do
  say "arbitrator $arb $(signed "$(balance "$(principal_of "$arb")")")"
done
show_changes "(net change since before the deal)"

# ---------------------------------------------------------------------------
# 3. A tip nobody claims is refunded after the timeout
# ---------------------------------------------------------------------------

step "3. A tip nobody claims"
snapshot
approve demo-payer "$ALLOWANCE"
TIP="$(escrow demo-payer create_deal "$(deal_args "$AMOUNT" "$(($(now_ns) + 15000000000))" null null)" | ok_field id)"
show_changes "(tip $TIP locked for 15 seconds: $(status_of "$TIP"))"
sleep 17
escrow demo-payer reclaim_deal "(record { deal_id = $TIP : nat64 })" | check_ok
say "after the timeout the payer reclaims it: $(status_of "$TIP")"
show_changes "(net change since before the tip)"

step "Done. Stopping the replica."
