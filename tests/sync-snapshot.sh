#!/usr/bin/env bash
set -euo pipefail

# tests/sync-snapshot.sh — the W5 SNAPSHOT-PIN provider of `gsa -Syu`
# (docs/design/gsa-contract.md §B.4, the 2026-11-12 amendment; rule 18's
# "never observed apart" applied to a pin and its version).
#
# A snapshot recipe is one whose source carries `#commit=<sha>`. The pass
# advances that pin to the last commit at or before the most recent Monday
# 00:00 UTC, resolved from the recipe's OWN `SRCDEST` mirror (never a live
# query at edit time), and writes the pin and `pkgver=` in ONE transaction.
# Everything here is synthetic and $TMPDIR-scoped: the mirrors are local bare
# repositories this fixture builds, so the pass reads real git evidence with
# no network, and the version comes from the recipe's own `pkgver()` running
# inside a real checkout — the fixture supplies no version of its own.
#
# Pinned here (seven ( subshell ) sections):
#   1. the pin MOVES and the version follows it: a bare mirror with one commit
#      a week before the boundary, one a second before it, and one after it;
#      a recipe pinned at the oldest → `-Syu` rewrites `#commit=` to the
#      boundary commit and `pkgver=` to what `pkgver()` computes there, the
#      disposition row names `Monday snapshot`, and the rewrite is left
#      UNCOMMITTED (§B.4). A second pass is a no-op, so the pass can never
#      rewind a pin it just wrote.
#   1b. a genuinely SKEWED recipe (committed pkgver ≠ pkgver() at its own pin)
#      is named on the report and still leaves the pass coherent — and a
#      coherent one reports no skew, which is the arm that caught the
#      2026-11-12 false positive.
#   1c. the boundary commit is the newest MAINLINE one (`--first-parent`): a
#      mirror that merged a side history whose tip is newer than the mainline
#      commit still pins the mainline, never the merged project's tree
#      (2026-11-15 — 25 of 30 live `rust` boundaries were off-mainline).
#   2. a NON-pin recipe is untouched: classified `not-a-snapshot`, the mirror
#      is never consulted, the PKGBUILD keeps its bytes, rc 0.
#   3. an absent mirror DEFERS, never fetches: rc 5, `source-unfetchable` +
#      `mirror-missing`, recipe byte-identical. This arm must never become an
#      integrity stop — one un-fetched mirror may not abort a full-set `-Syu`.
#   4. multi-source evaluation and makepkg's name rule: `pkgver()` reads a
#      SECOND source's checkout (`onlyoffice-git`'s shape, the 2026-11-12
#      defect), and an explicit `name::` prefix is the checkout name
#      VERBATIM — `onlyoffice.github.io` must not become `onlyoffice`, which
#      is what makepkg's `get_filename` guarantees.
#   5. a mirror that EXISTS but is unusable is healed in place, then advances:
#      a swept `refs/` is repaired before deferring, so a corrupt source cache
#      is not reported as a bad ref spelling.
#
# House conventions: `( subshell )` sections, inline oracles, `fail()`
# prefixes. `-Syu` is invoked through the §B.10 privileged wrapper with the
# streams split (the disposition block is stdout, policy notes are stderr) —
# the deviation tests/gsa-sync-v2.sh names, so both fixtures read the pass the
# same way. Assertions read the recipe BYTES and the disposition block, never
# scraped prose alone.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-sync-snapshot.XXXXXX")
# Root-safe cleanup: a privileged `-Syu` writes its state tree as root.
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# ─── Knobs (declared here, in the change that introduces them; §D.2) ────────
rr2_stub_knob GSA_FAKE_SNAPSHOT_MAKEPKG_LOG \
    "sync-snapshot makepkg stub: invocation log (one line per --printsrcinfo)"

# ─── The engine under test (§L.10: the INSTALLED binary) ────────────────────
if [ -z "${GSA_TEST_GSA_BIN:-}" ]; then
    GSA_TEST_GSA_BIN=$(command -v gsa) || {
        printf 'contract §L.10: no installed gsa on PATH — install gsa-pm, or set GSA_TEST_GSA_BIN explicitly\n' >&2
        exit 1
    }
