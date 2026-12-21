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
make_workspace "$fixture/outside"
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
    if [[ $base == external-aur ]]; then
        sed -i '/^pkgname = external-aur/i checkdepends = external-split' "$dir/.SRCINFO"
        printf 'pkgname = sibling-b\nprovides = external-split\ndepends = sibling-c\ndepends = external-split\npkgname = sibling-c\ndepends = fixture-installed>=3\n' >>"$dir/.SRCINFO"
        sed -i 's/^pkgname=.*/pkgname=(external-aur sibling-b sibling-c)/' "$dir/PKGBUILD"
    fi
    if [[ $base == tool-suite ]]; then
        sed -i '/^pkgname =/i makedepends = tool-runner' "$dir/.SRCINFO"
        printf 'pkgname = tool-runner\n' >>"$dir/.SRCINFO"
        sed -i 's/^pkgname=.*/pkgname=(tool-client tool-runner)/' "$dir/PKGBUILD"
    fi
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
recipe external-bad external-bad 1 '' fixture-provider=2
recipe alternate-aur alternate-aur 1 '' external-aur
recipe outage-parent outage-parent 1 "outage>=2"
recipe external-parent external-parent 1 external-aur
recipe late-parent late-parent 1 sibling-b
recipe tool-suite tool-client 1
recipe tool-bootstrap tool-bootstrap 1 '' tool-runner
sync_package tool-client tool-suite 1-1
sync_package tool-runner tool-suite 1-1
for name in tool-client tool-runner; do echo >>"$fixture/descs/$name-1-1/desc"; done
sync_package tool-bootstrap tool-bootstrap 1-1
printf '\n%%PROVIDES%%\ntool-runner\n' >>"$fixture/descs/tool-bootstrap-1-1/desc"
recipe external-exact external-exact 1 external-split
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
    external-alt-one-1-1 external-alt-two-1-1 tool-client-1-1 tool-runner-1-1 tool-bootstrap-1-1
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

cat >"$fixture/bin/svn" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ $* == '--non-interactive info --show-item revision --revision HEAD https://example.invalid/source' ]]
cat "$GSA_FAKE_EXTERNAL_ROOT/svn-revision"
STUB

cat >"$fixture/bin/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf 'rpc %s\n' "$*" >>"$GSA_FAKE_EXTERNAL_ROOT/log"
for arg; do
    case "$arg" in
        'arg[]=sibling-b')
            printf '{"results":[{"Name":"sibling-b","PackageBase":"external-aur","Version":"1-1"}]}\n'
            exit 0 ;;
        'arg[]=outage-parent'|'arg[]=external-links'|'arg[]=late-parent'|'arg[]=alternate-aur'|'arg[]=external-aur'|'arg[]=external-bad'|'arg[]=external-parent'|'arg[]=external-exact'|'arg[]=external-cycle-'*|'arg[]=external-ambiguous')
            name=${arg#*=}
            printf '{"results":[{"Name":"%s","PackageBase":"%s","Version":"1-1"}]}\n' "$name" "$name"
            exit 0
            ;;
        https://example.invalid/manifest.json) cat "$GSA_FAKE_EXTERNAL_ROOT/catalog.json"; exit 0 ;;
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
    external-stock) output=external-split; version=$(sed -n 's/^pkgver = //p' .SRCINFO) ;;
    external-aur) output=$id; version=1
        [[ ! -e $root/fail-aur-update ]] || exit 45
        compgen -G "$root/db/local/external-split-*/desc" >/dev/null || exit 43 ;;
    external-links) output=$id; version=1
        [[ -L LICENSES/0BSD.txt ]] || exit 46 ;;
    external-bad|late-parent) output=$id; version=1 ;;
    *) exit 44 ;;
esac
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
printf 'pkgbase = %s\npkgname = %s\npkgver = %s-1\narch = any\n' \
    "$id" "$output" "$version" >"$stage/.PKGINFO"
if [[ $id == external-stock ]]; then
    printf 'provides = fixture-provider=%s\n' "$version" >>"$stage/.PKGINFO"
fi
if [[ $id == external-bad ]]; then
    mkdir -p "$stage/usr/lib"
    cp "$root/bad.so" "$stage/usr/lib/"
    tar --zstd -cf "$PKGDEST/$output-$version-1-any.pkg.tar.zst" -C "$stage" .PKGINFO usr
else
    [[ $id != external-aur ]] || printf 'depend = external-split>=2\n' >>"$stage/.PKGINFO"
    tar --zstd -cf "$PKGDEST/$output-$version-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
fi
if [[ $id == external-aur ]]; then
    for other in sibling-b sibling-c; do
        printf 'pkgbase = external-aur\npkgname = %s\npkgver = 1-1\narch = any\n' "$other" >"$stage/.PKGINFO"
        if [[ $other == sibling-b ]]; then
            echo 'provides = external-split' >>"$stage/.PKGINFO"
            printf 'depend = sibling-c\ndepend = external-split\n' >>"$stage/.PKGINFO"
        else
            echo 'depend = fixture-installed>=3' >>"$stage/.PKGINFO"
        fi
        tar --zstd -cf "$PKGDEST/$other-1-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
    done
fi
STUB

cat >"$fixture/bin/pacman" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
root=$GSA_FAKE_EXTERNAL_ROOT
if [[ $1 == -Sy ]]; then
    printf '%s\n' "$@" >>"$root/refresh-argv"
    printf 'pacman refresh output\n'
    [[ ! -e $root/fail-refresh ]] || exit 42
    exit 0
