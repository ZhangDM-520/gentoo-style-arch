#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-distributed-fixture.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
workspace="$fixture/workspace"
make_workspace "$workspace"
rm "$workspace/config/topology.conf"
printf 'version = 1\n' >"$workspace/config/recipe-store.toml"

for id in a-consumer z-provider; do
    recipe="$workspace/packages/stable/$id"
    mkdir -p "$recipe"
    printf 'pkgname=%s\npkgver=1\npkgrel=1\narch=(any)\n' "$id" >"$recipe/PKGBUILD"
    printf 'pkgbase = %s\npkgver = 1\npkgrel = 1\narch = any\n' "$id" >"$recipe/.SRCINFO"
    printf 'id = "%s"\ngroups = ["stable"]\n' "$id" >"$recipe/gsa.toml"
    if [[ $id == a-consumer ]]; then
        printf 'depends = test-capability\n' >>"$recipe/.SRCINFO"
    else
        printf 'provides = test-capability\n' >>"$recipe/.SRCINFO"
    fi
    printf 'pkgname = %s\n' "$id" >>"$recipe/.SRCINFO"
done

run_engine_user "$workspace" -Sl @stable
if [[ $FIXTURE_RC != 0 || $FIXTURE_OUTPUT != *z-provider*a-consumer* ]]; then
    printf 'expected provider before consumer, got rc=%s\n%s\n' "$FIXTURE_RC" "$FIXTURE_OUTPUT" >&2
    exit 1
fi
mkdir -p "$fixture/empty-cache"
GSA_BUILD_DIR="$fixture/empty-cache" run_engine_user "$workspace" -S --dry-run @stable
if [[ $FIXTURE_RC != 0 || $FIXTURE_OUTPUT != *'order: z-provider a-consumer'* ]]; then
    printf 'expected dry-run order with an empty cache, got rc=%s\n%s\n' "$FIXTURE_RC" "$FIXTURE_OUTPUT" >&2
    exit 1
fi
GSA_RECIPES_DIR="$workspace" run_engine_user "$fixture" --complete -S z-pro
if [[ $FIXTURE_RC != 0 || $FIXTURE_OUTPUT != z-provider* ]]; then
    printf 'expected completion from the recipe store, got rc=%s\n%s\n' "$FIXTURE_RC" "$FIXTURE_OUTPUT" >&2
    exit 1
fi
printf 'recipe-local registration and provider order verified\n'
