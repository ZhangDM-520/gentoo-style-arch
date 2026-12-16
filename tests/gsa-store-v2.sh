#!/usr/bin/env bash
set -euo pipefail

# Read-only checkout retirement, explicit development roots and cwd discovery.
source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-store-v2.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT

# This fixture exercises store discovery, so a pacman invocation is a
# failure. Keep the host database outside the fixture's reach.
mkdir "$fixture/bin"
cat >"$fixture/bin/pacman" <<'EOF'
#!/bin/sh
printf '%s\n' "gsa-store-v2 fixture: unexpected pacman invocation" >&2
exit 99
EOF
chmod +x "$fixture/bin/pacman"

engine=${GSA_TEST_GSA_BIN:-gsa}
only=${GSA_STORE_ONLY:-}

fail() {
    printf 'gsa-store-v2 fixture: %s\n' "$1" >&2
    exit 1
}

export HOME="$fixture/home" GSA_STATE_DIR="$fixture/state" GSA_BUILD_DIR="$fixture/cache"
export PATH="$fixture/bin:$PATH"
mkdir -p "$HOME" "$fixture/outside"
cd "$fixture/outside"

refused() {
    local rc=0 output
    output=$("$@" 2>&1) || rc=$?
    [[ $rc == 2 && $output == *gsa-migrate.py* ]] || fail "expected migration diagnostic, rc=$rc $output"
}

if [[ -z $only || $only == a ]]; then
    export GSA_CONF="$fixture/obsolete.conf"
    for key in recipe_url recipe_dir; do
        printf '%s = %s\n' "$key" "$fixture/missing" >"$GSA_CONF"
        refused "$engine" -Sw --leaf alpha
        refused "$engine" -Qt
    done
    : >"$GSA_CONF"
    refused env GSA_RECIPES_DIR="$fixture/missing" "$engine" -S --dry-run alpha
    [[ ! -e $fixture/missing && ! -e $GSA_STATE_DIR ]] || fail 'refusal created store or state'
    unset GSA_CONF
fi

if [ -z "$only" ] || [ "$only" = b ]; then
    (
        set -euo pipefail
        ws1="$fixture/b/ws1"
        ws2="$fixture/b/ws2"
        conf="$fixture/b/gsa.conf"
        make_workspace "$ws1" 1 auto low
        add_package "$ws1" alpha "$gsa_meta_any"
        make_workspace "$ws2" 1 auto low
        add_package "$ws2" beta "$gsa_meta_any"
        printf 'project = %s\n' "$ws1" >"$conf"

        # Unprivileged: --dry-run plans are read-only (§B.10).
        FIXTURE_OUTPUT=$(cd "$ws2" && GSA_CONF="$conf" "$engine" -B --dry-run alpha 2>&1) || FIXTURE_RC=$?
        case $FIXTURE_OUTPUT in
        *alpha*) ;;
        *) fail "b: the configured workspace must resolve alpha: $FIXTURE_OUTPUT" ;;
        esac
        case $FIXTURE_OUTPUT in
        *beta*) fail "b: cwd must not leak into the configured workspace: $FIXTURE_OUTPUT" ;;
        esac
        if FIXTURE_OUTPUT=$(cd "$ws2" && GSA_CONF="$conf" "$engine" -B --dry-run beta 2>&1); then
            fail "b: beta lives only in cwd (unconfigured): $FIXTURE_OUTPUT"
        fi
    )
fi

# ── c. the cwd deprecation note never reaches a pipe ────────────────────
if [ -z "$only" ] || [ "$only" = c ]; then
    (
        set -euo pipefail
        ws="$fixture/c/ws"
        conf="$fixture/c/gsa.conf"
        make_workspace "$ws" 1 auto low
        add_package "$ws" alpha "$gsa_meta_any"
        : >"$conf"
        rc=0
        FIXTURE_OUTPUT=$(cd "$ws" && GSA_CONF="$conf" "$engine" -B --dry-run alpha 2>&1) || rc=$?
        [ "$rc" -eq 0 ] || fail "c: the dry-run must succeed, rc=$rc: $FIXTURE_OUTPUT"
        case $FIXTURE_OUTPUT in
        *deprecated*) fail "c: the deprecation note must stay TTY-only: $FIXTURE_OUTPUT" ;;
        esac
        case $FIXTURE_OUTPUT in
        *alpha*) ;;
        *) fail "c: cwd discovery must still work: $FIXTURE_OUTPUT" ;;
        esac
    )
fi


# Both prior locations must stay intact, including dirty user content.
if [[ -z $only || $only == d ]]; then
    export GSA_CONF="$fixture/clean.conf"
    : >"$GSA_CONF"
    legacy=$GSA_STATE_DIR/recipes
    store=$HOME/.local/share/gsa/recipes
    for path in "$legacy" "$store"; do
        mkdir -p "$path/config"
        printf 'local changes\n' >"$path/config/topology.conf"
        before=$(stat -c '%u:%g:%i:%Y' "$path")
        refused "$engine" -S --dry-run alpha
        refused "$engine" -Qu
        grep -qx 'local changes' "$path/config/topology.conf" || fail 'lost dirty file'
        [[ $(stat -c '%u:%g:%i:%Y' "$path") == "$before" ]] || fail 'modified legacy checkout'
        mv "$path" "$path.saved"
    done
    mv "$legacy.saved" "$legacy"
    mv "$store.saved" "$store"
    refused "$engine" -Syu --dry-run
    [[ -f $legacy/config/topology.conf && -f $store/config/topology.conf ]] || fail 'checkout removed'
    (cd "$legacy" && refused "$engine" -Qt)
    [[ ! -e $GSA_STATE_DIR/recipes.last-fetch ]] || fail 'created retired stamp'
fi
printf 'gsa-store-v2: ok\n'