fi
[ -x "$GSA_TEST_GSA_BIN" ] || fail "the engine under test is not executable: $GSA_TEST_GSA_BIN"
export GSA_TEST_ENGINE=gsa
export GSA_TEST_GSA_BIN

run_sync_phase() {
    local ws=$1 out=$2 err=$3 state=$4
    # Engine configuration (§B.11): the fixture's own directory, so the HOST's
    # /etc/gsa can never decide what a fixture reads. rr2_env_forward only
    # forwards GSA_*, so this must be in the environment before it runs.
    if [[ -z ${GSA_CONF_DIR:-} ]]; then
        export GSA_CONF_DIR="$ws/../.rr2-conf"
    fi
    local -a fwd=() env_args=()
    rr2_env_forward fwd
    local kv
    for kv in "${fwd[@]}"; do
        [[ $kv == GSA_STATE_DIR=* ]] && continue
        env_args+=("$kv")
    done
    env_args+=("GSA_STATE_DIR=$state")
    capture_recipe_stage "$ws"
    set +e
    (cd "$ws" && /usr/bin/sudo -n env "${env_args[@]}" \
        "$GSA_TEST_GSA_BIN" -B @git --leaf --no-prefetch) >"$out" 2>"$err"
    SY_RC=$?
    set -e
    recipe="$ws/prepared/${recipe##*/}"
}

# ─── The boundary, computed the same way the engine does ───────────────────
# The most recent Monday 00:00 UTC at or before now (contract §B.4). Deriving
# the fixture's commit dates FROM it makes the three cases unconditional: one
# commit is unambiguously before, one lands a second before the boundary, and
# one after it.
DOW=$(date -u +%u) # 1 = Monday
BOUNDARY=$(date -u -d "-$((DOW - 1)) days" '+%Y-%m-%d')T00:00:00Z
BEFORE_BOUNDARY=$(date -u -d "$BOUNDARY -1 second" '+%Y-%m-%dT%H:%M:%SZ')
WEEK_BEFORE=$(date -u -d "$BOUNDARY -7 days" '+%Y-%m-%dT%H:%M:%SZ')
AFTER_BOUNDARY=$(date -u -d "$BOUNDARY +1 day" '+%Y-%m-%dT%H:%M:%SZ')

# ─── Synthesis ──────────────────────────────────────────────────────────────

# git_env — one identity for every git call the fixture makes, and no injected
# agent-shell config (AGENTS.md rule 2: `safe.bareRepository=explicit` makes a
# bare mirror unusable).
git_env() {
    GIT_CONFIG_COUNT=0 git -c user.name=fixture -c user.email=fixture@invalid "$@"
}

# commit_at WORKTREE SUBJECT AT — commit the worktree's current bytes with a
# fixed committer date, so the boundary is a fact the fixture states.
commit_at() {
    local wt=$1 subject=$2 at=$3
    (cd "$wt" &&
        git_env add -A &&
        GIT_AUTHOR_DATE="$at" GIT_COMMITTER_DATE="$at" \
            git_env commit -q --allow-empty -m "$subject")
}

