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

# A metadata-only catalog plan may use an explicit family, never a
# matching relative checkout that happens to exist in the caller's cwd.
mkdir -p packages/demo
printf 'build() { CC=clang make; }\n' >packages/demo/PKGBUILD
"$engine" -B --dry-run --leaf --build-dir "$work/build" --state-dir "$work/state" demo >out
grep -Fxq 'toolchain: -' out
"$engine" -B --dry-run --leaf --toolchain gcc --build-dir "$work/build" --state-dir "$work/state" demo >out
grep -Fxq 'toolchain: gcc' out
grep -Fxq 'toolchain-identity: -' out

mkdir -p db/local/demo-0-1
printf '%%NAME%%\ndemo\n\n%%VERSION%%\n0-1\n\n%%PROVIDES%%\nlibdemo.so=1-64\n' >db/local/demo-0-1/desc
touch db/local/demo-0-1/files
cat >pacman-conf <<'STUB'
#!/bin/sh
[ "$1" = DBPath ] || exit 1
printf '%s/db\n' "$PWD"
STUB
chmod +x pacman-conf
printf 'pkgbase = demo\npkgver = 999\npkgrel = 1\npkgname = demo\n' >packages/demo/.SRCINFO
"$engine" -B --dry-run --leaf --build-dir "$work/build" --state-dir "$work/state" demo >out 2>err
grep -Fq 'this plan builds 1-1 ' err
if grep -q '999' err; then cat err >&2; exit 1; fi

# update_stock_batch_outcomes: one configured query for all eligible
# curated stock names. Owners retain their independent diagnostics.
if ! /usr/bin/sudo -n true; then
    echo "SKIP stock update checks require sudo for a root-owned fixture"
    exit 0
fi
python3 - <<'PY'
import copy
import json
from pathlib import Path

db = Path('db').resolve()
manifest = json.loads(Path('manifest.json').read_text())
template = manifest['recipes'][0]
owners = {}
for name, stock in [('alpha', 'shared'), ('beta', 'shared'), ('gamma', 'other'), ('omega', 'missing')]:
    entry = copy.deepcopy(template)
    entry.update(id=name, path=f'packages/{name}', stock={name: stock})
    entry['srcinfo']['base']['pkgbase'] = [name]
    entry['srcinfo']['outputs'] = {name: {}}
    manifest['recipes'].append(entry)
    local = db / 'local' / f'{name}-1-1'
    local.mkdir()
    (local / 'desc').write_text(f'%NAME%\n{name}\n\n%VERSION%\n1-1\n')
    (local / 'files').touch()
    s = local.stat()
    identity = dict(device=s.st_dev, inode=s.st_ino, modified_seconds=s.st_mtime_ns//10**9,
                    modified_nanoseconds=s.st_mtime_ns%10**9)
    owners[name] = dict(version='0:1-1', recipe=name, archive_sha256='a'*64, run_id='test',
                        identity=identity)
Path('manifest.json').write_text(json.dumps(manifest))
Path('owners.json').write_text(json.dumps(dict(format=1, targets={str(db): dict(owners=owners, graph={})})))
PY
mkdir -p state
/usr/bin/sudo -n /usr/bin/install -m644 owners.json state/ownership.json
cat >pacman-conf <<'STUB'
#!/bin/sh
[ "$*" = DBPath ] || [ "$*" = "DBPath --config $PWD/pacman.conf" ] || exit 100
printf '%s/db\n' "$PWD"
STUB
cat >pacman <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
operation=
configured=
names=()
while (( $# )); do
    case $1 in
        --config) [[ $2 == "$PWD/pacman.conf" ]]; configured=1; shift ;;
        -Si|-Syu) operation=$1 ;;
        --noconfirm) ;;
        *) names+=("$1") ;;
    esac
    shift
done
[[ $configured && $operation ]]
printf '%s %s\n' "$operation" "${names[*]}" >>pacman.calls
if [[ $operation == -Syu ]]; then
    touch stock-transaction-done
    exit 0
fi
if [[ -f database-failure ]]; then
    printf 'error: failed to initialize alpm library\n' >&2
    exit 1