fi
[[ $1 != -Syu ]] || exit 0
[[ $1 == -U ]] || exit 1
for archive; do
    [[ $archive == *.pkg.tar.zst ]] || continue
    info=$(tar --zstd -xOf "$archive" .PKGINFO)
    name=$(sed -n 's/^pkgname = //p' <<<"$info")
    version=$(sed -n 's/^pkgver = //p' <<<"$info")
    printf 'install %s\n' "$name" >>"$root/log"
    entry="$root/db/local/$name-$version"
    for old in "$root/db/local/$name-"*; do
        if [[ -d $old ]]; then
            mv "$old" "$(mktemp -d "$root/state/retired.XXXXXX")/entry"
        fi
    done
    mkdir -p "$entry"
    printf '%%NAME%%\n%s\n\n%%VERSION%%\n%s\n' "$name" "$version" >"$entry/desc"
    depends=$(sed -n 's/^depend = //p' <<<"$info")
    [[ -z $depends ]] || printf '\n%%DEPENDS%%\n%s\n' "$depends" >>"$entry/desc"
    if [[ $name == external-aur && -e $root/bad-ownership-graph ]]; then
        cp "$entry/desc" "$root/clean-ownership-desc"
        printf 'invalid dependency\n' >>"$entry/desc"
    fi
    provides=$(sed -n 's/^provides = //p' <<<"$info")
    [[ -z $provides ]] || printf '\n%%PROVIDES%%\n%s\n' "$provides" >>"$entry/desc"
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
local_refusal_stays_local() {
    local dir="$fixture/local" id target rc
    make_workspace "$dir"
    for id in local-base Camel camel; do
        set_topology_record "$dir" "$id" misc
        printf 'pkgname=%s\npkgver=1\npkgrel=1\narch=(any)\nsource=()\n' "$id" >"$dir/packages/$id/PKGBUILD"
    done
    touch "$fixture/log"
    for target in local-base-snapshot CAMEL; do
        rc=0
        (cd "$dir" && "$engine" -S --dry-run "${opts[@]}" "$target") >"$fixture/error" 2>&1 || rc=$?
        [[ $rc == 2 ]] || fail "$target returned $rc"
        case $target in
            CAMEL) grep -Fq "ambiguous case-variant reference 'CAMEL'" "$fixture/error" ;;
            *) grep -Fq "'local-base' is not a snapshot" "$fixture/error" ;;
        esac || { cat "$fixture/error" >&2; fail "lost local refusal for $target"; }
        assert_absent '^(rpc|fetch) ' "$fixture/log"
        rc=0
        (cd "$dir" && "$engine" -S --dry-run "${opts[@]}" outage "$target") >"$fixture/error" 2>&1 || rc=$?
        [[ $rc == 2 ]] || fail "mixed selection with $target returned $rc"
        assert_absent '^(rpc|fetch) ' "$fixture/log"
    done
}
local_refusal_stays_local


"$engine" -S --dry-run "${opts[@]}" external-aur >"$fixture/plan" 2>"$fixture/notes"
[[ $(rr2_scalar order <"$fixture/plan") == 'external-stock external-aur' ]]
grep -q 'gsa: recipe dependency external-stock fixture-installed>=3 fixture-installed' "$fixture/notes"
grep -q '^fetch external-stock.git https://gitlab.archlinux.org/' "$fixture/log"
grep -q '^fetch external-aur.git https://aur.archlinux.org' "$fixture/log"
# The unselected sibling-b alone requires sibling-c. A later consumer can
# select sibling-b after external-aur has already been visited.
assert_absent 'dependency external-aur fixture-installed' "$fixture/notes"
assert_absent 'dependency external-aur sibling-c ' "$fixture/notes"
"$engine" -S --dry-run "${opts[@]}" external-aur late-parent >"$fixture/late" 2>&1 || fail "$(cat "$fixture/late")"
grep -q 'dependency external-aur fixture-installed>=3 fixture-installed' "$fixture/late" || fail "$(cat "$fixture/late")"
grep -q 'dependency external-aur sibling-c sibling-c' "$fixture/late" || fail "$(cat "$fixture/late")"
"$engine" -S --dry-run "${opts[@]}" tool-client >"$fixture/bootstrap" 2>&1 || fail "$(cat "$fixture/bootstrap")"
grep -qx 'order: tool-bootstrap tool-suite' "$fixture/bootstrap" || fail "$(cat "$fixture/bootstrap")"
grep -q 'dependency external-aur external-split external-split' "$fixture/late" || fail 'later sibling replaced independent tool binding'
# A requested AUR recipe cannot displace an official dependency provider.
"$engine" -S --dry-run "${opts[@]}" external-aur external-bad >"$fixture/provider-tier" 2>&1
grep -Eq '^order: .*external-stock .*external-aur' "$fixture/provider-tier" \
    || fail "$(cat "$fixture/provider-tier")"
assert_absent '^build |^install ' "$fixture/log"
test ! -e "$GSA_STATE_DIR/ownership.json"

"$engine" -S --dry-run "${opts[@]}" external-split >"$fixture/official-plan" 2>&1
grep -qx 'order: external-stock' "$fixture/official-plan"
[[ $(grep -c '^fetch external-stock.git' "$fixture/log") == 1 ]]

