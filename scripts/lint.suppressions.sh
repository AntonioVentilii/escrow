#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

print_help() {
  cat <<-EOF

	Checks that nobody silences a lint or skips a test (code standard, rules 6 and 10). The limits
	are what the code has today: lower them when one goes away, never raise them.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

# Counts every occurrence, not every matching line. git grep exits 1 when there is none.
count() {
  { git grep -h -o -E "$@" || true; } | wc -l | tr -d ' '
}

status=0
check() {
  local what=$1 limit=$2 found
  shift 2
  found="$(count "$@")"
  if ((found > limit)); then
    echo "ERROR: $found $what, the limit is $limit."
    status=1
  fi
}

check "suppressed lints in src/escrow/src" 3 '#!?\[(allow|expect)\(' -- src/escrow/src
check "suppressed lints in src/escrow/tests" 2 '#!?\[(allow|expect)\(' -- src/escrow/tests
check "skipped tests" 0 '#\[ignore' -- src
check "suppressed shellcheck warnings" 0 'shellcheck disable' -- scripts ':!scripts/lint.suppressions.sh'

exit "$status"
