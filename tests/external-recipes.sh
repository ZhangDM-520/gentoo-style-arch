#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"
rr2_stub_knob GSA_FAKE_EXTERNAL_ROOT "external recipes fixture: isolated remotes, database and log"

engine=${GSA_TEST_GSA_BIN:-$(command -v gsa)}
engine=$(realpath "$engine")
fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-external-recipes.XXXXXX")
cleanup() {
    if [[ -d $fixture/state ]] && /usr/bin/sudo -n true 2>/dev/null; then
        /usr/bin/sudo -n chown -R -- "$(id -u):$(id -g)" "$fixture/state" "$fixture/db/local"
    fi
    rm -rf -- "$fixture"
}
trap cleanup EXIT
fail() { printf '%s\n' "$*" >&2; exit 1; }
assert_absent() {
    if grep -Eq "$1" "$2"; then
        fail "unexpected $1 in $2"
    fi
}

export GSA_FAKE_EXTERNAL_ROOT="$fixture"
export XDG_CACHE_HOME="$fixture/cache" XDG_STATE_HOME="$fixture/user-state"
export GSA_STATE_DIR="$fixture/state" GSA_BUILD_DIR="$fixture/build" GSA_CONF="$fixture/gsa.conf"
export GSA_BUILD_HISTORY=off
export GIT_CONFIG_COUNT=0
mkdir -p "$fixture"/{bin,db/{local,sync},descs,remotes,sysroot,outside,build}
touch "$GSA_CONF"
printf '[options]\nDBPath = %s/db\n[core]\n' "$fixture" >"$fixture/pacman.conf"

recipe() {
    local base=$1 output=$2 version=$3 depends=${4:-} provides=${5:-}
    local dir="$fixture/remotes/$base"
    mkdir -p "$dir"
    cat >"$dir/PKGBUILD" <<PKG
pkgbase=$base
pkgname=$output
pkgver=$version
pkgrel=1
arch=(any)
source=()
PKG
    {
        printf 'pkgbase = %s\npkgver = %s\npkgrel = 1\narch = any\n' "$base" "$version"
        [[ -z $depends ]] || printf 'depends_x86_64 = %s\n' "$depends"
        [[ -z $provides ]] || printf 'provides = %s\n' "$provides"
        printf 'pkgname = %s\n' "$output"
    } >"$dir/.SRCINFO"
    /usr/bin/git -C "$dir" init -q
    /usr/bin/git -C "$dir" add .
    /usr/bin/git -C "$dir" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm recipe
    /usr/bin/git -C "$dir" tag "$version-1"
}

sync_package() {
    local name=$1 base=$2 version=$3
    mkdir -p "$fixture/descs/$name-$version"
    printf '%%FILENAME%%\n%s.pkg.tar.zst\n\n%%NAME%%\n%s\n\n%%BASE%%\n%s\n\n%%VERSION%%\n%s\n' \
        "$name" "$name" "$base" "$version" >"$fixture/descs/$name-$version/desc"
}

recipe external-aur external-aur 1 'fixture-provider>=2'
recipe external-stock external-split 2 'fixture-installed>=3' 'fixture-provider=2'
recipe external-bad external-bad 1
recipe external-parent external-parent 1 external-aur
recipe external-cycle-a external-cycle-a 1 external-cycle-b
recipe external-cycle-b external-cycle-b 1 external-cycle-a
recipe external-ambiguous external-ambiguous 1 fixture-ambiguous
recipe external-alt-one external-alt-one 1 '' fixture-ambiguous
recipe external-alt-two external-alt-two 1 '' fixture-ambiguous
sync_package external-split external-stock 2-1
printf '\n%%PROVIDES%%\nfixture-provider=2\n' >>"$fixture/descs/external-split-2-1/desc"
# Include a GSA-name collision that would otherwise make a failing official fetch.
sync_package fixture-curated fixture-curated 1-1
for pkg in external-alt-one external-alt-two; do
    sync_package "$pkg" "$pkg" 1-1
    printf '\n%%PROVIDES%%\nfixture-ambiguous\n' >>"$fixture/descs/$pkg-1-1/desc"