# make_mirror SRCDEST NAME — a BARE mirror shaped like the one makepkg keeps at
# `SRCDEST/<name>`, with one commit a week before the boundary, one a second
# before it (the commit the pin MUST advance to) and one after it (which the
# pass must never choose). Echoes the three shas: old, boundary, after.
make_mirror() {
    local srcdest=$1 name=$2
    local wt="$srcdest/.work/$name"
    mkdir -p "$wt"
    (cd "$wt" && git_env init -q -b main .)
    local -a shas=()
    local pair label at
    for pair in "old|$WEEK_BEFORE" "boundary|$BEFORE_BOUNDARY" "after|$AFTER_BOUNDARY"; do
        label=${pair%%|*}
        at=${pair#*|}
        printf '%s\n' "$label" >"$wt/tag"
        commit_at "$wt" "$label" "$at"
        shas+=("$(git_env -C "$wt" rev-parse HEAD)")
    done
    git_env clone -q --bare "$wt" "$srcdest/$name"
    printf '%s\n' "${shas[@]}"
}

# snapshot_recipe WS ID URL COMMIT PKGVER — a `#commit=`-pinned VCS recipe plus
# its topology record. `pkgver()` reads the checkout's `tag` file, the shape
# most upstream version functions have.
snapshot_recipe() {
    local ws=$1 id=$2 url=$3 commit=$4 pkgver=$5
    local dir="$ws/packages/$id"
    mkdir -p "$dir"
    {
        printf 'pkgname=%s\n' "$id"
        printf 'pkgver=%s\n' "$pkgver"
        printf 'pkgrel=1\n'
        printf 'arch=(any)\n'
        printf 'source=("%s::git+%s#commit=%s")\n' "$id" "$url" "$commit"
        printf 'pkgver() {\n'
        printf '    cd "$srcdir/%s"\n' "$id"
        printf '    cat tag\n'
        printf '}\n'
    } >"$dir/PKGBUILD"
    set_topology_record "$ws" "$id" git
}

# write_stub_pacman DIR — the Arch-provider oracle. The snapshot pass resolves
# a pinned recipe from its mirror and never queries the repos, so anything
# reaching here is a finding; `-Si` answers "not found", which is what a git
# recipe is to the official repos.
write_stub_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
exit 1
EOF
    chmod +x "$1/bin/pacman"
}

# write_stub_makepkg DIR — `--printsrcinfo` only: the `.SRCINFO` refresh a
# successful pin move performs. It reads the recipe it is pointed at, so a
# refreshed file is the new truth rather than a canned string.
write_stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -u
[[ " $* " == *" --printsrcinfo "* ]] || exit 0
printf 'makepkg %s\n' "$*" >>"${GSA_FAKE_SNAPSHOT_MAKEPKG_LOG:?}"
dir=""
prev=""
for a in "$@"; do
    [ "$prev" = "--dir" ] && dir=$a
    prev=$a
done
[ -n "$dir" ] || exit 1
pv=$(sed -n 's/^pkgver=//p' "$dir/PKGBUILD" | head -n1)
pr=$(sed -n 's/^pkgrel=//p' "$dir/PKGBUILD" | head -n1)
pn=$(sed -n 's/^pkgname=//p' "$dir/PKGBUILD" | head -n1)
printf 'pkgbase = %s\n' "$pn"
printf '\tpkgver = %s\n' "$pv"
printf '\tpkgrel = %s\n' "$pr"
printf '\tarch = any\n'
printf 'pkgname = %s\n' "$pn"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# srcdest_for WS DIR — point the engine at the fixture's own source mirror.
srcdest_for() {
    printf 'srcdest = %s\n' "$2" >"$1/../.rr2-conf/gsa.conf"
}

