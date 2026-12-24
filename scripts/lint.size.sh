#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

print_help() {
  cat <<-EOF

	Checks that no Rust file grows past the line cap (code standard, rule 9: no god files). A file
	listed in the baseline is over the cap already: it may shrink, never grow. When it shrinks, lower
	its number; when it fits under the cap, remove it.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

MAX_LINES=500

baseline() {
  case "$1" in
  src/escrow/src/ledger.rs) echo 915 ;;
  src/escrow/src/memory.rs) echo 1546 ;;
  src/escrow/src/services/deals.rs) echo 1799 ;;
  src/escrow/src/services/disputes.rs) echo 2729 ;;
  src/escrow/src/services/icrc7.rs) echo 623 ;;
  src/escrow/src/types/icrc7.rs) echo 557 ;;
  src/escrow/src/validation.rs) echo 2556 ;;
  src/escrow/tests/it/admin_treasury.rs) echo 571 ;;
  src/escrow/tests/it/deals_money_flow.rs) echo 1323 ;;
  src/escrow/tests/it/disputes_money_flow.rs) echo 1445 ;;
  src/escrow/tests/it/ledger_dedup.rs) echo 795 ;;
  src/escrow/tests/it/tips_money_flow.rs) echo 506 ;;
  src/escrow/tests/it/utils/icrc_ledger.rs) echo 764 ;;
  *) echo "$MAX_LINES" ;;
  esac
}

status=0
while IFS= read -r file; do
  lines="$(wc -l <"$file" | tr -d ' ')"
  limit="$(baseline "$file")"
  if ((lines > limit)); then
    echo "ERROR: $file has $lines lines, the limit is $limit."
    status=1
  fi
done < <(git ls-files '*.rs')

exit "$status"