make_workspace "$fixture/curated"
mkdir -p "$fixture/curated/packages/fixture-curated"
set_topology_record "$fixture/curated" fixture-curated misc
printf 'pkgname=fixture-curated\npkgver=1\npkgrel=1\narch=(any)\n' >"$fixture/curated/packages/fixture-curated/PKGBUILD"
(cd "$fixture/curated" && "$engine" -S --dry-run "${opts[@]}" fixture-curated) >"$fixture/curated-plan" 2>&1
grep -qx 'order: fixture-curated' "$fixture/curated-plan"
assert_absent '^fetch fixture-curated[.]git' "$fixture/log"
cat >"$fixture/curated/packages/fixture-curated/.SRCINFO" <<'SRC'
pkgbase = fixture-curated
pkgver = 1
pkgrel = 1
arch = any
pkgname = fixture-curated
pkgname = external-split
arch = aarch64
SRC
(cd "$fixture/curated" && "$engine" -S --dry-run "${opts[@]}" external-exact) >"$fixture/arch-plan" 2>&1
if ! grep -qx 'order: external-stock external-exact' "$fixture/arch-plan"; then
    cat "$fixture/arch-plan" >&2
    fail 'an architecture-ineligible split output masked the official recipe'
fi


rc=0
"$engine" -S --dry-run "${opts[@]}" outage >"$fixture/error" 2>&1 || rc=$?
[[ $rc == 3 ]] || fail "AUR outage returned $rc"
grep -q 'AUR lookup for outage: simulated AUR outage' "$fixture/error"
rc=0
"$engine" -S --dry-run "${opts[@]}" outage-parent >"$fixture/error" 2>&1 || rc=$?
[[ $rc == 3 ]] || fail "dependency outage returned $rc"
grep -Fq "outage-parent: outage>=2: AUR lookup for outage: simulated AUR outage" "$fixture/error"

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


# A flat recipe's authored dependency resolves through the AUR exact name
# even when an explicitly selected AUR recipe advertises it virtually.
flat="$fixture/flat"
make_workspace "$flat"
printf 'version = 1\n' >"$flat/config/recipe-store.toml"
mkdir -p "$flat/packages/app"
printf 'id = "app"\ngroups = ["misc"]\ndepends = ["external-aur"]\n' >"$flat/packages/app/gsa.toml"
printf 'pkgname=app\npkgver=1\npkgrel=1\narch=(any)\n' >"$flat/packages/app/PKGBUILD"
printf 'pkgbase = app\npkgver = 1\npkgrel = 1\narch = any\npkgname = app\n' >"$flat/packages/app/.SRCINFO"
(cd "$flat" && "$engine" -S --dry-run "${opts[@]}" app alternate-aur) >"$fixture/flat-plan" 2>&1 \
    || fail "$(cat "$fixture/flat-plan")"
grep -q 'recipe external-aur aur external-aur ' "$fixture/flat-plan" \
    || fail "$(cat "$fixture/flat-plan")"
grep -Eq '^order: .*external-stock .*external-aur .*app( |$)' "$fixture/flat-plan" \
    || fail "$(cat "$fixture/flat-plan")"

if ! /usr/bin/sudo -n true 2>/dev/null; then
    printf '%s\n' 'external recipes: planning checks passed, privileged checks skipped (sudo -n unavailable)'
    exit 0
fi
root_run() {
    /usr/bin/sudo -n env "PATH=$PATH" "GSA_FAKE_EXTERNAL_ROOT=$fixture" \
        "XDG_CACHE_HOME=$XDG_CACHE_HOME" "XDG_STATE_HOME=$XDG_STATE_HOME" \
        "GSA_STATE_DIR=$GSA_STATE_DIR" "GSA_BUILD_DIR=$GSA_BUILD_DIR" "GSA_CONF=$GSA_CONF" \
        "CI=${GSA_FIXTURE_CI:-}" GSA_BUILD_HISTORY=off "$engine" "$@"
}
# -Sy works even when recipe configuration cannot be read.
printf 'invalid_config_key = yes\n' >"$fixture/unusable-gsa.conf"
GSA_CONF="$fixture/unusable-gsa.conf" root_run -Sy --config "$fixture/pacman.conf" \
    >"$fixture/refresh-output" 2>&1 || fail "$(cat "$fixture/refresh-output")"
expected_refresh=$(printf '%s\n' -Sy --noconfirm --config "$fixture/pacman.conf")
[[ $(cat "$fixture/refresh-argv") == "$expected_refresh" ]] \
    || fail "unexpected pacman refresh argv: $(cat "$fixture/refresh-argv")"
grep -qx 'pacman refresh output' "$fixture/refresh-output"
assert_absent '^--- run record begin ---$' "$fixture/refresh-output"
touch "$fixture/fail-refresh"
refresh_rc=0
GSA_CONF="$fixture/unusable-gsa.conf" root_run -Sy --config "$fixture/pacman.conf" \
    >"$fixture/refresh-failure" 2>&1 || refresh_rc=$?
[[ $refresh_rc == 42 ]] || fail "pacman refresh exit status changed to $refresh_rc"

pin=$(/usr/bin/git -C "$fixture/remotes/external-aur" rev-parse HEAD)
if root_run -S "${opts[@]}" external-aur >"$fixture/unapproved" 2>&1; then
    fail 'expected an unapproved AUR revision to be refused'
