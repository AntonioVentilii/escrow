#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

print_help() {
  cat <<-EOF

	Checks for public functions, constants and types of the canister that only their own tests use
	(code standard, rule 9: no dead code). rustc cannot see them: the crate is also a library for the
	integration tests, so everything public counts as used.

	Left out: the endpoints under src/escrow/src/api/, which are the public interface, and fixtures.rs
	files, which are compiled only for the tests. An item is matched by
	name, so one that shares its name with another can go unnoticed.

	EOF
}

[[ "${1:-}" != "--help" ]] || {
  print_help
  exit 0
}

# Unused today. Remove an entry with the item; never add one.
KNOWN="account_owns_token arbitrator_count dispute_count with_disputes"

# The sources without their unit tests, which close each file, and without comments.
code="$(git ls-files 'src/escrow/src/*.rs' ':!*/fixtures.rs' | while IFS= read -r file; do
  awk '/^#\[cfg\(test\)\]$/ { exit } !/^[[:space:]]*\/\// { print }' "$file"
done)"
words="$(grep -oE '[A-Za-z_][A-Za-z0-9_]*' <<<"$code" | sort | uniq -c)"
integration_words="$(git grep -h -o -w -E '[A-Za-z_][A-Za-z0-9_]*' -- src/escrow/tests | sort -u)"

status=0
while IFS= read -r name; do
  uses="$(awk -v name="$name" '$2 == name { print $1 }' <<<"$words")"
  if ((uses <= 1)) && ! grep -qx "$name" <<<"$integration_words" && [[ " $KNOWN " != *" $name "* ]]; then
    echo "ERROR: $name is public and nothing uses it."
    status=1
  fi
done < <(git ls-files 'src/escrow/src/*.rs' ':!src/escrow/src/api/*/api.rs' ':!*/fixtures.rs' | xargs awk '
  FNR == 1 { tests = 0 }
  /^#\[cfg\(test\)\]$/ { tests = 1 }
  !tests' | sed -nE 's/^ *pub(\([a-z]+\))? (async |const )*(fn|const|static|struct|enum|type) ([A-Za-z_0-9]+).*/\4/p' | grep -vxE 'fn' | sort -u)

exit "$status"