fi
printf "warning: fixture optional repo notice\n" >&2
rc=0
for name in "${names[@]}"; do
    case $name in
        shared) version=2-1 ;;
        other) version=1-1 ;;
        missing) printf "error: package '%s' was not found\n" "$name" >&2; rc=1; continue ;;
        *) exit 100 ;;
    esac
    printf 'Name            : %s\nVersion         : %s\nArchitecture    : any\n\n' "$name" "$version"
done
exit "$rc"
STUB
chmod +x pacman pacman-conf

: >pacman.calls
"$engine" -Qu --state-dir "$work/state" --config "$work/pacman.conf" >out 2>err
printf 'alpha\nbeta\n' >expected
cmp expected out
grep -E 'rebuild (alpha|beta) for|absent from the sync databases' err >actual
sed 's/^.*gsa: //' actual >verdicts
printf '%s\n' 'rebuild alpha for alpha: shared 2-1 is newer than 0:1-1' \
    'rebuild beta for beta: shared 2-1 is newer than 0:1-1' \
    'omega: stock package missing is absent from the sync databases' >expected-verdicts
cmp expected-verdicts verdicts
[[ $(wc -l <pacman.calls) == 1 ]]
grep -Fxq -- '-Si missing other shared' pacman.calls

for action in -Su -Syu; do
    : >pacman.calls
    plan "$action" --leaf >out 2>err
    grep -E 'rebuild (alpha|beta) for|absent from the sync databases' err |
        sed 's/^.*gsa: //' >verdicts
    cmp expected-verdicts verdicts
    grep -Fxq -- '-Si missing other shared' pacman.calls
    [[ $(wc -l <pacman.calls) == 1 ]]
done

touch database-failure
: >pacman.calls
"$engine" -Qu --state-dir "$work/state" --config "$work/pacman.conf" >out 2>err
[[ ! -s out ]]
grep -E '^[^:]*gsa: (alpha|beta|gamma|omega): pacman -Si returned exit status: 1$' err |
    sed 's/^.*gsa: //' >verdicts
printf '%s: pacman -Si returned exit status: 1\n' alpha beta gamma omega >expected-verdicts
cmp expected-verdicts verdicts
[[ $(wc -l <pacman.calls) == 1 ]]

: >pacman.calls
/usr/bin/sudo -n env "PATH=$PATH" "GSA_CONF=$GSA_CONF" "XDG_CACHE_HOME=$XDG_CACHE_HOME" \
    "$engine" -Syu --state-dir "$work/state" --build-dir "$work/build" --config "$work/pacman.conf" >out 2>err
grep -Fxq 'No GSA-owned recipes need rebuilding.' out
[[ -f stock-transaction-done ]]
printf '%s\n' '-Syu ' '-Si missing other shared' >expected-calls
cmp expected-calls pacman.calls

# The ownership path applies the same stock batch to a local recipe store.
rm database-failure
: >gsa.conf
mkdir -p config
: >config/build-defaults.conf
printf 'version = 1\n' >config/recipe-store.toml
for spec in alpha:shared beta:shared gamma:other omega:missing; do
    name=${spec%:*}
    stock=${spec#*:}
    mkdir -p "packages/$name"
    printf 'id = "%s"\ngroups = ["stable"]\nupdate_mode = "stable"\n[stock]\n%s = "%s"\n' \
        "$name" "$name" "$stock" >"packages/$name/gsa.toml"
    printf 'pkgname=%s\npkgver=1\npkgrel=1\narch=(any)\n' "$name" >"packages/$name/PKGBUILD"
    printf 'pkgbase = %s\n\tpkgver = 1\n\tpkgrel = 1\n\tarch = any\npkgname = %s\n' \
        "$name" "$name" >"packages/$name/.SRCINFO"
done
rm packages/demo/PKGBUILD packages/demo/.SRCINFO
: >pacman.calls
"$engine" -Qu --state-dir "$work/state" --config "$work/pacman.conf" >out 2>err
cmp expected out
[[ $(wc -l <pacman.calls) == 1 ]]
grep -Fxq -- '-Si missing other shared' pacman.calls
