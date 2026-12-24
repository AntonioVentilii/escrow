#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

print_help() {
  cat <<-EOF

	Formats every shell script git tracks.

	Usage: $0 [--check | --list | --help]

	Options:
	  --check  Show what would change, and fail if anything would.
	  --list   List the shell scripts. scripts/lint.sh.sh checks the same ones.
	  --help   Show this help message and exit.

	EOF
}

list_files() {
  git ls-files | while IFS= read -r file; do
    if [[ "$file" = *.sh ]] || file "$file" | grep -qw Bourne; then echo "$file"; fi
  done
}

case "${1:-}" in
--help) print_help ;;
--list) list_files ;;
--check) list_files | tr '\n' '\0' | xargs -0 shfmt -i 2 -d ;;
"") list_files | tr '\n' '\0' | xargs -0 shfmt -i 2 -l -w ;;
*)
  print_help
  exit 1
  ;;
esac
