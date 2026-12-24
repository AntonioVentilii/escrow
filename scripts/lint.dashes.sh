#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

BASELINE=scripts/lint.dashes.baseline

print_help() {
  cat <<-EOF

	Checks the dash rule of the code standard (rule 14) in every file git tracks: no em dash, and no
	en dash between spaces.

	Usage: $0 [--update]

	Options:
	  --update  Rewrite $BASELINE, the count of each file that already had some, after removing
	            dashes. It only lowers counts.
	  --help    Show this help message and exit.

	EOF
}

read -r -d '' COUNT_DASHES <<'PERL' || true
$n{$ARGV} += () = /\x{2014}|\s\x{2013}\s/g;
END { print "$n{$_} $_\n" for sort grep { $n{$_} } keys %n }
PERL

# Prints "<count> <file>" for every file with at least one. Reads whole files: a line can start or
# end with the dash.
counts() {
  git ls-files -z | xargs -0 perl -0777 -CSD -ne "$COUNT_DASHES"
}

limit_of() {
  awk -v file="$1" '$2 == file { limit = $1 } END { print limit + 0 }' "$BASELINE"
}

case "${1:-}" in
--help)
  print_help
  exit 0
  ;;
--update | "") ;;
*)
  print_help
  exit 1
  ;;
esac

# Read first: a failure inside the loop's input would pass for "no dashes".
found_counts="$(counts)"

status=0
lowered=""
while read -r found file; do
  [[ -n "$file" ]] || continue
  limit="$(limit_of "$file")"
  if ((found > limit)); then
    echo "ERROR: $file has $found em dashes or spaced en dashes, the limit is $limit."
    status=1
    found="$limit"
  fi
  ((found == 0)) || lowered+="$found $file"$'\n'
done <<<"$found_counts"

[[ "${1:-}" != "--update" ]] || printf '%s' "$lowered" >"$BASELINE"

exit "$status"