# ─── 1. the pin moves, the version follows it, uncommitted ─────────────────
(
    set -euo pipefail
    ws="$fixture/s1/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s1/makepkg.log"

    srcdest="$fixture/s1/srcdest"
    mkdir -p "$srcdest"
    mapfile -t shas < <(make_mirror "$srcdest" demo)
    old=${shas[0]}
    boundary=${shas[1]}
    # The recipe is pinned at the old commit and its committed `pkgver` is
    # what `pkgver()` computes there — a coherent recipe, so no skew is due.
    snapshot_recipe "$ws" demo "https://example.invalid/demo" "$old" old
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/demo"
    cp "$recipe/PKGBUILD" "$fixture/s1/PKGBUILD.pre"
    run_sync_phase "$ws" "$fixture/s1/out" "$fixture/s1/err" "$fixture/s1/state"

    [ "$SY_RC" = 0 ] || fail "the snapshot pin move is rc 0, got $SY_RC:" "$fixture/s1/err"
    grep -F 'snapshot pin' "$fixture/s1/err" >/dev/null \
        || fail "the pin move is not logged:" "$fixture/s1/err"
    grep -F "#commit=$boundary" "$recipe/PKGBUILD" >/dev/null \
        || fail "the pin was not advanced to the boundary commit:" "$recipe/PKGBUILD"
    if grep -F "#commit=$old" "$recipe/PKGBUILD" >/dev/null; then
        fail "the old pin survived the rewrite:" "$recipe/PKGBUILD"
    fi
    # The version came out of pkgver() at the new commit, not a guess: the
    # boundary commit's tag content is "boundary".
    grep -Fx 'pkgver=boundary' "$recipe/PKGBUILD" >/dev/null \
        || fail "pkgver= was not rewritten to pkgver()'s value at the new pin:" "$recipe/PKGBUILD"
    # No skew is due on a coherent recipe — a pin move is not a skew.
    if grep -F 'version skew' "$fixture/s1/err" >/dev/null; then
        fail "a coherent recipe reported a version skew:" "$fixture/s1/err"
    fi
    # Uncommitted (§B.4): the pass leaves the maintainer a diff.
    cmp -s "$fixture/s1/PKGBUILD.pre" "$recipe/PKGBUILD" \
        && fail "the rewrite did not change the recipe at all"

    # A second pass must not rewind the pin it just wrote.
    cmp "$fixture/s1/PKGBUILD.pre" "$ws/packages/demo/PKGBUILD" || fail "input recipe was modified"
    cp "$recipe/PKGBUILD" "$ws/packages/demo/PKGBUILD"
    run_sync_phase "$ws" "$fixture/s1/out2" "$fixture/s1/err2" "$fixture/s1/state"
    [ "$SY_RC" = 0 ] || fail "the second pass is rc 0, got $SY_RC:" "$fixture/s1/err2"
    if grep -F "snapshot pin " "$fixture/s1/err2"; then fail "the second pass moved the pin"; fi
    grep -F "#commit=$boundary" "$recipe/PKGBUILD" >/dev/null \
        || fail "the second pass moved the pin again:" "$recipe/PKGBUILD"
)

# ─── 1b. a genuinely skewed recipe is NAMED, never silently re-derived ─────
(
    set -euo pipefail
    ws="$fixture/s1b/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s1b/makepkg.log"

    srcdest="$fixture/s1b/srcdest"
    mkdir -p "$srcdest"
    mapfile -t shas < <(make_mirror "$srcdest" demo)
    old=${shas[0]}
    # The committed pkgver is deliberately NOT what pkgver() says at that pin.
    snapshot_recipe "$ws" demo "https://example.invalid/demo" "$old" hand-edited
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/demo"
    run_sync_phase "$ws" "$fixture/s1b/out" "$fixture/s1b/err" "$fixture/s1b/state"

    [ "$SY_RC" = 0 ] || fail "a skewed pin still advances, rc 0, got $SY_RC:" "$fixture/s1b/err"
    grep -F 'version skew found at the OLD pin' "$fixture/s1b/err" >/dev/null \
        || fail "the skew was not reported:" "$fixture/s1b/err"
    grep -F 'hand-edited' "$fixture/s1b/err" >/dev/null \
        || fail "the skew note does not name the recorded version:" "$fixture/s1b/err"
    # Both fields move together: the recipe leaves the pass coherent.
    grep -Fx 'pkgver=boundary' "$recipe/PKGBUILD" >/dev/null \
        || fail "the skewed recipe did not get the derived pkgver:" "$recipe/PKGBUILD"
)

