#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export HOME=$tmp XDG_CACHE_HOME=$tmp/cache GSA_CONF=$tmp/gsa.conf GSA_STATE_DIR=$tmp/state PATH=$tmp:$PATH
export GSA_BUILD_DIR="$tmp/build"
printf 'recipe_manifest_url = https://example.invalid/catalog\nbuild_dir = %s/build\nsrcdest = %s/sources\n' "$tmp" "$tmp" >gsa.conf
cat >curl <<'CURL'
#!/bin/sh
echo '{"format":1,"recipes":[{"id":"demo","path":"packages/demo","groups":["stable"],"update_mode":"stable","stock":{},"srcinfo":{"base":{"pkgbase":["demo"],"pkgver":["1"],"pkgrel":["1"],"source":["a::git+https://example.invalid/repo","b::git+https://example.invalid/repo","https://example.invalid/src.zip","unrelated::git+https://example.invalid/unrelated"]},"outputs":{"demo":{}}},"bundle":{"url":"https://example.invalid/demo.tar.gz","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"shared":{"config/build-defaults.conf":""}}'
CURL
chmod +x curl
mkdir -p packages/demo/src state sources
mkdir -p build/build/demo
git init -q --bare sources/unrelated
git -C sources/unrelated remote add origin https://example.invalid/other
git init -q --bare sources/a
git -C sources/a remote add origin https://example.invalid/repo
touch packages/demo/.srcinfo.err sources/src.zip
"$engine" -Ma >audit
grep -F 'scope=catalog' audit
grep -F 'state-integrity' audit
if grep -F '.srcinfo.err' audit; then exit 1; fi
for action in '-Mc demo' '-Mcc' '-Mccc' '-Mm'; do
    read -r -a args <<<"$action"
    "$engine" "${args[@]}" --dry-run >plan
    case $action in
        "-Mc demo") grep -F "$tmp/build/build/demo" plan ;;
        -Mccc) grep -F "$tmp/sources/src.zip" plan; grep -F "$tmp/sources/unrelated keep" plan ;;
        -Mm) grep -F "$tmp/sources/b" plan ;;
    esac
    if grep -F 'packages/demo' plan; then exit 1; fi
done
