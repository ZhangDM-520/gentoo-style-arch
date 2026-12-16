#!/usr/bin/env bash
set -euo pipefail

# A pacman database refresh must leave recipe repositories alone, even when
# the configured legacy upstream changes between invocations.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/store-retarget.XXXXXX")
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

mkdir "$fixture/bin"
cat >"$fixture/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -eu
[[ $* == '-Sy --noconfirm' ]] || exit 99
printf '%s\n' "$*" >>"$refresh_log"
EOF
chmod +x "$fixture/bin/pacman"

engine=${GSA_TEST_GSA_BIN:-gsa}

fail() {
    printf 'store-retarget fixture: %s\n' "$1" >&2
    exit 1
}

# make_upstream DIR ID — a synthetic one-package recipe repo committed to git
# (a local path is a valid `git clone` URL for the store).
make_upstream() {
    local dir=$1 id=$2
    make_workspace "$dir" 1 auto low
    add_package "$dir" "$id" "$gsa_meta_any"
    (
        cd "$dir" && git init -q -b main . &&
            git -c user.name=fixture -c user.email=fixture@invalid add -A &&
            git -c user.name=fixture -c user.email=fixture@invalid commit -qm "fixture $id"
    ) || fail "cannot commit the fixture upstream $id"
}

run_sync() { # STATE CONF DIR — `gsa -Sy` as root, output in FIXTURE_OUTPUT
    local state=$1 conf=$2 dir=$3
    local had_errexit=0
    [[ $- == *e* ]] && had_errexit=1
    set +e
    FIXTURE_OUTPUT=$(cd "$dir" && /usr/bin/sudo -n env \
        PATH="$fixture/bin:$PATH" refresh_log="$fixture/refresh.log" GSA_STATE_DIR="$state" GSA_CONF="$conf" \
        GSA_BUILD_DIR="$state/../build-cache" \
        GSA_RECIPES_DIR="$state/../recipe-store" \
        "$engine" -Sy 2>&1)
    FIXTURE_RC=$?
    ((had_errexit)) && set -e
    return 0
}

(
    set -euo pipefail
    up_one="$fixture/one"
    up_two="$fixture/two"
    state="$fixture/state"
    store="$fixture/recipe-store"
    conf="$fixture/gsa.conf"
    empty="$fixture/empty"
    mkdir -p "$empty"
    make_upstream "$up_one" alpha
    make_upstream "$up_two" beta
    printf 'recipe_url = %s\n' "$up_one" >"$conf"

    run_sync "$state" "$conf" "$empty"
    [[ $FIXTURE_RC == 0 && ! -e $store && ! -e $state ]] ||
        fail "first refresh must use pacman alone: $FIXTURE_OUTPUT"

    git clone -q "$up_one" "$store"
    before=$(git -C "$store" rev-parse HEAD)
    printf 'local edits\n' >>"$store/packages/alpha/PKGBUILD"
    printf 'recipe_url = %s\n' "$up_two" >"$conf"
    for attempt in 1 2; do
        run_sync "$state" "$conf" "$empty"
        [[ $FIXTURE_RC == 0 ]] || fail "refresh $attempt failed: $FIXTURE_OUTPUT"
        [[ $(git -C "$store" remote get-url origin) == "$up_one" ]] || fail 'origin changed'
        [[ $(git -C "$store" rev-parse HEAD) == "$before" ]] || fail 'checkout moved'
        grep -qx 'local edits' "$store/packages/alpha/PKGBUILD" || fail 'local edit lost'
        [[ ! -e $state ]] || fail 'refresh created GSA state'
    done
    [[ $(wc -l <"$fixture/refresh.log") == 3 ]] || fail 'expected three pacman refreshes'
)

printf 'store-retarget: pacman refresh preserves checkout and local edits\n'