# ─── 1c. the pin walks the MAINLINE, never a merged side history ───────────
# `rev-list -1 --before=<boundary>` without `--first-parent` answers with the
# newest commit ANYWHERE in the merged topology, so a project whose mirror
# merged a sibling repository can be pinned to that repository's tree. The
# live `rust` mirror measures 25 of 30 boundaries off-mainline, one of them a
# `clippy` commit with no `compiler/` at all (2026-11-15). This arm builds that
# shape: a side branch whose tip is NEWER than the mainline commit and still
# BEFORE the boundary, merged with a date AFTER it — so only the traversal
# rule decides, and the fixture proves the mirror discriminates before it
# asserts on the engine.
(
    set -euo pipefail
    ws="$fixture/s1c/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s1c/makepkg.log"

    srcdest="$fixture/s1c/srcdest"
    wt="$srcdest/.work/merged"
    mkdir -p "$wt"
    (cd "$wt" && git_env init -q -b main .)
    printf 'base\n' >"$wt/tag"
    commit_at "$wt" base "$WEEK_BEFORE"
    base=$(git_env -C "$wt" rev-parse HEAD)

    # The side history: newer than the mainline commit, older than the
    # boundary. A project this mirror merged, not a snapshot of it.
    (cd "$wt" && git_env checkout -q -b side)
    printf 'side\n' >"$wt/side-marker"
    commit_at "$wt" side "$BEFORE_BOUNDARY"
    side=$(git_env -C "$wt" rev-parse HEAD)

    (cd "$wt" && git_env checkout -q main)
    printf 'mainline\n' >"$wt/tag"
    commit_at "$wt" mainline "$(date -u -d "$BOUNDARY -3 days" '+%Y-%m-%dT%H:%M:%SZ')"
    mainline=$(git_env -C "$wt" rev-parse HEAD)

    # The merge is later than the boundary, so it is never itself a candidate;
    # it only makes the side history reachable from the tip.
    GIT_AUTHOR_DATE="$AFTER_BOUNDARY" GIT_COMMITTER_DATE="$AFTER_BOUNDARY" \
        git_env -C "$wt" merge -q --no-ff -m merged side
    git_env clone -q --bare "$wt" "$srcdest/demo"

    # The arm is vacuous unless the side tip really is what a full traversal
    # answers: otherwise a first-parent bug would pass unnoticed.
    naive=$(git_env -C "$srcdest/demo" rev-list -1 --before="$BOUNDARY" HEAD)
    [ "$naive" = "$side" ] \
        || fail "the fixture mirror does not discriminate: a full traversal answers $naive, expected the side tip $side"
    [ "$side" != "$mainline" ] || fail "the fixture mirror has one history, not two"

    snapshot_recipe "$ws" demo "https://example.invalid/demo" "$base" base
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/demo"
    run_sync_phase "$ws" "$fixture/s1c/out" "$fixture/s1c/err" "$fixture/s1c/state"

    [ "$SY_RC" = 0 ] || fail "the snapshot pin move is rc 0, got $SY_RC:" "$fixture/s1c/err"
    grep -F "#commit=$mainline" "$recipe/PKGBUILD" >/dev/null \
        || fail "the pin did not advance to the mainline commit $mainline:" "$recipe/PKGBUILD"
    if grep -F "#commit=$side" "$recipe/PKGBUILD" >/dev/null; then
        fail "the pin landed on a merged side history ($side), not the project's mainline:" "$recipe/PKGBUILD"
    fi
    # The version follows the pin, and `tag` at the mainline commit says
    # "mainline" while the side commit never touched it — so a pin still on a
    # side tree cannot coincidentally read the right version.
    grep -Fx 'pkgver=mainline' "$recipe/PKGBUILD" >/dev/null \
        || fail "pkgver= did not follow the mainline pin:" "$recipe/PKGBUILD"
)

# ─── 2. a recipe that is not a snapshot is untouched ───────────────────────
(
    set -euo pipefail
    ws="$fixture/s2/ws"
    make_workspace "$ws" 1 1 low
    add_package "$ws" floating
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s2/makepkg.log"
    srcdest="$fixture/s2/srcdest"
    mkdir -p "$srcdest"
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/floating"
    cp "$recipe/PKGBUILD" "$fixture/s2/PKGBUILD.pre"
    run_sync_phase "$ws" "$fixture/s2/out" "$fixture/s2/err" "$fixture/s2/state"

    [ "$SY_RC" = 0 ] \
        || fail "a recipe that is not a snapshot is not an error, got $SY_RC:" "$fixture/s2/err"
    if grep -F 'mirror-missing' "$fixture/s2/err" >/dev/null; then
        fail "the snapshot pass claimed a recipe with no pin:" "$fixture/s2/err"
    fi
    cmp -s "$fixture/s2/PKGBUILD.pre" "$recipe/PKGBUILD" \
        || fail "a non-snapshot recipe was rewritten:" "$recipe/PKGBUILD"
    if grep -F 'snapshot pin' "$fixture/s2/err" >/dev/null; then
        fail "a non-snapshot recipe reported a pin move:" "$fixture/s2/err"
    fi
)

