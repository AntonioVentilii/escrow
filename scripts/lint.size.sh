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
  src/escrow/src/memory.rs) echo 1418 ;;
  src/escrow/src/services/icrc7.rs) echo 581 ;;
  src/escrow/src/validation.rs) echo 2452 ;;
  src/escrow/tests/it/admin_treasury.rs) echo 511 ;;
  src/escrow/tests/it/ledger_dedup.rs) echo 783 ;;
  src/escrow/tests/it/utils/icrc_ledger.rs) echo 752 ;;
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