done
tar -cf "$fixture/db/sync/core.db" -C "$fixture/descs" external-split-2-1 fixture-curated-1-1 \
    external-alt-one-1-1 external-alt-two-1-1
mkdir "$fixture/db/local/fixture-installed-3-1"
printf '%%NAME%%\nfixture-installed\n\n%%VERSION%%\n3-1\n' >"$fixture/db/local/fixture-installed-3-1/desc"

cat >"$fixture/bin/git" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
args=()
for arg; do
    case "$arg" in
        https://gitlab.archlinux.org/archlinux/packaging/packages/*.git|https://aur.archlinux.org/*.git)
            base=${arg##*/}
            printf 'fetch %s %s\n' "$base" "${arg%/*}" >>"$GSA_FAKE_EXTERNAL_ROOT/log"
            arg="$GSA_FAKE_EXTERNAL_ROOT/remotes/${base%.git}"
            ;;
    esac
    args+=("$arg")
done
exec /usr/bin/git "${args[@]}"
STUB

cat >"$fixture/bin/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf 'rpc %s\n' "$*" >>"$GSA_FAKE_EXTERNAL_ROOT/log"
for arg; do
    case "$arg" in
        'arg[]=external-aur'|'arg[]=external-bad'|'arg[]=external-parent'|'arg[]=external-cycle-'*|'arg[]=external-ambiguous')
            name=${arg#*=}
            printf '{"results":[{"Name":"%s","PackageBase":"%s","Version":"1-1"}]}\n' "$name" "$name"
            exit 0
            ;;
        'arg[]=outage')
            printf 'simulated AUR outage\n' >&2
            exit 22
            ;;
    esac
done
printf '{"results":[]}\n'
STUB

cat >"$fixture/bin/pacman-conf" <<'STUB'
#!/usr/bin/env bash
set -eu
case "$1" in
    DBPath) printf '%s/db\n' "$GSA_FAKE_EXTERNAL_ROOT" ;;
    RootDir) printf '%s/sysroot\n' "$GSA_FAKE_EXTERNAL_ROOT" ;;
    --repo-list) printf 'core\n' ;;
    *) exit 1 ;;
esac
STUB

cat >"$fixture/bin/makepkg" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
root=$GSA_FAKE_EXTERNAL_ROOT
id=${PWD##*/}
printf 'build %s %s\n' "$id" "$*" >>"$root/log"
[[ $1 == -f && " $* " == *" --check "* ]] || exit 42
case "$id" in
    external-stock) output=external-split; version=2 ;;
    external-aur) output=$id; version=1
        [[ -f "$root/db/local/external-split-2-1/desc" ]] || exit 43 ;;
    external-bad) output=$id; version=1 ;;
    *) exit 44 ;;
esac
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
printf 'pkgbase = %s\npkgname = %s\npkgver = %s-1\narch = any\n' \
    "$id" "$output" "$version" >"$stage/.PKGINFO"
if [[ $id == external-bad ]]; then
    mkdir -p "$stage/usr/lib"
    cp "$root/bad.so" "$stage/usr/lib/"
    tar --zstd -cf "$PKGDEST/$output-$version-1-any.pkg.tar.zst" -C "$stage" .PKGINFO usr
else
    [[ $id != external-aur ]] || printf 'depend = external-split>=2\n' >>"$stage/.PKGINFO"
    tar --zstd -cf "$PKGDEST/$output-$version-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
fi
STUB

cat >"$fixture/bin/pacman" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
root=$GSA_FAKE_EXTERNAL_ROOT
[[ $1 == -U ]] || exit 1
for archive; do
    [[ $archive == *.pkg.tar.zst ]] || continue
    info=$(tar --zstd -xOf "$archive" .PKGINFO)
    name=$(sed -n 's/^pkgname = //p' <<<"$info")
    version=$(sed -n 's/^pkgver = //p' <<<"$info")
    printf 'install %s\n' "$name" >>"$root/log"
    entry="$root/db/local/$name-$version"
    mkdir -p "$entry"
    printf '%%NAME%%\n%s\n\n%%VERSION%%\n%s\n' "$name" "$version" >"$entry/desc"
    depends=$(sed -n 's/^depend = //p' <<<"$info")
    [[ -z $depends ]] || printf '\n%%DEPENDS%%\n%s\n' "$depends" >>"$entry/desc"
    printf '%%FILES%%\n' >"$entry/files"