# ─── 3. an absent mirror DEFERS; nothing is fetched, nothing is written ────
(
    set -euo pipefail
    ws="$fixture/s3/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s3/makepkg.log"

    # An EMPTY SRCDEST: the recipe's mirror was never fetched.
    srcdest="$fixture/s3/srcdest"
    mkdir -p "$srcdest"
    snapshot_recipe "$ws" demo "https://example.invalid/demo" \
        0123456789abcdef0123456789abcdef01234567 old
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/demo"
    cp "$recipe/PKGBUILD" "$fixture/s3/PKGBUILD.pre"
    : >"$recipe/demo-aaa-1-any.pkg.tar.zst"
    run_sync_phase "$ws" "$fixture/s3/out" "$fixture/s3/err" "$fixture/s3/state"

    [ "$SY_RC" = 5 ] \
        || fail "an absent mirror is a DEFERRAL (rc 5), never a refusal, got $SY_RC:" "$fixture/s3/err"
    [[ $(rr2_outcome demo reason <"$fixture/s3/out") == source-unfetchable ]] || fail "missing deferral reason" "$fixture/s3/out"
    grep -F 'mirror-missing' "$fixture/s3/err" >/dev/null \
        || fail "the deferral does not name the mirror-missing evidence gap:" "$fixture/s3/err"
    if grep -F 'refusing to rewrite' "$fixture/s3/err" >/dev/null; then
        fail "an un-fetched mirror became an integrity stop:" "$fixture/s3/err"
    fi
    cmp -s "$fixture/s3/PKGBUILD.pre" "$recipe/PKGBUILD" \
        || fail "a deferred recipe was mutated:" "$recipe/PKGBUILD"
)

