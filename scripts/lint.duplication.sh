#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$(realpath "$0")")/.."

# The threshold in .jscpd.json is today's share of duplicated lines, rounded up. Lower it whenever a
# duplicate goes away; never raise it.
npx jscpd --config .jscpd.json src