fi
grep -q "review revision $pin" "$fixture/unapproved"
[[ $(rr2_scalar rc <"$fixture/unapproved") == 3 ]]
assert_absent '^build |^install ' "$fixture/log"
# Closing the pager returns to the default-no question as the same revision.
cat >"$fixture/bin/less" <<'STUB'
#!/usr/bin/env bash
set -eu
printf 'pager uid=%s\n' "$EUID"
cat
read -r key </dev/tty
[[ $key == q ]]
echo 'pager closed'
STUB
chmod +x "$fixture/bin/less"
(
    rc=0
    export -f root_run
    export fixture engine
    printf 'q\nn\n' | TERM=xterm SHELL=/bin/bash timeout 30 script -qec \
        'root_run -S --leaf --config "$fixture/pacman.conf" --no-build-dir-prompt --no-prefetch --color=never external-aur' \
        /dev/null >"$fixture/tty" || rc=$?
    [[ $rc == 3 ]] || fail "$(cat "$fixture/tty")"
)
tr -d '\r' <"$fixture/tty" >"$fixture/review-tty"
grep -Fxq "pager uid=$UID" "$fixture/review-tty" || fail "$(cat "$fixture/review-tty")"
grep -Fq 'AUR recipe review' "$fixture/review-tty"
grep -Fxq 'pkgname=(external-aur sibling-b sibling-c)' "$fixture/review-tty"
awk '/pager closed/ { closed=1 } /Approve this AUR recipe revision\?/ { seen=closed; exit } END { exit !seen }' "$fixture/review-tty"
grep -Fq "revision $pin was declined" "$fixture/review-tty"
assert_absent '^build |^install ' "$fixture/log"

parent=$(/usr/bin/git -C "$fixture/remotes/external-parent" rev-parse HEAD)
if root_run -S "${opts[@]}" --aur-pin "external-parent=$parent" external-parent >"$fixture/transitive" 2>&1; then
    fail 'expected a transitive unapproved AUR revision to be refused'
fi
grep -q "AUR external-aur: review revision $pin" "$fixture/transitive"
assert_absent '^build |^install ' "$fixture/log"


touch "$fixture/bad-ownership-graph"
if ! root_run -S "${opts[@]}" --aur-pin "external-aur=$pin" external-aur >"$fixture/installed" 2>&1; then
    fail "$(cat "$fixture/installed")"
fi
[[ $(grep '^install ' "$fixture/log") == $'install external-split\ninstall external-aur' ]]
grep -q 'install landed; ownership bookkeeping incomplete' "$fixture/installed"
# Repair dependency metadata in place, retaining the landed package identity.
entry="$fixture/db/local/external-aur-1-1"
/usr/bin/sudo -n cp "$fixture/clean-ownership-desc" "$entry/desc"
managed="$fixture/managed"
make_workspace "$managed"
printf 'version = 1\n' >"$managed/config/recipe-store.toml"
for id in base-lib fixture-installed external-aur; do
    dir="$managed/packages/$id"
    mkdir -p "$dir"
    printf 'id = "%s"\ngroups = ["misc"]\n' "$id" >"$dir/gsa.toml"
    printf 'pkgname=%s\npkgver=1\npkgrel=1\narch=(any)\n' "$id" >"$dir/PKGBUILD"
    {
        printf 'pkgbase = %s\npkgver = 1\npkgrel = 1\narch = any\n' "$id"
        [[ $id == base-lib ]] || printf 'depends = base-lib\n'
        printf 'pkgname = %s\n' "$id"
    } >"$dir/.SRCINFO"
done
cp "$GSA_CONF" "$fixture/managed.conf"
printf 'project = %s\n' "$managed" >>"$fixture/managed.conf"
GSA_CONF="$fixture/managed.conf" root_run -Sl base-lib >"$fixture/managed-selection" 2>&1 || fail "$(cat "$fixture/managed-selection")"
if ! grep -Eq '^ *[0-9]+[.)]? +external-aur([[:space:]]|$)' "$fixture/managed-selection"; then
    fail "consumer with a confirmed ownership receipt missing from selection: $(cat "$fixture/managed-selection")"
fi
assert_absent '^ *[0-9]+[.)]? +fixture-installed([[:space:]]|$)' "$fixture/managed-selection"
root_run -Qd --config "$fixture/pacman.conf" external-aur >"$fixture/receipt-query"
grep -q "origin external-aur aur external-aur $pin" "$fixture/receipt-query" \
    || fail "ownership query omitted the confirmed receipt: $(cat "$fixture/receipt-query")"
root_run -Md --refresh-ownership --config "$fixture/pacman.conf" >"$fixture/recovery" 2>&1 || fail "$(cat "$fixture/recovery")"
if ! grep -q 'record external-aur' "$fixture/recovery"; then
    fail "ownership refresh did not recover the landed install: $(cat "$fixture/recovery")"
fi
root_run -Qd --config "$fixture/pacman.conf" external-aur >"$fixture/ownership"
grep -q "origin external-aur aur external-aur $pin" "$fixture/ownership"