# A usable repository can still lack the recorded object.
(
    set -euo pipefail
    ws="$fixture/missing-object/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/missing-object/makepkg.log"

    srcdest="$fixture/missing-object/srcdest"
    mkdir -p "$srcdest"
    mapfile -t shas < <(make_mirror "$srcdest" demo)
    snapshot_recipe "$ws" demo "https://example.invalid/demo" \
        0123456789abcdef0123456789abcdef01234567 old
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/demo"
    cp "$recipe/PKGBUILD" "$fixture/missing-object/PKGBUILD.pre"
    : >"$recipe/demo-aaa-1-any.pkg.tar.zst"
    run_sync_phase "$ws" "$fixture/missing-object/out" "$fixture/missing-object/err" "$fixture/missing-object/state"

    [ "$SY_RC" = 5 ] \
        || fail "an absent recorded commit is a DEFERRAL (rc 5), never a refusal, got $SY_RC:" "$fixture/missing-object/err"
    [[ $(rr2_outcome demo reason <"$fixture/missing-object/out") == source-unfetchable ]] || fail "missing deferral reason" "$fixture/missing-object/out"
    grep -F 'merge-base' "$fixture/missing-object/err" >/dev/null \
        || fail "the deferral does not name the failed ancestry probe:" "$fixture/missing-object/err"
    if grep -F 'refusing to rewrite' "$fixture/missing-object/err" >/dev/null; then
        fail "an un-fetched mirror became an integrity stop:" "$fixture/missing-object/err"
    fi
    cmp -s "$fixture/missing-object/PKGBUILD.pre" "$recipe/PKGBUILD" \
        || fail "a deferred recipe was mutated:" "$recipe/PKGBUILD"

    recipe="$ws/packages/demo"
    sed -i "s/0123456789abcdef0123456789abcdef01234567/${shas[0]}/" "$recipe/PKGBUILD"
    printf '\npkgver() { return 2; }\n' >>"$recipe/PKGBUILD"
    cp "$recipe/PKGBUILD" "$fixture/missing-object/PKGBUILD.pre"
    run_sync_phase "$ws" "$fixture/missing-object/out" "$fixture/missing-object/err" "$fixture/missing-object/state"
    [ "$SY_RC" = 3 ] \
        || fail "a present pkgver function returning 2 must refuse, got $SY_RC:" "$fixture/missing-object/err"
    [[ $(rr2_outcome demo reason <"$fixture/missing-object/out") == sync-refused ]] \
        || fail "missing sync refusal" "$fixture/missing-object/out"
    cmp -s "$fixture/missing-object/PKGBUILD.pre" "$recipe/PKGBUILD" \
        || fail "the failed evaluation changed the recipe" "$recipe/PKGBUILD"

    recipe="$ws/packages/demo"
    sed -i '/^pkgver() {$/,/^}$/d; /^pkgver() { return 2; }$/d' "$recipe/PKGBUILD"
    run_sync_phase "$ws" "$fixture/missing-object/out" "$fixture/missing-object/err" "$fixture/missing-object/state"
    [ "$SY_RC" = 0 ] && grep -F 'has no pkgver() function' "$fixture/missing-object/err" >/dev/null \
        || fail "a genuinely absent snapshot function keeps its pin:" "$fixture/missing-object/err"

    recipe="$ws/packages/demo"
    printf '\n[[ ${pkgdir:-} != */eval-pkgdir ]] || exit 2\n' >>"$recipe/PKGBUILD"
    run_sync_phase "$ws" "$fixture/missing-object/out" "$fixture/missing-object/err" "$fixture/missing-object/state"
    [ "$SY_RC" = 3 ] && [[ $(rr2_outcome demo reason <"$fixture/missing-object/out") == sync-refused ]] \
        || fail "a sourcing failure is not an absent function:" "$fixture/missing-object/err"

    recipe="$ws/packages/demo"
    sed -i '/eval-pkgdir/d' "$recipe/PKGBUILD"
    cat >"$ws/bin/git" <<'STUB'
#!/usr/bin/env bash
if [[ " $* " == *" rev-parse "* && " $* " == *" refs/remotes/origin/HEAD^{commit} "* ]]; then
    exit 128
fi
exec /usr/bin/git "$@"
STUB
    chmod +x "$ws/bin/git"
    run_sync_phase "$ws" "$fixture/missing-object/out" "$fixture/missing-object/err" "$fixture/missing-object/state"
    [ "$SY_RC" = 5 ] && [[ $(rr2_outcome demo reason <"$fixture/missing-object/out") == source-unfetchable ]] \
        || fail "a fatal ref probe must stop before trying the next ref:" "$fixture/missing-object/err"
    grep -F 'rev-parse for refs/remotes/origin/HEAD' "$fixture/missing-object/err" >/dev/null \
        || fail "fatal ref probe should name the failed phase and ref:" "$fixture/missing-object/err"

)

# ─── 4. multi-source evaluation + makepkg's name rule ─────────────────────
(
    set -euo pipefail
    ws="$fixture/s4/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s4/makepkg.log"

    srcdest="$fixture/s4/srcdest"
    mkdir -p "$srcdest"
    mapfile -t primary_shas < <(make_mirror "$srcdest" primary)
    primary_old=${primary_shas[0]}
    primary_boundary=${primary_shas[1]}
    mapfile -t v8_shas < <(make_mirror "$srcdest" onlyoffice.github.io)
    v8_pinned=${v8_shas[0]}

    # `pkgver()` reads the SECOND source's checkout, whose name carries a dot:
    # `onlyoffice.github.io` is a real makepkg source name, and a
    # `.git`-truncating name rule looks for `onlyoffice` instead — a mirror
    # that does not exist, so the pass would defer instead of evaluating.
    id=multi-git
    mkdir -p "$ws/packages/$id"
    {
        printf 'pkgname=%s\n' "$id"
        printf 'pkgver=stale\n'
        printf 'pkgrel=1\n'
        printf 'arch=(any)\n'
        printf 'source=(\n'
        printf '    "primary::git+https://example.invalid/primary#commit=%s"\n' "$primary_old"
        printf '    "onlyoffice.github.io::git+https://example.invalid/onlyoffice.github.io#commit=%s"\n' "$v8_pinned"
        printf ')\n'
        printf 'pkgver() {\n'
        printf '    cd "$srcdir/onlyoffice.github.io"\n'
        printf '    cat tag\n'
        printf '}\n'
    } >"$ws/packages/$id/PKGBUILD"
    set_topology_record "$ws" "$id" git
    srcdest_for "$ws" "$srcdest"

    recipe="$ws/packages/$id"
    run_sync_phase "$ws" "$fixture/s4/out" "$fixture/s4/err" "$fixture/s4/state"

    [ "$SY_RC" = 0 ] \
        || fail "the multi-source pin pass is rc 0, got $SY_RC:" "$fixture/s4/err"
    grep -F "#commit=$primary_boundary" "$recipe/PKGBUILD" >/dev/null \
        || fail "the PRIMARY pin was not advanced:" "$recipe/PKGBUILD"
    # The second source stays at the pin the recipe already records (the pass
    # advances only the primary), so pkgver() must have run inside the dotted
    # checkout and read ITS tag — "old".
    grep -Fx 'pkgver=old' "$recipe/PKGBUILD" >/dev/null \
        || fail "pkgver() did not read the second source's checkout:" "$recipe/PKGBUILD"
    if grep -F 'mirror-missing' "$fixture/s4/err" >/dev/null; then
        fail "the dotted source name resolved to a missing mirror — makepkg's get_filename was not followed:" \
            "$fixture/s4/err"
    fi
)