done
STUB

cat >"$fixture/bin/sudo" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $1 == -n ]] || exit 91
shift
case "$1" in
    true) exit 0 ;;
    pacman) shift; exec "$GSA_FAKE_EXTERNAL_ROOT/bin/pacman" "$@" ;;
    *) exit 92 ;;
esac
STUB

chmod +x "$fixture/bin/"*
export PATH="$fixture/bin:$PATH"
cd "$fixture/outside"
opts=(--leaf --machine --config "$fixture/pacman.conf" --no-build-dir-prompt --no-prefetch)

"$engine" -S --dry-run "${opts[@]}" external-aur >"$fixture/plan" 2>"$fixture/notes"
[[ $(rr2_scalar order <"$fixture/plan") == 'external-stock external-aur' ]]
grep -q 'gsa: recipe dependency external-stock fixture-installed>=3 fixture-installed' "$fixture/notes"
grep -q '^fetch external-stock.git https://gitlab.archlinux.org/' "$fixture/log"
grep -q '^fetch external-aur.git https://aur.archlinux.org' "$fixture/log"
assert_absent '^build |^install ' "$fixture/log"
test ! -e "$GSA_STATE_DIR/ownership.json"

"$engine" -S --dry-run "${opts[@]}" external-split >"$fixture/official-plan" 2>&1
grep -qx 'order: external-stock' "$fixture/official-plan"
[[ $(grep -c '^fetch external-stock.git' "$fixture/log") == 1 ]]

make_workspace "$fixture/curated"
mkdir -p "$fixture/curated/packages/fixture-curated"
printf 'fixture-curated|packages/fixture-curated|misc|\n' >"$fixture/curated/config/topology.conf"
printf 'pkgname=fixture-curated\npkgver=1\npkgrel=1\narch=(any)\n' >"$fixture/curated/packages/fixture-curated/PKGBUILD"
(cd "$fixture/curated" && "$engine" -S --dry-run "${opts[@]}" fixture-curated) >"$fixture/curated-plan" 2>&1
grep -qx 'order: fixture-curated' "$fixture/curated-plan"
assert_absent '^fetch fixture-curated[.]git' "$fixture/log"

if "$engine" -S --dry-run "${opts[@]}" outage >"$fixture/error" 2>&1; then
    fail 'expected a transport failure'
fi
grep -q 'AUR lookup for outage: simulated AUR outage' "$fixture/error"

if "$engine" -S --dry-run "${opts[@]}" external-cycle-a >"$fixture/error" 2>&1; then
    fail 'expected the source dependency cycle to be refused'
fi
grep -q 'build-order cycle refused' "$fixture/error"
if "$engine" -S --dry-run "${opts[@]}" external-ambiguous >"$fixture/error" 2>&1; then
    fail 'expected the virtual provider ambiguity to be refused'
fi
grep -q 'ambiguous recipe providers: external-alt-one, external-alt-two' "$fixture/error"
"$engine" -S --dry-run "${opts[@]}" external-ambiguous external-alt-one >"$fixture/chosen" 2>&1
grep -qx 'order: external-alt-one external-ambiguous' "$fixture/chosen"


if ! /usr/bin/sudo -n true 2>/dev/null; then
    printf '%s\n' 'external recipes: planning checks passed, privileged checks skipped (sudo -n unavailable)'
    exit 0