grep -q 'build-dependency external-aur fixture-provider>=2 external-split' "$fixture/ownership"
grep -q 'build-dependency external-aur external-split external-split' "$fixture/ownership" || fail 'missing independent check tool'
grep -q 'external-split' "$fixture/pacman.conf" || fail 'missing selected output protection'
assert_absent 'sibling-[bc]|external-stock' "$fixture/pacman.conf"
root_run -Qd --config "$fixture/pacman.conf" >"$fixture/all-owners"
assert_absent 'owner sibling-[bc] ' "$fixture/all-owners"
root_run -Md --refresh-ownership --config "$fixture/pacman.conf" >"$fixture/second-refresh" 2>&1
grep -q 'ownership clean no dependency or ownership drift' "$fixture/second-refresh"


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
cat >"$fixture/catalog.json" <<'JSON'
{
  "format": 1,
  "shared": {
    "config/build-defaults.conf": ""
  },
  "recipes": [
    {
      "id": "unrelated",
      "path": "packages/unrelated",
      "groups": [
        "misc",
        "app"
      ],
      "update_mode": "stable",
      "stock": {},
      "topology": {
        "depends": ["external-parent"]
      },
      "srcinfo": {
        "base": {
          "pkgbase": [
            "unrelated"
          ],
          "pkgver": [
            "1"
          ],
          "pkgrel": [
            "1"
          ],
          "arch": [
            "any"
          ]
        },
        "outputs": {
          "unrelated": {}
        }
      },
      "bundle": {
        "url": "https://example.invalid/unrelated.tar.gz",
        "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
      }
    },
    {
      "id": "stock-prerequisite",
      "path": "packages/stock-prerequisite",
      "groups": ["stable"],
      "update_mode": "stable",
      "stock": {},
      "topology": {"depends": ["external-alt-one"]},
      "srcinfo": {
        "base": {
          "pkgbase": ["stock-prerequisite"],
          "pkgver": ["1"],
          "pkgrel": ["1"],
          "arch": ["any"]
        },
        "outputs": {"stock-prerequisite": {}}
      },
      "bundle": {
        "url": "https://example.invalid/stock-prerequisite.tar.gz",
        "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
      }
    },
    {
      "id": "zz-excluded",
      "path": "packages/zz-excluded",
      "groups": [
        "misc",
        "app"
      ],
      "update_mode": "stable",
      "stock": {},
      "srcinfo": {
        "base": {
          "pkgbase": [
            "zz-excluded"
          ],
          "pkgver": [
            "1"
          ],
          "pkgrel": [
            "1"
          ],
          "arch": [
            "any"
          ]
        },
        "outputs": {
          "zz-excluded": {
            "depends": [
              "outage"
            ]
          }
        }
      },
      "bundle": {
        "url": "https://example.invalid/zz-excluded.tar.gz",
        "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
      }
    }
  ]
}
JSON
printf 'recipe_manifest_url = https://example.invalid/manifest.json\n' >"$fixture/catalog.conf"
if ! GSA_CONF="$fixture/catalog.conf" root_run -S --dry-run --machine --config "$fixture/pacman.conf" \
    --no-build-dir-prompt --no-prefetch unrelated >"$fixture/mixed-plan" 2>&1; then
    fail "$(cat "$fixture/mixed-plan")"
fi
if ! grep -qx 'order: external-parent unrelated' "$fixture/mixed-plan"; then
    fail "catalog root did not plan its AUR prerequisite: $(cat "$fixture/mixed-plan")"
fi
GSA_CONF="$fixture/catalog.conf" root_run -S --dry-run --machine --config "$fixture/pacman.conf" \
    --no-build-dir-prompt --no-prefetch @misc 1..1 >"$fixture/mixed-group" 2>&1 \
    || fail "$(cat "$fixture/mixed-group")"
if ! grep -qx 'order: external-parent unrelated' "$fixture/mixed-group"; then
    fail "catalog group range did not plan its AUR prerequisite: $(cat "$fixture/mixed-group")"
fi
GSA_CONF="$fixture/catalog.conf" root_run -S --dry-run --machine --config "$fixture/pacman.conf" \
    --no-build-dir-prompt --no-prefetch unrelated external-split 1..1 >"$fixture/mixed-range" 2>&1 \
    || fail "$(cat "$fixture/mixed-range")"
grep -qx 'order: external-parent unrelated' "$fixture/mixed-range" \
    || fail "mixed range did not plan its selected recipe: $(cat "$fixture/mixed-range")"
GSA_CONF="$fixture/catalog.conf" root_run -S --dry-run --machine --config "$fixture/pacman.conf" \
    --no-build-dir-prompt --no-prefetch stock-prerequisite >"$fixture/catalog-stock-plan" 2>&1 \
    || fail "$(cat "$fixture/catalog-stock-plan")"
grep -qx 'order: external-alt-one stock-prerequisite' "$fixture/catalog-stock-plan" \
    || fail "catalog-only official prerequisite was omitted: $(cat "$fixture/catalog-stock-plan")"
GSA_CONF="$fixture/catalog.conf" root_run -Sw --dry-run --machine --config "$fixture/pacman.conf" \
    stock-prerequisite >"$fixture/catalog-fetch-plan" 2>&1 \
    || fail "$(cat "$fixture/catalog-fetch-plan")"
grep -qx 'order: external-alt-one stock-prerequisite' "$fixture/catalog-fetch-plan" \
    || fail "fetch plan omitted the catalog prerequisite: $(cat "$fixture/catalog-fetch-plan")"
GSA_CONF="$fixture/catalog.conf" root_run -Sw --dry-run --machine --config "$fixture/pacman.conf" \
    external-alt-one >"$fixture/catalog-fetch-replay" 2>&1 || fail "$(cat "$fixture/catalog-fetch-replay")"
