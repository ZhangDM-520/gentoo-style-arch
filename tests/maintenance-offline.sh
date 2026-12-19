#!/usr/bin/env bash
# Ordinary log and history operations have no recipe prerequisite.
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export GSA_CONF="$tmp/gsa.conf" GSA_STATE_DIR="$tmp/state" XDG_CACHE_HOME="$tmp/cache"
printf 'recipe_manifest_url = https://invalid.example/manifest.json\n' >gsa.conf
mkdir -p state/logs
echo retained >state/logs/retired.log
"$engine" -Ml >out
grep -F 'retired log ' out
"$engine" -Ml --tail retired >out
grep -F 'retired tail retained' out
"$engine" -Mh >out
grep -F 'runs empty' out
test ! -e "$XDG_CACHE_HOME/gsa/catalogs"
