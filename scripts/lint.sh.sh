#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

# A sourced file is not followed: its path is only known at run time.
./scripts/format.sh.sh --list | xargs shellcheck -e SC1090 -e SC1091