catalog_digest=$(sha256sum "$fixture/catalog.json" | cut -d ' ' -f 1)
official_revision=$(/usr/bin/git -C "$fixture/remotes/external-alt-one" rev-parse HEAD)
grep '^command:' "$fixture/catalog-fetch-replay" \
    | grep -Fq "GSA_RECIPE_CATALOG_SHA256=$catalog_digest GSA_OFFICIAL_RECIPE_PINS=external-alt-one=$official_revision gsa -Sw --dry-run" \
    || fail "fetch continuation omitted a recipe revision: $(cat "$fixture/catalog-fetch-replay")"
GSA_CONF="$fixture/catalog.conf" root_run -Sw --machine --config "$fixture/pacman.conf" \
    external-alt-one >"$fixture/catalog-fetch" 2>&1 || fail "$(cat "$fixture/catalog-fetch")"
grep -qx 'order: external-alt-one' "$fixture/catalog-fetch" \
    || fail "fetch did not stage the official recipe: $(cat "$fixture/catalog-fetch")"
if command -v script >/dev/null; then
    {
        printf 'exec'
        printf ' %q' "$engine" -S --dry-run --config "$fixture/pacman.conf" \
            --no-build-dir-prompt --no-prefetch @app
        printf '\n'
    } >"$fixture/run-app.sh"
    printf '1\n\n' | GSA_CONF="$fixture/catalog.conf" timeout 15 env -u CI TERM=dumb \
        script -qec "/bin/bash $(printf %q "$fixture/run-app.sh")" /dev/null \
        >"$fixture/app-plan" 2>&1 || fail "$(cat "$fixture/app-plan")"
    tr -d '\r' <"$fixture/app-plan" | grep -qx 'order: external-parent unrelated' \
        || fail "confirmed app did not plan its AUR prerequisite: $(cat "$fixture/app-plan")"
fi



repo="$fixture/remotes/external-stock"
sed -i 's/^pkgver = 2$/pkgver = 3/' "$repo/.SRCINFO"
/usr/bin/git -C "$repo" add .SRCINFO
/usr/bin/git -C "$repo" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm update
/usr/bin/git -C "$repo" tag 3-1
stock_revision=$(/usr/bin/git -C "$repo" rev-parse HEAD)
sync_package external-split external-stock 3-1
printf '\n%%PROVIDES%%\nfixture-provider=3\n' >>"$fixture/descs/external-split-3-1/desc"
tar -cf "$fixture/db/sync/core.db" -C "$fixture/descs" external-split-3-1 fixture-curated-1-1
if ! GSA_CONF="$fixture/catalog.conf" root_run -Syu --dry-run --machine --config "$fixture/pacman.conf"     --no-build-dir-prompt --no-prefetch >"$fixture/update-plan" 2>&1; then
    fail "$(cat "$fixture/update-plan")"
fi
if ! grep -q "recipe external-stock official external-stock $stock_revision" "$fixture/update-plan"; then
    fail "official upgrade missing: $(cat "$fixture/update-plan")"
fi
grep -q "recipe external-aur aur external-aur $new" "$fixture/update-plan"
for target in external-stock external-split; do
    GSA_CONF="$fixture/catalog.conf" root_run -Syu --dry-run --machine --config "$fixture/pacman.conf" \
        --no-build-dir-prompt --no-prefetch "$target" >"$fixture/scoped-update" 2>&1 || fail "$(cat "$fixture/scoped-update")"
    grep -q "recipe external-stock official external-stock $stock_revision" "$fixture/scoped-update"
    assert_absent '^gsa: recipe external-aur aur' "$fixture/scoped-update"
done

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
GSA_CONF="$fixture/catalog.conf" root_run -Qu --machine --config "$fixture/pacman.conf" \
    >"$fixture/query-updates" 2>"$fixture/query-update-notes" || fail "$(cat "$fixture/query-update-notes")"
grep -qx 'external-split' "$fixture/query-updates"
grep -qx 'external-aur' "$fixture/query-updates"
[[ $(grep -c '^install ' "$fixture/log") == 2 ]]
update_opts=(--machine --config "$fixture/pacman.conf" --no-build-dir-prompt --no-prefetch)
if GSA_CONF="$fixture/catalog.conf" root_run -Syu "${update_opts[@]}" >"$fixture/update-refused" 2>&1; then
    fail 'update accepted an unapproved AUR revision'
fi
grep -q "review revision $new" "$fixture/update-refused"
[[ $(grep -c '^install ' "$fixture/log") == 2 ]]
"$engine" --approve-external-recipe external-aur "$new"
/usr/bin/unlink "$fixture/bad-ownership-graph"
touch "$fixture/fail-aur-update"
if GSA_CONF="$fixture/catalog.conf" root_run -Syu "${update_opts[@]}" >"$fixture/interrupted-update" 2>&1; then
    fail 'expected the AUR build failure to produce a continuation'
fi
if ! grep '^command:' "$fixture/interrupted-update" | grep -q -- "--aur-pin external-aur=$new"; then
    fail 'update continuation dropped the approved AUR revision'
fi
if ! grep '^command:' "$fixture/interrupted-update" | grep -q "GSA_OFFICIAL_RECIPE_PINS=external-stock=$stock_revision"; then
    fail 'update continuation dropped the official packaging revision'
