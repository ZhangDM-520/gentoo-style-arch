#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
export GSA_CONF="$work/gsa.conf" XDG_CACHE_HOME="$work/cache" PATH="$work:$PATH"
unset GSA_RECIPE_CATALOG_SHA256
echo 'recipe_manifest_url = https://example.invalid/manifest.json' >gsa.conf
mkdir -p db/local build/pkgs
printf '[options]\nDBPath = %s/db\n' "$work" >pacman.conf
cat >curl <<'STUB'
#!/bin/sh
cat manifest.json
STUB
chmod +x curl
cat >manifest.json <<'JSON'
{"format":1,"recipes":[{"id":"demo","path":"packages/demo","groups":["stable"],"update_mode":"stable","stock":{},"srcinfo":{"base":{"pkgbase":["demo"],"pkgver":["1"],"pkgrel":["1"]},"outputs":{"demo":{},"demo-tools":{}}},"bundle":{"url":"https://example.invalid/demo.tar.gz","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"shared":{"config/build-defaults.conf":""}}
JSON
archive() {
    printf 'pkgbase = demo\npkgname = %s\npkgver = 1-1\narch = any\n' "$1" >.PKGINFO
    tar --zstd -cf "build/pkgs/$1-1-1-any.pkg.tar.zst" .PKGINFO
}
plan() {
    "$engine" "$@" --dry-run --state-dir "$work/state" --build-dir "$work/build" --config "$work/pacman.conf"
}
archive demo
rc=0
plan -U demo >out 2>&1 || rc=$?
[[ $rc == 3 ]] || { cat out; exit 1; }
grep -q 'partial-set .*demo-tools' out
archive demo-tools
plan -U demo >out
[[ $(sed '/^--- run record begin ---/,$d' out | grep -c '^demo install ok$') == 2 ]]
plan -Ua >out
[[ $(sed '/^--- run record begin ---/,$d' out | grep -c '^demo install ok$') == 2 ]]
plan -Uf --leaf build/pkgs/demo-1-1-any.pkg.tar.zst >out
grep -q '^demo install ok$' out
