#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
export HOME="$work" XDG_CACHE_HOME="$work/cache" PATH="$work:$PATH"
export GSA_CONF="$work/gsa.conf" GSA_STATE_DIR="$work/state" GSA_BUILD_DIR="$work/build"
unset GSA_RECIPE_CATALOG_SHA256
mkdir -p state db/local packages/unrelated
touch gsa.conf state/junk.tmp.1 packages/unrelated/.srcinfo.err
printf '#!/bin/sh\necho "$HOME/db"\n' >pacman-conf
printf '#!/bin/sh\necho network >>"$HOME/network"\nexit 1\n' >curl
cp curl git
chmod +x git curl pacman-conf
"$engine" -Md >report
grep -F "state/junk.tmp.1 stale-artifact tmp-artifact" report
grep -F "local-db health ok" report
grep -F "metadata unavailable" report
! grep -F unrelated report || exit 1
"$engine" -Md --fix --dry-run >plan
grep -F 'state/junk.tmp.1 prune stale-artifact' plan
grep -F "metadata unavailable" plan
[[ -e state/junk.tmp.1 && ! -e network ]]
# A warm cache permits verified recipe repairs only after revalidation.
printf 'recipe_manifest_url = https://example.invalid/catalog\n' >gsa.conf
cat >curl <<'CURL'
#!/bin/sh
echo call >>network
echo '{"format":1,"recipes":[{"id":"demo","path":"packages/demo","groups":["stable"],"update_mode":"stable","stock":{},"srcinfo":{"base":{"pkgbase":["demo"],"pkgver":["1"],"pkgrel":["1"]},"outputs":{"demo":{}}},"bundle":{"url":"https://example.invalid/demo.tar.gz","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"shared":{"config/build-defaults.conf":""}}'
CURL
"$engine" -Qt >/dev/null
if /usr/bin/sudo -n true 2>/dev/null; then
    find "$XDG_CACHE_HOME" -name '*.json' -type f -exec touch -d '2 hours ago' {} +
    cache_before=$(find "$XDG_CACHE_HOME" -type f -printf '%u %g %p %s %T@\n' | sort)
    for verb in -Md -Qt; do
        /usr/bin/sudo -n /usr/bin/env "PATH=$PATH" "XDG_CACHE_HOME=$XDG_CACHE_HOME" \
            "GSA_CONF=$GSA_CONF" "GSA_STATE_DIR=$GSA_STATE_DIR" "GSA_BUILD_DIR=$GSA_BUILD_DIR" \
            "$engine" "$verb" >"root-${verb#-}" 2>"root-${verb#-}.err"
        [[ $(wc -l <network) == 1 ]] || {
            printf 'warm %s under sudo contacted the remote\n' "$verb" >&2
            exit 1
        }
        [[ $(find "$XDG_CACHE_HOME" -type f -printf '%u %g %p %s %T@\n' | sort) = "$cache_before" ]]
    done
    if grep -Fq 'metadata unavailable' root-Md; then exit 1; fi
    grep -q '^demo|' root-Qt
    grep -Fq 'using stale cached recipe catalog' root-Qt.err
else
    printf 'catalog-doctor: SKIP root warm-cache checks (sudo unavailable)\n'
fi
"$engine" -Md --fix --dry-run >plan
[[ $(wc -l <network) == 2 ]]
if grep -F 'metadata unavailable' plan; then exit 1; fi
printf '#!/bin/sh\nexit 1\n' >curl
"$engine" -Md --fix --dry-run >plan 2>err
grep -F 'metadata unavailable' plan
grep -F 'state/junk.tmp.1 prune' plan
grep -F 'recipe repairs skipped' err