fi
if GSA_CONF="$fixture/catalog.conf" GSA_OFFICIAL_RECIPE_PINS="external-stock=$pin" \
    "$engine" -S --dry-run "${opts[@]}" external-split >"$fixture/official-pin" 2>&1; then
    fail 'official replay accepted a different packaging revision'
fi
grep -q "official recipe external-stock no longer resolves to pinned commit $pin" "$fixture/official-pin"

/usr/bin/unlink "$fixture/fail-aur-update"
GSA_CONF="$fixture/catalog.conf" root_run -Syu "${update_opts[@]}" >"$fixture/updated" 2>&1 || fail "$(cat "$fixture/updated")"
[[ $(grep -c '^install ' "$fixture/log") == 4 ]]


root_run -Qd --config "$fixture/pacman.conf" external-split external-aur >"$fixture/updated-ownership"
grep -q "origin external-split official external-stock $stock_revision" "$fixture/updated-ownership"
grep -q "origin external-aur aur external-aur $new" "$fixture/updated-ownership"
GSA_CONF="$fixture/catalog.conf" root_run -Syu --dry-run "${update_opts[@]}" >"$fixture/current-update" 2>&1
grep -qx 'No GSA-owned recipes need rebuilding.' "$fixture/current-update"


# An unchanged AUR recipe can still track a moving upstream source.
repo="$fixture/remotes/external-aur"
upstream="$fixture/remotes/external-parent"
source="git+file://$upstream"
svn_source="svn+https://example.invalid/source"
printf '41\n' >"$fixture/svn-revision"
old_upstream=$(/usr/bin/git -C "$upstream" rev-parse HEAD)
sed -i "/^pkgname = external-aur$/i source = $svn_source\\nsource = $source" "$repo/.SRCINFO"
/usr/bin/git -C "$repo" add .SRCINFO
/usr/bin/git -C "$repo" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm vcs-source
devel_pin=$(/usr/bin/git -C "$repo" rev-parse HEAD)
/usr/bin/sudo -n python3 - "$fixture/state/ownership.json" "$fixture/db" "$devel_pin" "$source" "$old_upstream" "$svn_source" <<'PYTHON'
import hashlib
import json
import sys
from pathlib import Path

path, db_root, commit, source, revision, svn_source = sys.argv[1:]
path = Path(path)
database = json.loads(path.read_text())
owner = database["targets"][db_root]["owners"]["external-aur"]
owner["origin"]["commit"] = commit
owner["vcs_revisions"] = {
    hashlib.sha256(source.encode()).hexdigest(): revision,
    hashlib.sha256(svn_source.encode()).hexdigest(): "41",
}
path.write_text(json.dumps(database))
PYTHON
GSA_CONF="$fixture/catalog.conf" root_run -Qu --machine --config "$fixture/pacman.conf" \
    >"$fixture/vcs-current" 2>"$fixture/vcs-current-notes"
[[ ! -s $fixture/vcs-current ]]
/usr/bin/git -C "$upstream" -c user.name=fixture -c user.email=fixture@example.invalid commit --allow-empty -qm advance
new_upstream=$(/usr/bin/git -C "$upstream" rev-parse HEAD)
GSA_CONF="$fixture/catalog.conf" root_run -Qu --machine --config "$fixture/pacman.conf" \
    >"$fixture/vcs-update" 2>"$fixture/vcs-update-notes"
grep -qx external-aur "$fixture/vcs-update"
grep -q "VCS revision advanced to $new_upstream" "$fixture/vcs-update-notes"

printf '42\n' >"$fixture/svn-revision"
GSA_CONF="$fixture/catalog.conf" root_run -Qu --machine --config "$fixture/pacman.conf" \
    >"$fixture/svn-update" 2>"$fixture/svn-update-notes"
grep -qx external-aur "$fixture/svn-update"
grep -q 'VCS revision advanced to 42' "$fixture/svn-update-notes"

# Missing catalog/workspace metadata must not hide an installed external owner.
mv "$managed/packages/external-aur" "$fixture/managed-external-aur"
for config in "$fixture/managed.conf" "$fixture/gsa.conf"; do
    GSA_CONF="$config" root_run -Qu --machine --config "$fixture/pacman.conf" \
        >"$fixture/external-only-query" 2>"$fixture/external-only-query-notes"
    grep -qx external-aur "$fixture/external-only-query" || fail "$(cat "$fixture/external-only-query" "$fixture/external-only-query-notes")"
    GSA_CONF="$config" root_run -Su --dry-run "${update_opts[@]}" external-aur \
        >"$fixture/external-only-plan" 2>&1 || fail "$(cat "$fixture/external-only-plan")"
    grep -qx 'order: external-aur' "$fixture/external-only-plan" || fail "$(cat "$fixture/external-only-plan")"
done

# A later consumer adds sibling-b to an already selected base. Its runtime
# dependency sibling-c must land in the same transaction.
late_pin=$(/usr/bin/git -C "$fixture/remotes/late-parent" rev-parse HEAD)
root_run -Sf "${opts[@]}" --aur-pin "external-aur=$devel_pin" --aur-pin "late-parent=$late_pin" external-aur late-parent >"$fixture/late-install" 2>&1 || fail "$(cat "$fixture/late-install")"
root_run -Qd --config "$fixture/pacman.conf" sibling-b sibling-c >"$fixture/late-owners"
grep -q 'build-dependency sibling-b external-split external-split' "$fixture/late-owners" || fail "$(cat "$fixture/late-owners")"
grep -q 'stored depends sibling-b sibling-c sibling-c' "$fixture/late-owners" || fail "$(cat "$fixture/late-owners")"