# ─── 5. a mirror that EXISTS but is unusable is healed, then advances ──────
# A bare mirror whose refs/ was removed (an empty-directory sweep, never git)
# answers "not a git repository" to every question, so every candidate ref
# failed and the pass reported `ref-unresolvable` — naming a ref spelling that
# was never the problem (2026-11-15, 208 of 505 host mirrors in this state).
# The heal restores the `refs/` level only: every loose ref is already in
# packed-refs, so the pin still resolves and nothing is re-fetched.
(
    set -euo pipefail
    ws="$fixture/s5/ws"
    make_workspace "$ws" 1 1 low
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SNAPSHOT_MAKEPKG_LOG="$fixture/s5/makepkg.log"

    srcdest="$fixture/s5/srcdest"
    mkdir -p "$srcdest"
    # snapshot_recipe names its source after the recipe id, so the mirror
    # makepkg would use is $srcdest/demo.
    mapfile -t shas < <(make_mirror "$srcdest" demo)
    old=${shas[0]}
    boundary=${shas[1]}

    snapshot_recipe "$ws" demo "https://example.invalid/swept" "$old" old
    srcdest_for "$ws" "$srcdest"

    # The corruption: refs/ gone, everything else intact.
    rm -rf "$srcdest/demo/refs"
    [ ! -d "$srcdest/demo/refs" ] || fail "the fixture failed to sweep refs/"
    git_env -C "$srcdest/demo" rev-parse HEAD >/dev/null 2>&1 \
        && fail "a refs-less mirror must not be readable by git before the heal"

    recipe="$ws/packages/demo"
    run_sync_phase "$ws" "$fixture/s5/out" "$fixture/s5/err" "$fixture/s5/state"

    [ "$SY_RC" = 0 ] \
        || fail "a healable mirror must not park the recipe, got $SY_RC:" "$fixture/s5/err"
    grep -F "demo: mirrored repository repaired (refs/ restored)" "$fixture/s5/err" >/dev/null \
        || fail "the heal was silent — a write into the source cache must be announced:" "$fixture/s5/err"
    grep -F "#commit=$boundary" "$recipe/PKGBUILD" >/dev/null \
        || fail "the pin did not advance after the heal:" "$recipe/PKGBUILD"
    [ -d "$srcdest/demo/refs" ] || fail "refs/ was not restored at $srcdest/demo/refs"
    # The heal must not be reported as the OLD fault classes.
    if grep -F 'ref-unresolvable' "$fixture/s5/err" >/dev/null; then
        fail "a corrupt mirror is still blamed on a ref spelling:" "$fixture/s5/err"
    fi
    if grep -F 'mirror-missing' "$fixture/s5/err" >/dev/null; then
        fail "a PRESENT mirror is still reported absent:" "$fixture/s5/err"
    fi
)