fi
root_run() {
    /usr/bin/sudo -n env "PATH=$PATH" "GSA_FAKE_EXTERNAL_ROOT=$fixture" \
        "XDG_CACHE_HOME=$XDG_CACHE_HOME" "XDG_STATE_HOME=$XDG_STATE_HOME" \
        "GSA_STATE_DIR=$GSA_STATE_DIR" "GSA_BUILD_DIR=$GSA_BUILD_DIR" "GSA_CONF=$GSA_CONF" \
        GSA_BUILD_HISTORY=off "$engine" "$@"
}
pin=$(/usr/bin/git -C "$fixture/remotes/external-aur" rev-parse HEAD)
if root_run -S "${opts[@]}" external-aur >"$fixture/unapproved" 2>&1; then
    fail 'expected an unapproved AUR revision to be refused'
fi
grep -q "review revision $pin" "$fixture/unapproved"
[[ $(rr2_scalar rc <"$fixture/unapproved") == 3 ]]
assert_absent '^build |^install ' "$fixture/log"
parent=$(/usr/bin/git -C "$fixture/remotes/external-parent" rev-parse HEAD)
if root_run -S "${opts[@]}" --aur-pin "external-parent=$parent" external-parent >"$fixture/transitive" 2>&1; then
    fail 'expected a transitive unapproved AUR revision to be refused'
fi
grep -q "AUR external-aur: review revision $pin" "$fixture/transitive"
assert_absent '^build |^install ' "$fixture/log"


if ! root_run -S "${opts[@]}" --aur-pin "external-aur=$pin" external-aur >"$fixture/installed" 2>&1; then
    fail "$(cat "$fixture/installed")"
fi
[[ $(grep '^install ' "$fixture/log") == $'install external-split\ninstall external-aur' ]]
root_run -Qd --config "$fixture/pacman.conf" external-aur >"$fixture/ownership"
grep -q "origin external-aur aur external-aur $pin" "$fixture/ownership"

grep -q 'build-dependency external-aur fixture-provider>=2 external-split' "$fixture/ownership"
"$engine" --approve-external-recipe external-aur "$pin"
printf '%s\n' 'new revision' >"$fixture/remotes/external-aur/README"
repo="$fixture/remotes/external-aur"
/usr/bin/git -C "$repo" add README
/usr/bin/git -C "$repo" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm change
new=$(/usr/bin/git -C "$repo" rev-parse HEAD)
if root_run -S "${opts[@]}" --aur-pin "external-aur=$pin" external-aur >"$fixture/mismatch" 2>&1; then
    fail 'expected the old pin to refuse a changed AUR recipe'
fi
grep -q "differs from resolved $new" "$fixture/mismatch"
if root_run -S "${opts[@]}" external-aur >"$fixture/unapproved" 2>&1; then
    fail 'expected the old persisted approval to refuse a changed AUR recipe'
fi
grep -q "review revision $new" "$fixture/unapproved"
"$engine" --diff-external-recipe external-aur "$new" >"$fixture/review"
grep -q '^+new revision$' "$fixture/review"
assert_absent '^diff --git a/PKGBUILD ' "$fixture/review"
[[ $(grep -c '^install ' "$fixture/log") == 2 ]]

printf 'void unrelated(void) {}\n' | gcc -x c -shared -fPIC -nostdlib \
    -Wl,-soname,libgsa-fixture-absent.so.1 -o "$fixture/libabsent.so" -
printf 'extern void unrelated(void); void hook(void) { unrelated(); }\n' | \
    gcc -x c -shared -fPIC -nostdlib -o "$fixture/bad.so" - -x none "$fixture/libabsent.so"
bad_pin=$(/usr/bin/git -C "$fixture/remotes/external-bad" rev-parse HEAD)
if root_run -S "${opts[@]}" --aur-pin "external-bad=$bad_pin" external-bad >"$fixture/abi" 2>&1; then
    fail 'expected the ABI gate to refuse the missing library'
fi
grep -q 'libgsa-fixture-absent.so.1' "$fixture/abi"
assert_absent '^install external-bad' "$fixture/log"
printf '%s\n' 'external recipes: source precedence, sparse Git cache, source dependency order, AUR review, ownership, and ABI refusal verified'