# Owned outputs can disappear without making the entire update inventory unusable.
repo="$fixture/remotes/external-aur"
sed -i 's/^pkgname = external-aur$/pkgname = external-renamed/' "$repo/.SRCINFO"
/usr/bin/git -C "$repo" add .SRCINFO
/usr/bin/git -C "$repo" -c user.name=fixture -c user.email=fixture@example.invalid commit -qm remove-output
tar -cf "$fixture/db/sync/core.db" -C "$fixture/descs" fixture-curated-1-1
GSA_CONF="$fixture/catalog.conf" root_run -Qu --machine --config "$fixture/pacman.conf" \
    >"$fixture/removed-updates" 2>"$fixture/removed-update-notes" \
    || fail "$(cat "$fixture/removed-update-notes")"
# The revision changed for the two still-published siblings only.
[[ $(sort "$fixture/removed-updates") == $'sibling-b\nsibling-c' ]] || fail "$(cat "$fixture/removed-updates")"
grep -q 'external-split: official source output is absent' "$fixture/removed-update-notes"
grep -q 'external-aur: external-aur no longer produces this output' "$fixture/removed-update-notes"

# AUR approval and archive consent are independent, even with an exact pin.
recipe external-links external-links 1
links=$fixture/remotes/external-links
mkdir "$links/LICENSES"
echo license >"$links/LICENSE"
set_link() {
    ln -sfn "$1" "$links/LICENSES/0BSD.txt"
    git -C "$links" add .
    git -C "$links" -c user.name=fixture -c user.email=test@example.invalid commit -qm link
    link_pin=$(git -C "$links" rev-parse HEAD)
}
check_inspection() {
    local dump
    dump=$(sed -nE 's|.*Inspection directory: (/tmp/gsa-review-[a-zA-Z0-9_-]+).*|\1|p' "$1" | head -1)
    [[ -d $dump && ! -L $dump && $(stat -c %u:%a "$dump") == "$UID:700" ]] || fail "$(cat "$1")"
    [[ -s $dump/archive.tar && -s $dump/findings.json && ! -L $dump/files/LICENSES/0BSD.txt ]]
    cmp "$dump/files/PKGBUILD" "$links/PKGBUILD"
    grep -Fq '0BSD.txt' "$dump/tree.txt"
    grep -Fq '0BSD.txt' "$1"
    rm -rf -- "$dump"
}
set_link ../LICENSE
root_run -Sf "${opts[@]}" --aur-pin "external-links=$link_pin" external-links >"$fixture/safe" 2>&1 \
    || fail "$(cat "$fixture/safe")"
assert_absent 'Inspection directory:' "$fixture/safe"
set_link ../../escape
if root_run -Sf "${opts[@]}" --aur-pin "external-links=$link_pin" external-links >"$fixture/escape" 2>&1; then
    fail 'archive escaped its recipe'
fi
check_inspection "$fixture/escape"
assert_absent 'Proceed with this recipe archive' "$fixture/escape"
set_link ../missing
if root_run -Sf "${opts[@]}" --aur-pin "external-links=$link_pin" external-links >"$fixture/dangling" 2>&1; then
    fail 'machine mode approved an unresolved link'
fi
check_inspection "$fixture/dangling"
assert_absent 'Proceed with this recipe archive' "$fixture/dangling"
# Let the archive pager return immediately, without consuming the reply.
printf '#!/bin/bash\ncat\n' >"$fixture/bin/less"
(
    export -f root_run
    export fixture engine link_pin
    rc=0
    GSA_FIXTURE_CI=1 TERM=xterm SHELL=/bin/bash timeout 30 script -qec \
        'root_run -Sf --leaf --config "$fixture/pacman.conf" --no-build-dir-prompt --no-prefetch --color=always --aur-pin "external-links=$link_pin" external-links' \
        /dev/null </dev/null >"$fixture/links-ci" || rc=$?
    [[ $rc == 3 ]] || fail "$(cat "$fixture/links-ci")"
    check_inspection "$fixture/links-ci"
    grep -Fq $'\e[1;33mwarning: suspicious recipe archive' "$fixture/links-ci" ||
        fail "noninteractive human archive review lacks a bold warning: $(cat "$fixture/links-ci")"
    assert_absent 'Proceed with this recipe archive' "$fixture/links-ci"

    for answer in '' y; do
        rc=0
        printf '%s\n' "$answer" | TERM=xterm SHELL=/bin/bash timeout 30 script -qec \
            'root_run -Sf --leaf --config "$fixture/pacman.conf" --no-build-dir-prompt --no-prefetch --color=never --aur-pin "external-links=$link_pin" external-links' \
            /dev/null >"$fixture/links-tty" || rc=$?
        grep -Fq 'Proceed with this recipe archive?' "$fixture/links-tty" || fail "$(cat "$fixture/links-tty")"
        if [[ $answer == y ]]; then
            [[ $rc == 0 ]] || fail "$(cat "$fixture/links-tty")"
        else
            [[ $rc == 3 ]] || fail "$(cat "$fixture/links-tty")"
        fi
        check_inspection "$fixture/links-tty"
    done
)

printf '%s\n' 'external recipes: source precedence, sparse Git cache, source dependency order, AUR review, ownership, and ABI refusal verified'
