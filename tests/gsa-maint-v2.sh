#!/usr/bin/env bash
set -euo pipefail

# tests/gsa-maint-v2.sh — the `-M` maintain surface of the NATIVE engine
# (`gsa`, crates/gsa-maint + crates/gsa-cli/src/maint.rs; contract
# docs/design/gsa-contract.md §B.7/§E.2/§E.4/§G.1/§J/§K.3/§H/§L). Everything here is
# synthetic: $TMPDIR workspaces, stub `makepkg`/`sudo`/`pacman` executables,
# scratch `pacman.conf`/`config/sets/` targets and a `--state-dir` override on
# EVERY engine call — the real `/var/lib/gsa` is never read or written
# (asserted inside each section and again at fixture end). Expectations are
# DERIVED (contract §L.3): expected rows are computed from the synthetic
# state and files each section itself created (paths, seeded closure names,
# seeded history records, mtime ordering), never from pinned opaque counts;
# where a summary carries a count (`audit <family> N finding(s)`,
# `doctor report N finding(s)`) the fixture recomputes N from the row stream.
#
# Pinned here (ten ( subshell ) sections; run one alone with
# GSA_MAINT_V2_ONLY=a…j):
#   a. `-Ma` audit report is report-only (§E.4): rc 0 on a synthetic
#      workspace that deliberately carries findings (unregistered recipe
#      dir, legacy `.Stable/` path reference, stale `.tmp.` artifact); rows
#      follow the §E.2 grammar `<subject> <action> <reason…>` and each
#      family summary agrees with its own finding rows.
#   b. `-Md` report vs `--fix`: a deleted archive leaves an orphan index
#      ROW, a staged archive beside a recipe with no row is an orphan
#      ARCHIVE; the report names both (rc 0), `--fix` tombstones the row and
#      reindexes the archive with rows naming each action (rc 0), and the
#      re-report shows both findings gone.
#   c. `-Mi` IgnorePkg closure of a scratch `pacman.conf` (never
#      /etc/pacman.conf): one entry declared by a committed recipe (in-use),
#      one declared by nothing (stale), one wanted name missing from the
#      closure. Default reports drift; `--prune` removes ONLY the stale name
#      (the declared one survives — the pruning-safety assertion) and
#      `--backfill` adds the missing declared name; mutation stays in the
#      scratch conf.
#   d. `-Ml` log browse/tail/retention: synthetic `<state>/logs/` files
#      incl. rotated `<pkg>.log.N` siblings with fixture-set mtimes; the
#      listing rows name every log, `--tail <ref>` renders the tail,
#      `--keep N` keeps the N newest per stem (mtime order DERIVED from the
#      timestamps the section set) and deletes the rest with `keep`/`pruned`
#      rows.
#   e. `-Mm` mirrors: one git-source group whose canonical is missing (the
#      other twin earns a dangling `link` row) with a populated non-git
#      member (`skip`, never replaced), and one group of two real git
#      clones (`git init` under GIT_CONFIG_COUNT=0). Confirmation model:
#      `--dry-run` renders rc 0 and mutates nothing, without `--noconfirm`
#      the plan prints and the run stops rc 3 `confirmation-required`
#      applying NOTHING, with `--noconfirm` it applies (dangling link
#      created, populated dir untouched). As root the verb refuses (the
#      refusal itself is asserted and the section notes the skip).
#   f. `-Ms`/`-Mw` sets: a committed `config/sets/` file and the state kv
#      store drift apart; listing REPORTS the drift and leaves the config
#      bytes byte-identical; `--add`/`--remove` edit the kv side only (rows
#      name the edit); a computed set (`@stale`) as edit target refuses;
#      the `--add`+`--remove` fence is rc 2.
#   g. `-Mh` run history: two real stub `-B` runs land real records; the
#      list shows both with their continuations; `--show <id>` re-renders a
#      stored record byte-identical to the block its run emitted (diff);
#      `--prune` retention over a seeded history (finished + unfinished
#      records) keeps every unfinished record as a resume pointer, prunes
#      the oldest finished ones beyond the budget and compacts
#      history.jsonl. Also the §J.3 override check (flag beats env, env
#      alone relocates the root) with the /var/lib/gsa assertion.
#   h. `-Mc`/`-Mcc`/`-Mccc` + safety + continuation pin + rc classes:
#      strength 1 prunes only the selection's trees/archives, strength 2
#      sweeps every archive, strength 3 additionally pulls sources after
#      the same confirmation model (downloads, companions, staging trees
#      and the pulled source-clone directory are all removed — the clone
#      recursively — the row and the filesystem agree, never a silent
#      half-state); an archive whose recipe is named in the
#      newest stored run record's `remaining:` earns
#      `keep … referenced-by-run` and its file survives every strength, and
#      a symlinked archive is never deleted or followed (its outside target
#      survives). A `flock(1)` holder on `<state>/locks/run.lock` makes a
#      mutating verb refuse rc 3 `run-in-flight` without touching anything.
#      The build run's `format: 2` block (rr-v2.bash) carries every -M
#      spelling and sub-flag in `not-mirrored:` and its `command:` never
#      contains an `-M` token. rc classes asserted by exact code: usage 2
#      (bare `-M`, `-Mc` without selection), refusal 3 (confirmation,
#      run-in-flight).
#   m. `-Ma`'s `recipe-integrity` family names the source claims a recipe
#      cannot honour: a declared local source absent from the recipe dir and
#      a REMOTE non-signature source pinned `SKIP` (a clean audit must not
#      bless either), while a detached signature's `SKIP` and a `git-lfs+`
#      transport are NEVER findings (R2-juno-3). The family prints a
#      `scope=` row saying what it means, and the report closes with an
#      `audit total` row whose count is the number of finding rows.
#   k. side-car integrity (rule 71): a truncated `runs/history.jsonl` is
#      named by `-Mh` (and `--show` refuses rather than renumbering), a
#      truncated `index/binpkg.jsonl` makes `-Qb` refuse, and `-Ma`'s
#      `state-integrity` family reports the torn store plus an index row
#      whose archive is gone — never `clean`.
#   i. `-Mm` permission split, the build-user fallback run lock (finding
#      H10): the verb must run as the build user (§B.7) but the state
#      root's `run.lock` is unopenable to that user — with the state root
#      modeled untouchable (§J.1 dirs pre-created, tree and `locks/` mode
#      555; the fixture is not the real build user, so a mode carries the
#      split) the run passes the lock gate through the build-user fallback
#      lock and reaches its mirror work (the applied link row is the
#      post-lock observable — the no-`--noconfirm` stop answers BEFORE the
#      lock), `sudo gsa -Mm` still refuses rc 3 naming the build-user
#      requirement, and a held fallback lock answers `run-in-flight` naming
#      the fallback path (so the refusal provably came through the
#      fallback, never the state lock). Red-first mutation probes (fallback
#      removed; busy state lock falling back) recorded in the change report.
#
# Red-first (contract §L.4): the pruning-safety deliverable is mutation-
# probed during development — breaking `protect::referenced_by_run` in
# crates/gsa-maint/src/protect.rs (returning an empty set) makes section h
# fail NAMED (`keep referenced-by-run` row missing / the referenced archive
# deleted) while the unreferenced rows stay green; the probe restores the
# source byte-identically (sha256 + `git diff -- crates/gsa-maint/src`), and
# `touch`es it, then the fixture goes green again. The probe's red message,
# restore proof and green rerun are recorded in the change report.
#
# House conventions: `( subshell )` sections (each an isolated scenario with
# its own workspace AND its own state root), inline oracle stubs (§D.2),
# `fail()` prefixes, and tests/lib/rr-v2.bash's `format: 2` parser +
# run_engine with GSA_TEST_ENGINE=gsa.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-maint-v2.XXXXXX")
# These archive assertions use the sibling cache selected by rr2_engine_argv.
unset GSA_BUILD_DIR
# Root-safe cleanup: a privileged run leaves ROOT-owned state behind (§B.10 —
# engine-side state is root-owned), so the EXIT trap escalates first through
# the ABSOLUTE /usr/bin/sudo (never the PATH stub).
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# Section filter: GSA_MAINT_V2_ONLY=<a..i> runs exactly one section.
want() { [ -z "${GSA_MAINT_V2_ONLY:-}" ] || [ "${GSA_MAINT_V2_ONLY}" = "$1" ]; }

# The real /var/lib/gsa must never move under this fixture (§J.3: every
# state root here is an override). Fingerprint the tree (names, sizes,
# mtimes) now; re-checked inside every section and at fixture end.
varlib_fingerprint() {
    (find /var/lib/gsa -printf '%p %s %T@\n' 2>/dev/null || true) | sort | md5sum
}
varlib_before=$(varlib_fingerprint)
assert_varlib_unchanged() {
    local now
    now=$(varlib_fingerprint)
    [ "$now" = "$varlib_before" ] ||
        fail "the real /var/lib/gsa moved under tests/gsa-maint-v2.sh — every state root must be a --state-dir/GSA_STATE_DIR override (§J.3)"
}

# ─── The engine under test: the INSTALLED binary (contract §L.10 — smoke
# test what the user runs — never a nested target/ build). GSA_TEST_GSA_BIN
# is the explicit pre-install override (rr-v2.bash run_engine convention). ──────
if [ -z "${GSA_TEST_GSA_BIN:-}" ]; then
    GSA_TEST_GSA_BIN=$(command -v gsa) || {
        printf 'contract §L.10: no installed gsa on PATH — install gsa-pm, or set GSA_TEST_GSA_BIN explicitly\n' >&2
        exit 1
    }
fi
[ -x "$GSA_TEST_GSA_BIN" ] || fail "the engine under test is not executable: $GSA_TEST_GSA_BIN"
export GSA_TEST_ENGINE=gsa
export GSA_TEST_GSA_BIN

# ─── Oracle stubs and derivation helpers (inline: §D.2 keeps oracles in the
# fixture that gives them meaning) ──────────────────────────────────────────

# stage_pkginfo STAGE PKGBASE PKGNAME PKGVER — the staged `.PKGINFO` of one
# hand-built archive (the metadata truth rule 9 makes authoritative).
stage_pkginfo() {
    local stage=$1 base=$2 name=$3 ver=$4
    mkdir -p "$stage"
    {
        printf 'pkgbase = %s\n' "$base"
        printf 'pkgname = %s\n' "$name"
        printf 'pkgver = %s\n' "$ver"
        printf 'arch = any\n'
    } >"$stage/.PKGINFO"
}

# make_archive OUT STAGE — one real `.pkg.tar.zst` from a prepared stage dir.
# The stage is consumed.
make_archive() {
    local out=$1 stage=$2
    mkdir -p "$(dirname "$out")"
    tar --zstd -cf "$out" -C "$stage" .PKGINFO
    rm -rf -- "$stage"
}

# write_stub_makepkg DIR — the scenario makepkg: one real `.pkg.tar.zst` per
# build beside the recipe, carrying its own `.PKGINFO` truth (the hash-bound
# index registration reads it).
write_stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -eu
case " $* " in
*" --verifysource "*) exit 0 ;; # fetch children are advisory here
esac
id=$(basename "$PWD")
stage="$PWD/.stage-$id-$$"
mkdir -p "$stage"
{
    printf 'pkgbase = %s\n' "$id"
    printf 'pkgname = %s\n' "$id"
    printf 'pkgver = 1.0.0-1\n'
    printf 'arch = any\n'
} >"$stage/.PKGINFO"
tar --zstd -cf "${PKGDEST:?}/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
rm -rf "$stage"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# maint_ws DIR — one workspace with the stubs on PATH (the sudo/pacman
# passthroughs keep any accidental escalation away from the host).
maint_ws() {
    local ws=$1
    write_stub_makepkg "$ws"
    stub_sudo "$ws"
    stub_pacman "$ws"
    export PATH="$ws/bin:$PATH"
    : >"$ws/bin/.pacman.log"
    export GSA_FAKE_PACMAN_LOG="$ws/bin/.pacman.log"
}

# rows_shape TEXT — the §E.2 row grammar: every line is
# `<subject> <action> [reason…]` (≥2 fields, single-line, no stray edges).
rows_shape() {
    printf '%s\n' "$1" | awk '
        NF < 2 || $0 ~ /^ / || $0 ~ / $/ { print; bad = 1 }
        END { exit bad }
    '
}

# has_row TEXT NEEDLE [DESC] — one full row fragment must be present.
has_row() {
    printf '%s\n' "$1" | grep -F -- "$2" >/dev/null ||
        fail "missing row ($3): '$2' in:
$1"
}

# absent_row TEXT NEEDLE [DESC] — no row may carry this fragment.
absent_row() {
    if printf '%s\n' "$1" | grep -F -- "$2" >/dev/null; then
        fail "unexpected row ($3): '$2' in:
$1"
    fi
}

# ─── a. -Ma: the audit report is report-only, even with findings (§E.4) ────
if want a; then
    (
        set -euo pipefail
        ws="$fixture/a/ws"
        state="$fixture/a/state"
        make_workspace "$ws" 1 auto low
        add_package "$ws" auda "$gsa_meta_any" git

        # Three seeded findings, one per family this section pins.
        mkdir -p "$ws/packages/ghost"
        printf 'pkgname=ghost\n' >"$ws/packages/ghost/PKGBUILD" # package-drift
        printf 'old .Stable/ layout note\n' >"$ws/legacy-note.txt" # legacy-layout
        mkdir -p "$state"
        printf 'dead temp\n' >"$state/junk.tmp.1" # stale-artifact

        mkdir -p "$ws/bin" "$ws/db/local"
        cat >"$ws/bin/pacman-conf" <<'STUB'
#!/bin/sh
[ "$1" = DBPath ] || exit 1
printf '%s\n' DBPath >>audit-db-lookups
printf '%s/db\n' "$PWD"
STUB
        chmod +x "$ws/bin/pacman-conf"
        export PATH="$ws/bin:$PATH"

        run_engine "$ws" -Ma --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ma is report-only and exits 0 even with findings (§E.4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $(cat "$ws/audit-db-lookups") == DBPath ]] ||
            fail "the audit must share one local DB snapshot across its report families"
        rows_shape "$FIXTURE_OUTPUT" ||
            fail "-Ma rows must follow <subject> <action> <reason…> (§E.2): $FIXTURE_OUTPUT"

        # The seeded findings are named (derived from the artifacts above).
        has_row "$FIXTURE_OUTPUT" "package-drift packages/ghost unregistered-recipe-dir" "unregistered recipe dir"
        has_row "$FIXTURE_OUTPUT" "legacy-layout $ws/legacy-note.txt:1 .Stable/" "legacy layout reference"
        has_row "$FIXTURE_OUTPUT" "stale-artifact $state/junk.tmp.1 tmp-artifact" "stale tmp artifact"

        # Report-only means findings never change rc — prove findings exist.
        [ "$(vgrep "$FIXTURE_OUTPUT" -c ' unregistered-recipe-dir')" -ge 1 ] ||
            fail "-Ma must actually report findings (else rc 0 proves nothing): $FIXTURE_OUTPUT"

        # Each family summary agrees with its own finding rows (derived).
        for family in legacy-layout package-drift toolchain-edge stale-artifact \
            recipe-contract version-sync-skew installed-pgo; do
            summary=$(printf '%s\n' "$FIXTURE_OUTPUT" |
                awk -v f="$family" '$1 == "audit" && $2 == f { print; exit }')
            [ -n "$summary" ] || fail "-Ma must summarise family $family: $FIXTURE_OUTPUT"
            count=$(printf '%s\n' "$FIXTURE_OUTPUT" | awk -v f="$family" '$1 == f' | wc -l)
            case $summary in
            *" clean")
                [ "$count" = 0 ] ||
                    fail "family $family says clean but has $count finding rows: $FIXTURE_OUTPUT"
                ;;
            *" $count finding(s)") ;;
            *)
                fail "family $family summary disagrees with its rows ('$summary' vs $count rows): $FIXTURE_OUTPUT"
                ;;
            esac
        done
        assert_varlib_unchanged
    )
fi

# ─── b. -Md: report vs --fix over orphan rows and orphan archives ──────────
if want b; then
    (
        set -euo pipefail
        ws="$fixture/b/ws"
        state="$fixture/b/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" doca "$gsa_meta_any" git
        add_package "$ws" docb "$gsa_meta_any" git

        # Orphan ROW: a real build registers its archive, then the archive
        # disappears — the row outlives its referent.
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" docb
        [ "$FIXTURE_RC" = 0 ] || fail "the seeding build is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        gone="$ws/../.rr2-build/pkgs/docb-1.0.0-1-any.pkg.tar.zst"
        [ -f "$gone" ] || fail "the stub build produced no archive: $gone"
        rm -f "$gone"

        # Orphan ARCHIVE: staged beside a recipe, no index row at all.
        stage="$fixture/b/stage"
        stage_pkginfo "$stage" doca doca 9.9.9-1
        ghost="$ws/packages/doca/doca-9.9.9-1-any.pkg.tar.zst"
        make_archive "$ghost" "$stage"

        run_engine "$ws" -Md --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Md reports and exits 0 (§E.4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "$gone orphan-row archive-gone docb instance=1" "orphan index row"
        has_row "$FIXTURE_OUTPUT" "$ghost orphan-archive no-index-row doca" "orphan archive"
        # The state root is root-owned BY DESIGN (§J, rule 19): an
        # unprivileged doctor over it must report no ownership finding —
        # `want` is the state root's own owner, never the invoking user
        # (2026-11-11 blind-review finding: 25 `wrong-owner uid=0 want=1000`
        # rows on a fresh root, and `--fix` could never clear them).
        run_engine_user "$ws" -Md --state-dir "$state"
        [ "$FIXTURE_RC" -eq 0 ] \
            || fail "b: -Md as a plain user is rc 0 (report-only), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        absent_row "$FIXTURE_OUTPUT" "wrong-owner" "a root-owned state root is correct state"
        # The summary count is the row stream's own (derived, not pinned).
        summary=$(printf '%s\n' "$FIXTURE_OUTPUT" | awk '$1 == "doctor" && $2 == "report" { print; exit }')
        [ -n "$summary" ] || fail "-Md must lead with a doctor report row: $FIXTURE_OUTPUT"
        # A finding is a problem: the `local-db health ok` row is the health
        # statement and is excluded from the count (derived from the row
        # stream, never pinned).
        # …and the rule is general: ANY `health ok` row is a statement (the
        # run-lock row is one too, R2-vera-8), every other row a finding.
        findings=$(printf '%s\n' "$FIXTURE_OUTPUT" | tail -n +2 \
            | awk '!($2 == "health" && $3 == "ok")' | wc -l)
        case $summary in
        *" $findings finding(s)") ;;
        *) fail "doctor summary disagrees with its rows ('$summary' vs $findings rows): $FIXTURE_OUTPUT" ;;
        esac

        # ── the RUN lock is in the diagnosis (R2-vera-8) ──────────────────
        # A person refused for `locks/run.lock` had no verb that described
        # it: `--stale-lock-check` is a hidden seam (§D.1), so the doctor —
        # which is documented — must state the lock, name a stale holder and
        # print the exact command. It is the one lock state a report can
        # answer without taking the lock itself.
        lock="$state/locks/run.lock"
        has_row "$FIXTURE_OUTPUT" "run-lock:$lock health ok free" \
            "an idle run lock is a health statement, never a finding"
        # Stage the report's repro: a plain `flock` holds the run lock and no
        # engine pid is recorded in it. Root-owned, exactly as a run leaves
        # it (the engine runs as root here); read-only is all flock needs.
        /usr/bin/sudo -n touch "$lock"
        exec 8<"$lock"
        flock -n 8 || fail "b: could not take the fixture's own run lock"
        run_engine "$ws" -Md --state-dir "$state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md over a held run lock is rc 0: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "run-lock:$lock stale-run-lock" >/dev/null \
            || fail "b: a run lock no live gsa holds must be a finding: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "no gsa process holds it" >/dev/null \
            || fail "b: the finding must judge whether a live gsa holds it: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "clear it: rm $lock" >/dev/null \
            || fail "b: the finding must print the exact remedy: $FIXTURE_OUTPUT"
        [ -f "$lock" ] || fail "b: the doctor deleted a held run lock"
        exec 8<&-

        # A LIVE gsa holder is the normal busy state, never a finding: the
        # same run lock, held by a process whose argv[0] is `gsa` (a bash
        # `exec -a` fork of flock — the command line IS the liveness
        # evidence, so no real build is needed).
        # The holder is ONE process: bash takes the fd and the flock, then
        # execs the sleeper with argv[0] = gsa, so the descriptor (and the
        # lock) survive the exec and killing the pid releases both — a
        # `flock` over a command would leave its child holding the fd.
        mkdir -p "$fixture/b/bin"
        cat >"$fixture/b/bin/gsa" <<EOF
#!/bin/bash
exec 9<"$lock"
flock -n 9 || exit 1
exec -a gsa sleep 30
EOF
        chmod +x "$fixture/b/bin/gsa"
        "$fixture/b/bin/gsa" &
        live_holder=$!
        for _ in $(seq 1 100); do
            run_engine "$ws" -Md --state-dir "$state"
            vgrep "$FIXTURE_OUTPUT" -F "run-lock:$lock health ok held" >/dev/null && break
            sleep 0.05
        done
        vgrep "$FIXTURE_OUTPUT" -F "run-lock:$lock health ok held" >/dev/null \
            || fail "b: a live gsa holder must be a health statement: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "is a live gsa run" >/dev/null \
            || fail "b: the row must name the live holder: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "stale-run-lock" >/dev/null \
            && fail "b: a live gsa holder is never a stale lock: $FIXTURE_OUTPUT"
        kill "$live_holder" 2>/dev/null || true
        wait "$live_holder" 2>/dev/null || true

        # --fix applies exactly the named repairs (rc 0).
        run_engine "$ws" -Md --fix --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Md --fix succeeds on clean repairs, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "$gone tombstoned orphan-row docb instance=1" "orphan-row tombstone"
        has_row "$FIXTURE_OUTPUT" "$ghost reindexed doca instance=1" "orphan-archive reindex"

        # Re-report: both seeded findings are gone (derived from the seeds).
        run_engine "$ws" -Md --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Md after --fix is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        absent_row "$FIXTURE_OUTPUT" "orphan-row" "orphan row must be tombstoned"
        absent_row "$FIXTURE_OUTPUT" "orphan-archive" "orphan archive must be reindexed"

        # A healthy root is NOT a finding: the `local-db health ok` row is
        # the health statement, so a clean doctor says `doctor clean`
        # (2026-11-11 blind-review finding: `1 finding(s)` beside `ok`).
        clean_ws="$fixture/b/clean-ws"
        make_workspace "$clean_ws" 1 auto low
        maint_ws "$clean_ws"
        add_package "$clean_ws" docok "$gsa_meta_any" git
        run_engine "$clean_ws" -Md --state-dir "$fixture/b/clean-state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md on a clean root is rc 0: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "doctor clean" "a healthy root reports clean, not a finding"
        absent_row "$FIXTURE_OUTPUT" " finding(s)" "a health-ok row is never counted as a finding"
        # A repair pass that repaired nothing says so (an empty capture read
        # as "did it even run?" — 2026-11-11 blind-review finding).
        run_engine "$clean_ws" -Md --fix --state-dir "$fixture/b/clean-state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md --fix on a clean root is rc 0: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "doctor clean nothing to repair" \
            "a repair pass with nothing to do must say so"
        # A healthy tree asks no consent: `-Mm` with nothing to change is a
        # SUCCESS (2026-11-11 blind-review finding: `clean` then rc 3).
        run_engine_user "$clean_ws" -Mm --state-dir "$fixture/b/clean-state"
        [ "$FIXTURE_RC" -eq 0 ] \
            || fail "b: -Mm with nothing to do is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "mirrors clean" "the mirror plan reports clean"

        # ── a corrupt store row is a finding the doctor OWNS (R2-vera-3) ──
        # A torn index row makes `-Q`/`-Qb` refuse outright, so a doctor that
        # called the same state clean left the one defect nothing could read
        # out of the diagnosis AND out of its own repair plan. Seeded as a
        # TORN TAIL (no terminator) — the class `CorruptLine::remedy` can name
        # a repair for — in a state root of its own so the assertions above
        # keep their seeds.
        corrupt_state="$fixture/b/corrupt-state"
        corrupt_ws="$fixture/b/corrupt-ws"
        make_workspace "$corrupt_ws" 1 auto low
        maint_ws "$corrupt_ws"
        add_package "$corrupt_ws" docz "$gsa_meta_any" git
        run_engine "$corrupt_ws" -B --no-prefetch --leaf --state-dir "$corrupt_state" docz
        [ "$FIXTURE_RC" = 0 ] || fail "b: the corrupt-state seed build is rc 0: $FIXTURE_OUTPUT"
        index="$corrupt_state/index/binpkg.jsonl"
        /usr/bin/sudo -n test -f "$index" || fail "b: the seed build wrote no binpkg index: $index"
        # The INTACT count: this root carries findings of its own, so the
        # corrupt row has to be one MORE than the same state without it —
        # `doctor report` alone proves nothing about which row was counted.
        run_engine "$corrupt_ws" -Md --state-dir "$corrupt_state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md over the intact seed is rc 0: $FIXTURE_OUTPUT"
        intact_count=$(printf '%s\n' "$FIXTURE_OUTPUT" |
            awk '$1 == "doctor" && $2 == "report" { print $3; exit }')
        case $intact_count in
        '' | *[!0-9]*) fail "b: the intact seed reports no countable finding, so the delta cannot be read ('$intact_count'): $FIXTURE_OUTPUT" ;;
        esac
        printf '{"recipe_id":"docz","instance":"9.9-1","path":"/nope/x.pkg.tar.zst"' |
            /usr/bin/sudo -n tee -a "$index" >/dev/null

        # The reader that gates on the store refuses — the baseline the
        # doctor must not contradict.
        run_engine "$corrupt_ws" -Q --state-dir "$corrupt_state"
        [ "$FIXTURE_RC" != 0 ] || fail "b: -Q over a torn index must refuse: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "binpkg index is unreadable" "the reader names the torn index"

        # The doctor reports it as its own family, and the summary counts it.
        run_engine "$corrupt_ws" -Md --state-dir "$corrupt_state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md over a torn index is report-only rc 0: $FIXTURE_OUTPUT"
        # The line number is DERIVED from the store the seed built: the torn
        # tail follows whatever rows the real registration wrote.
        torn_line=$(/usr/bin/sudo -n awk 'END { print NR }' "$index")
        has_row "$FIXTURE_OUTPUT" "index:$torn_line corrupt-row docz line $torn_line:" \
            "the doctor names the corrupt index row"
        has_row "$FIXTURE_OUTPUT" "truncated tail line" "the finding says what is wrong"
        # The remedy is the SAME derivation the store's own refusal uses, so
        # the diagnosis is repairable rather than merely accurate.
        has_row "$FIXTURE_OUTPUT" "sudo -n truncate -s" "the finding names the repair"
        absent_row "$FIXTURE_OUTPUT" "corrupt-row corrupt-row" "the family word is never doubled"
        # The summary must COUNT it, not merely coexist with it: exactly one
        # finding more than the same state without the torn line, so a doctor
        # that listed the row and left the count alone reddens here.
        summary=$(printf '%s\n' "$FIXTURE_OUTPUT" | awk '$1 == "doctor" { print; exit }')
        counted=$(printf '%s\n' "$summary" | awk '{ print $3 }')
        case $counted in
        '' | *[!0-9]*) fail "b: the doctor summary carries no count ('$summary'): $FIXTURE_OUTPUT" ;;
        esac
        [ "$counted" -eq $((intact_count + 1)) ] ||
            fail "b: the corrupt row must be counted exactly once ($intact_count -> $counted): $FIXTURE_OUTPUT"

        # `--fix` names it and does NOT apply it: a `truncate -s 70%` store is
        # textually identical to a torn tail, so the engine hands the remedy
        # to a human (round-3 audit STD-R3-02) while still surfacing it in the
        # one verb that repairs.
        before=$(/usr/bin/sudo -n sha256sum "$index" | awk '{ print $1 }')
        run_engine "$corrupt_ws" -Md --fix --dry-run --state-dir "$corrupt_state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md --fix --dry-run is rc 0: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "index:$torn_line keep corrupt-row — human repair" \
            "the repair plan names the corrupt row and leaves it to a human"
        after=$(/usr/bin/sudo -n sha256sum "$index" | awk '{ print $1 }')
        [ "$before" = "$after" ] || fail "b: a dry-run plan must not touch the store"
        run_engine "$corrupt_ws" -Md --fix --state-dir "$corrupt_state"
        [ "$FIXTURE_RC" -eq 0 ] || fail "b: -Md --fix over a torn index is rc 0: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "index:$torn_line keep corrupt-row — human repair" \
            "an applied repair still hands the truncation to a human"
        after=$(/usr/bin/sudo -n sha256sum "$index" | awk '{ print $1 }')
        [ "$before" = "$after" ] ||
            fail "b: the engine never truncates a store (STD-R3-02): the bytes moved"

        assert_varlib_unchanged
    )
fi

# ─── c. -Mi: the IgnorePkg closure of a scratch pacman.conf ────────────────
if want c; then
    (
        set -euo pipefail
        ws="$fixture/c/ws"
        state="$fixture/c/state"
        make_workspace "$ws" 1 auto low
        add_package "$ws" ignorea "$gsa_meta_any" git
        add_package "$ws" ignoreb "$gsa_meta_any" git
        # `ignorec` is declared and never built: the `unbuilt` half of the
        # drift summary (an archive-less name `--backfill` must never add).
        add_package "$ws" ignorec "$gsa_meta_any" git
        # `ignoreb` must look BUILT: the backfill registers only names an
        # archive shipped (a never-built declared name would pin the stock
        # package of that name, blind review 2026-11-11 F9).
        mkdir -p "$fixture/c/stage"
        printf 'pkgbase = ignoreb\npkgname = ignoreb\npkgver = 1.0.0-1\narch = any\n' \
            >"$fixture/c/stage/.PKGINFO"
        tar --zstd -cf "$ws/packages/ignoreb/ignoreb-1.0.0-1-any.pkg.tar.zst" \
            -C "$fixture/c/stage" .PKGINFO

        # The closure under test: NEVER /etc/pacman.conf (§B.7's target is
        # the conf the verb is pointed at). `ignorea` is declared by a
        # committed recipe (in use), `gsamaintv2ghost` is declared by
        # nothing (stale), `ignoreb` is wanted but missing, `ignorec` is
        # wanted, missing, and NEVER BUILT — the two halves `--backfill`
        # treats differently.
        conf="$ws/pacman.conf"
        make_install_conf "$conf"
        printf 'IgnorePkg = ignorea gsamaintv2ghost\n' >>"$conf"

        run_engine "$ws" -Mi --config "$conf" --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mi reports drift and exits 0 (§E.4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "ignorea in-use in-use declared-by ignorea" "declared entry is in use"
        has_row "$FIXTURE_OUTPUT" "gsamaintv2ghost stale stale archives-gone" "undeclared entry is stale"
        has_row "$FIXTURE_OUTPUT" "ignoreb missing declared-by ignoreb" "wanted name is missing"

        # R2-vera-1: the header introduces the rows UNDER it and the drift
        # summary reconciles with the repair, so an operator can tell
        # "how many entries would change?" without computing anything.
        # Every count is derived from this scenario's own rows.
        report_out="$FIXTURE_OUTPUT"
        report_entries=$(grep -c -E '^[^ ]+ (in-use|stale) ' <<<"$report_out" || true)
        header_entries=$(sed -n 's/^ignorepkg closure entries=\([0-9]*\) .*/\1/p' <<<"$report_out")
        [ -n "$header_entries" ] \
            || fail "the -Mi header must name the closure size it introduces (R2-vera-1): $report_out"
        [ "$header_entries" = "$report_entries" ] \
            || fail "the -Mi header says $header_entries entries but classifies $report_entries (R2-vera-1): $report_out"
        grep -Eq '^ignorepkg closure entries=[0-9]+ in-use=[0-9]+ stale=[0-9]+; installed-db .* consulted for classification$' <<<"$report_out" \
            || fail "the -Mi header must mark the installed-DB census as an input, never the closure (R2-vera-1): $report_out"
        missing_rows=$(grep -c ' missing declared-by ' <<<"$report_out" || true)
        drift=$(sed -n 's/^ignorepkg drift missing=\([0-9]*\) addable=\([0-9]*\) unbuilt=\([0-9]*\)$/\1 \2 \3/p' <<<"$report_out")
        [ -n "$drift" ] || fail "the -Mi report must state one drift summary (R2-vera-1): $report_out"
        read -r d_missing d_addable d_unbuilt <<<"$drift"
        [ "$d_missing" = "$missing_rows" ] \
            || fail "drift missing=$d_missing disagrees with the $missing_rows missing rows (R2-vera-1): $report_out"
        [ "$d_missing" = "$((d_addable + d_unbuilt))" ] \
            || fail "drift must reconcile: missing=$d_missing ≠ addable=$d_addable + unbuilt=$d_unbuilt (R2-vera-1): $report_out"

        # …and the repair's plan IS that summary's `addable` set: the dry-run
        # backfill plans exactly as many adds as the report called addable.
        run_engine "$ws" -Mi --backfill --dry-run --config "$conf" --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mi --backfill --dry-run is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        planned=$(grep -c ' add planned$' <<<"$FIXTURE_OUTPUT" || true)
        [ "$planned" = "$d_addable" ] \
            || fail "the backfill plans $planned add(s) but the report called $d_addable addable (R2-vera-1): $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "ignorepkg backfill $d_unbuilt declared name(s) never built" "unbuilt tally matches the report"

        # --prune removes ONLY the stale name; the declared one survives —
        # the keep-in-use pruning guard (crates/gsa-maint/src/ignorepkg.rs).
        run_engine "$ws" -Mi --prune --config "$conf" --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mi --prune is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "ignorea keep in-use declared-by ignorea" "keep in-use row"
        has_row "$FIXTURE_OUTPUT" "gsamaintv2ghost remove stale archives-gone" "remove stale row"
        grep -q '^IgnorePkg = .*ignorea' "$conf" ||
            fail "the declared name must survive the prune (pruning safety): $(cat "$conf")"
        if grep -q 'gsamaintv2ghost' "$conf"; then
            fail "the stale name must leave the closure: $(cat "$conf")"
        fi

        # --backfill adds exactly the missing wanted name.
        run_engine "$ws" -Mi --backfill --config "$conf" --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mi --backfill is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "ignorea present in-closure" "already-covered name"
        has_row "$FIXTURE_OUTPUT" "ignoreb add appended" "backfilled name"
        grep -q '^IgnorePkg = .*ignoreb' "$conf" ||
            fail "the backfill must add the missing declared name: $(cat "$conf")"
        assert_varlib_unchanged
    )
fi

# ─── d. -Ml: log browse, tail and retention over <state>/logs ──────────────
if want d; then
    (
        set -euo pipefail
        ws="$fixture/d/ws"
        state="$fixture/d/state"
        make_workspace "$ws" 1 auto low
        add_package "$ws" loga "$gsa_meta_any" git
        add_package "$ws" logb "$gsa_meta_any" git
        logs="$state/logs"
        mkdir -p "$logs"

        # Fixture-set mtimes make "newest N" DERIVED and deterministic:
        # loga.log is newest, loga.log.3 oldest (rotated siblings share the
        # `loga` stem), logb.log a single-file stem.
        printf 'line one\nTAIL-MARKER-NEW\n' >"$logs/loga.log"
        printf 'rotated 1\n' >"$logs/loga.log.1"
        printf 'rotated 2\n' >"$logs/loga.log.2"
        printf 'rotated 3\n' >"$logs/loga.log.3"
        printf 'b log\n' >"$logs/logb.log"
        printf 'not a log\n' >"$logs/stray.txt"
        touch -d '2020-01-04 00:00' "$logs/loga.log"
        touch -d '2020-01-03 00:00' "$logs/loga.log.1"
        touch -d '2020-01-02 00:00' "$logs/loga.log.2"
        touch -d '2020-01-01 00:00' "$logs/loga.log.3"
        touch -d '2020-01-05 00:00' "$logs/logb.log"

        run_engine "$ws" -Ml --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ml lists logs at rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        for f in loga.log loga.log.1 loga.log.2 loga.log.3 logb.log; do
            has_row "$FIXTURE_OUTPUT" "$logs/$f" "log listing names $f"
        done
        absent_row "$FIXTURE_OUTPUT" "stray.txt" "a non-log file is never listed"
        has_row "$FIXTURE_OUTPUT" "loga log " "stem row for the loga family"
        has_row "$FIXTURE_OUTPUT" "logb log " "stem row for logb"

        # --tail renders the tail of the stem's own log (the recipe id
        # resolves through the ordinary §C.1 layer).
        run_engine "$ws" -Ml --tail loga --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ml --tail is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "loga log " "the tail pass names the log"
        has_row "$FIXTURE_OUTPUT" "TAIL-MARKER-NEW" "the tail carries the log's last lines"
        # ONE ROW PER LINE: the tail exists to be read, and folding it into a
        # single `⏎`-separated row made the verb the tool points at on failure
        # unreadable (2026-11-11 blind-review finding).
        has_row "$FIXTURE_OUTPUT" "loga tail line one" "the tail renders the log line by line"
        has_row "$FIXTURE_OUTPUT" "loga tail TAIL-MARKER-NEW" "the tail renders every line as a row"
        absent_row "$FIXTURE_OUTPUT" "⏎" "the tail never folds lines into one row"

        # A log the listing shows stays tail-able even when its package is
        # not in THIS workspace's topology (the listing is global, the ref
        # layer is per-workspace) — 2026-11-11 blind-review finding.
        printf 'orphan output\n' >"$logs/orphanlog.log"
        run_engine "$ws" -Ml --state-dir "$state"
        has_row "$FIXTURE_OUTPUT" "$logs/orphanlog.log" "a foreign log is listed"
        run_engine "$ws" -Ml --tail orphanlog --state-dir "$state"
        [ "$FIXTURE_RC" -eq 0 ] \
            || fail "-Ml --tail of a listed foreign log is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "orphanlog tail orphan output" "the foreign log tails"

        # --keep N: keep the N NEWEST per stem (mtime order above), prune
        # the rest loudly; a ≤N stem is untouched and says `keep`.
        run_engine "$ws" -Ml --keep 2 --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ml --keep is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        for kept in loga.log loga.log.1 logb.log; do
            has_row "$FIXTURE_OUTPUT" "$logs/$kept keep log-retention keep=2" "kept log $kept"
            [ -f "$logs/$kept" ] || fail "the retention prune must keep $kept"
        done
        for pruned in loga.log.2 loga.log.3; do
            has_row "$FIXTURE_OUTPUT" "$logs/$pruned pruned log-retention keep=2" "pruned log $pruned"
            [ ! -f "$logs/$pruned" ] || fail "the retention prune must delete $pruned"
        done
        assert_varlib_unchanged
    )
fi

# ─── e. -Mm: mirrors dedupe and its confirmation model ─────────────────────
if want e; then
    (
        set -euo pipefail
        ws="$fixture/e/ws"
        state="$fixture/e/state"
        make_workspace "$ws" 1 auto low

        # Group 1 (one effective git URL): mfirst's local clone is MISSING
        # (it still ranks above a populated non-git dir, so it is the
        # canonical and the twin's link is dangling until a build fills it),
        # msecond is a populated non-Git directory (skip, never replaced),
        # mthird is missing and becomes the link.
        for id in mfirst msecond mthird; do
            add_package "$ws" "$id" 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("git+https://example.invalid/mirror.git")' git
        done
        mkdir -p "$ws/packages/msecond/mirror"
        printf 'payload\n' >"$ws/packages/msecond/mirror/keepme"

        # Group 2: two real git clones of one URL (git under the
        # GIT_CONFIG_COUNT=0 hardening; the first path wins canonical).
        for id in gfirst gsecond; do
            add_package "$ws" "$id" 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("git+https://example.invalid/clone.git")' git
            mkdir -p "$ws/packages/$id/clone"
            GIT_CONFIG_COUNT=0 git -C "$ws/packages/$id/clone" init -q 2>/dev/null
            GIT_CONFIG_COUNT=0 git -C "$ws/packages/$id/clone" remote add origin \
                git+https://example.invalid/clone.git
        done

        if [ "$(id -u)" = 0 ]; then
            # As root the verb refuses (gsa-recipe docs/source-sharing.md) — the
            # refusal IS the assertion here.
            run_engine "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 3 ] || fail "as root -Mm must refuse (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "must run as the build user" >/dev/null ||
                fail "the root refusal must say why: $FIXTURE_OUTPUT"
            echo "skip: -Mm apply model (fixture runs as root; the engine's refusal was asserted)"
        else
            # --dry-run: the plan renders, rc 0, nothing is touched.
            run_engine_user "$ws" -Mm --dry-run --state-dir "$state"
            [ "$FIXTURE_RC" = 0 ] || fail "-Mm --dry-run is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
            has_row "$FIXTURE_OUTPUT" "link planned -> ../mfirst/mirror" "planned dangling link"
            has_row "$FIXTURE_OUTPUT" "skip populated-non-git msecond" "populated non-git skip row"
            has_row "$FIXTURE_OUTPUT" "skip populated-non-git gsecond" "second clone is never replaced"
            has_row "$FIXTURE_OUTPUT" "canonical mirror git+https://example.invalid/mirror.git" "canonical row"
            [ ! -e "$ws/packages/mthird/mirror" ] || fail "--dry-run must not create the link"
            [ -f "$ws/packages/msecond/mirror/keepme" ] || fail "--dry-run must not touch the populated dir"

            # Without --noconfirm the plan prints and the run STOPS rc 3
            # (the engine never prompts, §K.3) — nothing applied.
            run_engine_user "$ws" -Mm --state-dir "$state"
            [ "$FIXTURE_RC" = 3 ] || fail "-Mm without --noconfirm must stop rc 3, got $FIXTURE_RC: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "confirmation-required" >/dev/null ||
                fail "the stop must name confirmation-required: $FIXTURE_OUTPUT"
            has_row "$FIXTURE_OUTPUT" "link planned -> ../mfirst/mirror" "the plan is printed"
            [ ! -e "$ws/packages/mthird/mirror" ] || fail "the unconfirmed run must apply nothing"
            [ -f "$ws/packages/msecond/mirror/keepme" ] || fail "the unconfirmed run must apply nothing"

            # --noconfirm applies: the link lands (dangling at its missing
            # canonical), the populated non-git dir survives untouched.
            run_engine_user "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 0 ] || fail "-Mm --noconfirm is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
            has_row "$FIXTURE_OUTPUT" "link applied -> ../mfirst/mirror" "applied link row"
            [ -L "$ws/packages/mthird/mirror" ] || fail "the twin must become a symlink"
            [ "$(readlink "$ws/packages/mthird/mirror")" = "../mfirst/mirror" ] ||
                fail "the link target is the relative canonical path, got $(readlink "$ws/packages/mthird/mirror")"
            [ ! -e "$ws/packages/mthird/mirror" ] || fail "the link must dangle until the canonical is built"
            [ -f "$ws/packages/msecond/mirror/keepme" ] ||
                fail "a populated non-git dir is never replaced (gsa-recipe docs/source-sharing.md)"
            [ -d "$ws/packages/gsecond/clone" ] && [ ! -L "$ws/packages/gsecond/clone" ] ||
                fail "the second clone is skipped, never linked over"
        fi
        assert_varlib_unchanged
    )
fi

# ─── f. -Ms/-Mw: named sets and world over config/sets vs the kv store ─────
if want f; then
    (
        set -euo pipefail
        ws="$fixture/f/ws"
        state="$fixture/f/state"
        make_workspace "$ws" 1 auto low
        add_package "$ws" seta "$gsa_meta_any" git
        add_package "$ws" setb "$gsa_meta_any" git
        add_package "$ws" setc "$gsa_meta_any" git

        # The committed source (read-only for every -M verb).
        mkdir -p "$ws/config/sets"
        printf '# fixture team\nseta\nsetb\n' >"$ws/config/sets/toolchain"
        config_sha() { sha256sum "$ws/config/sets/toolchain" | awk '{print $1}'; }
        config_before=$(config_sha)

        # Drift is REPORTED, never auto-fixed (§B.7).
        run_engine "$ws" -Ms --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ms lists sets at rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "toolchain user 0 member(s)" "empty kv side"
        has_row "$FIXTURE_OUTPUT" "toolchain drift only-in-config seta" "config-only member"
        has_row "$FIXTURE_OUTPUT" "toolchain drift only-in-config setb" "config-only member"
        has_row "$FIXTURE_OUTPUT" "stale computed " "computed sets are listed"
        [ "$(config_sha)" = "$config_before" ] || fail "a listing must never rewrite config/sets"
        # A FRESH build is not stale. The index row stores the canonical
        # `0:1.0.0-1` while the recipe says `1.0.0-1`; a raw string compare
        # called every built recipe stale while `-Qu` (the same question)
        # stayed silent (2026-11-11 blind-review finding).
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" seta
        [ "$FIXTURE_RC" = 0 ] || fail "f: the stale-set seed build is rc 0: $FIXTURE_OUTPUT"
        run_engine "$ws" -Ms @stale --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "f: -Ms @stale is rc 0: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "stale computed 0 member(s)" "a fresh build is not stale"
        if printf '%s\n' "$FIXTURE_OUTPUT" | grep -q '^stale member seta'; then
            fail "f: a freshly built recipe must not be listed stale: $FIXTURE_OUTPUT"
        fi

        # --add/--remove edit the kv side ONLY; the rows name the edit.
        run_engine "$ws" -Ms --add toolchain setc --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ms --add is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "toolchain added setc" "add row names the edit"
        run_engine "$ws" -Ms toolchain --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ms <name> is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "toolchain user 1 member(s)" "kv-side member count"
        has_row "$FIXTURE_OUTPUT" "toolchain member setc" "kv-side member row"
        has_row "$FIXTURE_OUTPUT" "toolchain drift only-in-state setc" "state-only member"
        [ "$(config_sha)" = "$config_before" ] || fail "an edit must never rewrite config/sets"

        # I5: `@name` resolves over kv user-sets ∪ config/sets/ — a
        # selection sees BOTH halves of the set (the `-Ms` kv write side was
        # invisible to `@name` before). The state root rides GSA_STATE_DIR:
        # `--state-dir` is a deferred spelling on a listing verb (§B.8).
        GSA_STATE_DIR="$state" run_engine "$ws" -Sl @toolchain
        [ "$FIXTURE_RC" = 0 ] || fail "-Sl @toolchain is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        for member in seta setb setc; do
            printf '%s\n' "$FIXTURE_OUTPUT" | grep -Eq "^[[:space:]]*[0-9]+\. $member\$" ||
                fail "@toolchain must resolve $member (I5: kv ∪ config/sets): $FIXTURE_OUTPUT"
        done
        run_engine "$ws" -Ms --remove toolchain setc --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Ms --remove is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "toolchain removed setc" "remove row names the edit"

        # A computed set is listed but never editable (§B.7).
        run_engine "$ws" -Ms @stale --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "listing @stale is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "stale computed " "computed listing"
        run_engine "$ws" -Ms --add @stale seta --state-dir "$state"
        # An edit aimed at a computed set is a USAGE error (§G.1 — the
        # adapter gates the name before any kv work).
        [ "$FIXTURE_RC" = 2 ] ||
            fail "a computed-set edit is usage (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "computed set" >/dev/null ||
            fail "the refusal must name the computed set: $FIXTURE_OUTPUT"
        [ "$(config_sha)" = "$config_before" ] || fail "a refused edit must never rewrite config/sets"

        # The --add/--remove alternative fence is usage (rc 2).
        run_engine "$ws" -Ms --add --remove seta --state-dir "$state"
        [ "$FIXTURE_RC" = 2 ] || fail "--add with --remove is a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # World: the explicitly wanted set lives in the kv store only.
        run_engine "$ws" -Mw --add seta --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mw --add is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "world added seta" "world add row names the edit"
        run_engine "$ws" -Mw --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mw lists at rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "world user 1 member(s)" "world member count"
        has_row "$FIXTURE_OUTPUT" "world member seta" "world member row"
        has_row "$FIXTURE_OUTPUT" "world drift only-in-state seta" "world drift row"
        run_engine "$ws" -Mw --remove seta --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mw --remove is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "world removed seta" "world remove row names the edit"
        [ "$(config_sha)" = "$config_before" ] ||
            fail "config/sets must stay byte-identical across the whole -Ms/-Mw pass"
        assert_varlib_unchanged
    )
fi

# ─── g. -Mh: run history listing, byte-identical --show, retention prune ───
if want g; then
    (
        set -euo pipefail
        ws="$fixture/g/ws"
        state="$fixture/g/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" histone "$gsa_meta_any" git
        add_package "$ws" histtwo "$gsa_meta_any" git

        # Two real recorded runs (stub -B builds), their emitted blocks.
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" histone
        [ "$FIXTURE_RC" = 0 ] || fail "history run 1 is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        printf '%s\n' "$FIXTURE_OUTPUT" |
            sed -n '/^--- run record begin ---$/,/^--- run record end ---$/p' >"$fixture/g/emitted1"
        [ -s "$fixture/g/emitted1" ] || fail "run 1 emitted no machine block: $FIXTURE_OUTPUT"
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" histtwo
        [ "$FIXTURE_RC" = 0 ] || fail "history run 2 is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        printf '%s\n' "$FIXTURE_OUTPUT" |
            sed -n '/^--- run record begin ---$/,/^--- run record end ---$/p' >"$fixture/g/emitted2"
        [ -s "$fixture/g/emitted2" ] || fail "run 2 emitted no machine block: $FIXTURE_OUTPUT"

        # The listing shows both runs with their continuations. Both runs
        # succeeded completely, so `remaining:` is empty and the continuation
        # carries no `command:` (§H.2: nothing to replay) — the row renders
        # the empty command as `-`.
        run_engine "$ws" -Mh --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh lists at rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT")
        [ "$(printf '%s\n' "$rows" | wc -l)" = 2 ] || fail "-Mh must list 2 recorded runs: $rows"
        printf '%s\n' "$rows" | awk '$1 == "1" && $3 == "0" && $4 == "0" && $5 == "-" { found = 1 } END { exit !found }' ||
            fail "run 1's list row carries rc/remaining and the empty-command dash: $rows"
        printf '%s\n' "$rows" | awk '$1 == "2" && $3 == "0" && $4 == "0" && $5 == "-" { found = 1 } END { exit !found }' ||
            fail "run 2's list row carries rc/remaining and the empty-command dash: $rows"
        # §H.2's record truth, read through the listing: both recorded runs
        # answer WHEN (epoch seconds; `-` only for a record without a stamp).
        printf '%s\n' "$rows" | awk '$1 == "1" || $1 == "2"' |
            grep -Eq 'started=[0-9]+$' ||
            fail "a recorded run's list row must carry started=<epoch>: $rows"

        # --show re-renders one stored record BYTE-IDENTICAL to the block
        # its run emitted (§H.1: persistence is storage of the structure).
        run_engine "$ws" -Mh --show 1 --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh --show is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/g/show1"
        diff -u "$fixture/g/emitted1" "$fixture/g/show1" >/dev/null ||
            fail "--show 1 is not byte-identical to run 1's emitted block:
$(diff -u "$fixture/g/emitted1" "$fixture/g/show1" || true)"
        run_engine "$ws" -Mh --show 2 --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh --show 2 is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/g/show2"
        diff -u "$fixture/g/emitted2" "$fixture/g/show2" >/dev/null ||
            fail "--show 2 is not byte-identical to run 2's emitted block:
$(diff -u "$fixture/g/emitted2" "$fixture/g/show2" || true)"

        # ── the store names the grammar it was written in (R2-vera-11) ───
        # A stored row must carry the SAME format marker its live block
        # printed, or after a format bump a stored line and a damaged one are
        # indistinguishable and a re-render is a guess. The expected number is
        # DERIVED from the block the run itself emitted, never pinned.
        hist="$state/runs/history.jsonl"
        block_format=$(sed -n 's/^format: //p' "$fixture/g/emitted1")
        [ -n "$block_format" ] || fail "run 1's emitted block names no format: $(cat "$fixture/g/emitted1")"
        /usr/bin/sudo -n grep -F "\"format\":$block_format" "$hist" >/dev/null ||
            fail "a stored run row must name its record format ($block_format): $(/usr/bin/sudo -n head -n 1 "$hist" | cut -c1-120)"
        stored_rows=$(/usr/bin/sudo -n wc -l <"$hist")
        marked_rows=$(/usr/bin/sudo -n grep -cF "\"format\":$block_format" "$hist")
        [ "$marked_rows" = "$stored_rows" ] ||
            fail "every stored row names the format ($marked_rows of $stored_rows)"

        # A row written in a grammar this build does not render is NAMED by
        # the tolerant listing and never reinterpreted: an unreadable row is
        # not an absent one (rule 71), so --show and --prune refuse rather
        # than renumber over it.
        /usr/bin/sudo -n cp "$hist" "$fixture/g/hist.saved"
        foreign_line=$(/usr/bin/sudo -n head -n 1 "$hist" |
            sed "s/\"format\":$block_format/\"format\":$((block_format + 1))/")
        case $foreign_line in
        *"\"format\":$((block_format + 1))"*) ;;
        *) fail "the foreign-format seed did not take (wire shape drift?): $(printf '%s' "$foreign_line" | cut -c1-120)" ;;
        esac
        printf '%s\n' "$foreign_line" | /usr/bin/sudo -n tee -a "$hist" >/dev/null
        run_engine "$ws" -Mh --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] ||
            fail "-Mh over a foreign-format row is a report, rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -F "corrupt-row runs" <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "-Mh must name the foreign-format row: $FIXTURE_OUTPUT"
        grep -F "record format $((block_format + 1))" <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "the report must name the grammar it found: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mh --show 1 --state-dir "$state"
        [ "$FIXTURE_RC" != 0 ] ||
            fail "--show over a foreign-format row must refuse (ids shift): $FIXTURE_OUTPUT"
        grep -F 'run history is unreadable' <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "--show must name the damage: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mh --prune --state-dir "$state"
        [ "$FIXTURE_RC" != 0 ] ||
            fail "--prune must never drop rows it cannot read: $FIXTURE_OUTPUT"
        /usr/bin/sudo -n cp "$fixture/g/hist.saved" "$hist"

        # ── a run with no history row: in-progress, then died (§J.1) ─────
        # The history alone cannot answer "was a run in flight when I lost
        # the terminal?": the run's own stamps in runs/<id>/ are the answer
        # (blind-review finding, 2026-11-11). Synthesized here so the state
        # is exact — a real kill would race the battery.
        live_state="$fixture/g/state-live"
        /usr/bin/sudo -n mkdir -p "$live_state/runs/77-7"
        ( exec -a gsa sleep 30 ) &
        livepid=$!
        printf 'pid=%s epoch=1700000000\n' "$livepid" |
            /usr/bin/sudo -n tee "$live_state/runs/77-7/run.open" >/dev/null
        printf 'pid=%s epoch=1700000000 log-offset=0\n' "$livepid" |
            /usr/bin/sudo -n tee "$live_state/runs/77-7/histone.started" >/dev/null
        printf '77-7\n' | /usr/bin/sudo -n tee "$live_state/runs/current" >/dev/null
        run_engine "$ws" -Mh --state-dir "$live_state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh over a live run is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "77-7 in-progress epoch=1700000000 lanes=1 settled=0 markers=runs/77-7" \
            "a live run is listed as in-progress, not 'no recorded runs'"
        command kill "$livepid" 2>/dev/null || true
        wait "$livepid" 2>/dev/null || true
        run_engine "$ws" -Mh --state-dir "$live_state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh after the kill is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "77-7 died epoch=1700000000 lanes=1 settled=0 markers=runs/77-7" \
            "a killed run is listed as died"
        # A closed run is a recorded one: the stamp removes it from the list.
        printf 'epoch=1700000100\n' |
            /usr/bin/sudo -n tee "$live_state/runs/77-7/run.closed" >/dev/null
        run_engine "$ws" -Mh --state-dir "$live_state"
        case $FIXTURE_OUTPUT in
        *77-7*) fail "a closed run must not be listed as unfinished: $FIXTURE_OUTPUT" ;;
        esac
        /usr/bin/sudo -n rm -f "$live_state/runs/77-7/run.closed"
        # --prune retires the died run's markers (its bounded retention).
        run_engine "$ws" -Mh --prune --state-dir "$live_state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh --prune over a died run is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "77-7 pruned died-run markers" "prune retires the died run"
        [ ! -e "$live_state/runs/77-7" ] ||
            fail "-Mh --prune must remove a died run's directory"

        # ── state override (§J.3): flag beats env; env alone relocates ──
        # The relocation is proven by WHICH store the read answers from, not
        # by a directory a read creates: since I1-ivy-2 a report verb never
        # writes the state root (§B.10 read-only), so seeding the env root
        # with the recorded history is what discriminates the two roots.
        export GSA_STATE_DIR="$fixture/g/env-state"
        /usr/bin/sudo -n mkdir -p "$fixture/g/env-state/runs"
        /usr/bin/sudo -n cp "$state/runs/history.jsonl" "$fixture/g/env-state/runs/history.jsonl"
        run_engine "$ws" -Mh --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "the flag-override read is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mh
        [ "$FIXTURE_RC" = 0 ] || fail "the env-override read is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        # Both roots hold the same two recorded runs, so the relocation shows
        # where else: point the env root at ONE run and the listing must shrink.
        /usr/bin/sudo -n sh -c "head -n 1 \"$state/runs/history.jsonl\" >\"$fixture/g/env-state/runs/history.jsonl\""
        run_engine "$ws" -Mh
        [ "$FIXTURE_RC" = 0 ] || fail "the env-override read is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ "$(printf '%s\n' "$FIXTURE_OUTPUT" | wc -l)" = 1 ] ||
            fail "GSA_STATE_DIR must relocate the state root (§J.3): the listing read $state instead of the env root: $FIXTURE_OUTPUT"
        unset GSA_STATE_DIR
        assert_varlib_unchanged

        # ── retention (--prune) over a seeded history ────────────────────
        # Seed from the engine's own wire line so the store shape can never
        # drift from the fixture's writer: run 1's record is finished
        # (remaining []), copied + rewritten as the finished bulk and as the
        # UNFINISHED records (remaining non-empty) that retention must keep
        # as resume pointers.
        hist="$state/runs/history.jsonl"
        base=$(head -n 1 "$hist")
        case $base in
        *'"remaining":[]'*) ;;
        *) fail "the seeding record must carry an empty remaining list: $base" ;;
        esac
        unfinished_line=$(printf '%s\n' "$base" |
            sed 's/"remaining":\[\]/"remaining":["histone"]/')
        [ "$unfinished_line" != "$base" ] ||
            fail "the unfinished seed did not take (wire shape drift?): $base"
        seed_finished=55
        seed_unfinished=2
        # The engine's state root is ROOT-owned under the W5 privilege model
        # (run_engine's supervisor is real sudo), so the fixture's history
        # seeds escalate through the ABSOLUTE /usr/bin/sudo — the PATH stub
        # never sees fixture-side writes.
        for _ in $(seq 1 "$seed_finished"); do
            printf '%s\n' "$base" | /usr/bin/sudo -n tee -a "$hist" >/dev/null
        done
        for _ in $(seq 1 "$seed_unfinished"); do
            printf '%s\n' "$unfinished_line" | /usr/bin/sudo -n tee -a "$hist" >/dev/null
        done

        # Derived retention math (history.rs: newest RUN_HISTORY_KEEP=50
        # finished records survive, plus ONE resume pointer per
        # selection-source — both unfinished seeds carry the same selection,
        # so the newest is kept and the older is superseded).
        finished=$((2 + seed_finished))
        keep_budget=50
        pruned=$((finished - keep_budget))
        kept=$((keep_budget + 1))
        total=$((finished + seed_unfinished))

        run_engine "$ws" -Mh --prune --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh --prune is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        for id in $(seq 1 "$pruned"); do
            has_row "$FIXTURE_OUTPUT" "$id pruned retention keep=50 remaining-0" "pruned record $id"
        done
        for id in $(seq $((pruned + 1)) "$finished"); do
            has_row "$FIXTURE_OUTPUT" "$id keep retention newest" "kept record $id"
        done
        has_row "$FIXTURE_OUTPUT" "$((finished + 1)) pruned superseded-resume-pointer remaining-1" \
            "the older resume pointer for the same selection is superseded"
        has_row "$FIXTURE_OUTPUT" "$total keep resume-pointer remaining-unfinished" \
            "the newest resume pointer for the selection survives"
        lines=$(wc -l <"$hist")
        [ "$lines" = "$kept" ] ||
            fail "the compaction must rewrite history.jsonl to $kept records, got $lines"
        run_engine "$ws" -Mh --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mh after prune is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ "$(printf '%s\n' "$FIXTURE_OUTPUT" | wc -l)" = "$kept" ] ||
            fail "the listing must show the $kept surviving records: $FIXTURE_OUTPUT"
    )
fi

# ─── h. prune strengths + pruning safety + run-in-flight + pins + rc ───────
if want h; then
    (
        set -euo pipefail
        ws="$fixture/h/ws"
        state="$fixture/h/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" pralpha 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("git+https://example.invalid/hsrc.git")' git
        add_package "$ws" prbeta 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("https://example.invalid/bsrc.tar.gz")' git
        add_package "$ws" prgamma 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("git+https://example.invalid/gsrc.git")' git
        # Strength-3's download-extension set (the root .gitignore's
        # `*.<ext>` patterns, prune.rs download_patterns).
        printf '*.tar.gz\n' >"$ws/.gitignore"

        # One real build run: archives beside the recipes, index rows, and
        # the format: 2 record whose continuation the pin asserts.
        run_engine "$ws" -B --no-prefetch --state-dir "$state" pralpha prbeta prgamma
        [ "$FIXTURE_RC" = 0 ] || fail "the seeding build is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "the build run must emit a strict format: 2 block: $FIXTURE_OUTPUT"

        # Continuation hygiene (H3, argv-scoped §H.2/§L.1): the seeding
        # build carried no -M spelling or sub-flag, so the not-mirrored line
        # lists nothing. The build succeeded completely, so there is nothing
        # to replay and the continuation OMITS `command:` (§H.2).
        nm=$(rr2_continuation not-mirrored <<<"$FIXTURE_OUTPUT")
        if grep -q '^command: ' < <(rr2_continuation <<<"$FIXTURE_OUTPUT"); then
            fail "a fully successful run must omit the continuation command (§H.2): $(rr2_continuation <<<"$FIXTURE_OUTPUT")"
        fi
        for token in -Ma -Mc -Mcc -Mccc -Md -Mi -Ml -Mm -Ms -Mw -Mh \
            --fix --prune --backfill --tail --keep --show --add --remove --noconfirm; do
            case " $nm " in
            *" $token "*) fail "continuation not-mirrored must not list $token (the run carried none), got: $nm" ;;
            esac
        done
        [ "$nm" = "-" ] ||
            fail "the seeding build mirrors everything it carried (H3), not-mirrored: $nm"

        # The stored record the pruning guard consults: the newest run
        # record's `remaining:` names pralpha, so pralpha's files earn
        # `keep referenced-by-run` and survive EVERY strength (protect.rs).
        hist="$state/runs/history.jsonl"
        base=$(head -n 1 "$hist")
        case $base in
        *'"remaining":[]'*) ;;
        *) fail "the seeding record must carry an empty remaining list: $base" ;;
        esac
        protected_line=$(printf '%s\n' "$base" |
            sed 's/"remaining":\[\]/"remaining":["pralpha"]/')
        [ "$protected_line" != "$base" ] ||
            fail "the protected seed did not take (wire shape drift?): $base"
        # Root-owned state root (W5): the seed escalates through the ABSOLUTE
        # /usr/bin/sudo, like every fixture-side write into engine state.
        printf '%s\n' "$protected_line" | /usr/bin/sudo -n tee -a "$hist" >/dev/null

        # Synthetic makepkg state beside the recipes (§J.2).
        for id in pralpha prbeta prgamma; do
            for tree in src pkg build; do
                mkdir -p "$ws/packages/$id/$tree"
                printf 'tree\n' >"$ws/packages/$id/$tree/file"
            done
        done
        mkdir -p "$ws/packages/pralpha/hsrc" # VCS source clone (pulled)
        printf 'clone\n' >"$ws/packages/pralpha/hsrc/README"
        printf 'download\n' >"$ws/packages/prbeta/bsrc.tar.gz" # URL download
        printf 'sig\n' >"$ws/packages/prbeta/bsrc.tar.gz.sig" # its companion
        mkdir -p "$ws/packages/prgamma/gsrc"
        printf 'clone\n' >"$ws/packages/prgamma/gsrc/README"
        printf 'vcs\n' >"$ws/packages/prgamma/prgamma-1.0.0-1-any.pkg.tar.zst.gsa-vcs-revisions"
        # A symlinked archive whose target lives OUTSIDE the workspace: it
        # must survive, and following it must never delete the target.
        outside="$fixture/h/outside.txt"
        printf 'outside\n' >"$outside"
        ln -s "$outside" "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst"

        # ── run-in-flight gate (§K.3): a mutating verb refuses rc 3 ──────
        # Root-owned state root (W5): the lock file the engine probes is
        # created as root; the fixture holder opens it READ-ONLY — flock(2)
        # locks the open file description regardless of access mode — so the
        # holder stays an ordinary fixture child.
        /usr/bin/sudo -n mkdir -p "$state/locks"
        /usr/bin/sudo -n touch "$state/locks/run.lock"
        ready="$fixture/h/lock.ready"
        # flock(1) in fd mode: the subshell holds the flock through fd 9 and
        # execs `sleep`, so the background pid IS the lock holder and
        # killing it releases the lock (a forked `flock … sleep` child would
        # outlive its killer and keep the lock fd).
        (
            exec 9<"$state/locks/run.lock"
            flock -x 9
            : >"$ready"
            exec sleep 30
        ) &
        holder=$!
        for _ in $(seq 1 100); do
            [ -f "$ready" ] && break
            sleep 0.05
        done
        [ -f "$ready" ] || fail "the flock holder never took the run lock"
        run_engine "$ws" -Mc --state-dir "$state" prbeta
        [ "$FIXTURE_RC" = 3 ] || fail "a mutating verb under a held run lock is rc 3 (§K.3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "run-in-flight" >/dev/null ||
            fail "the refusal must name run-in-flight: $FIXTURE_OUTPUT"
        [ -f "$ws/../.rr2-build/pkgs/prbeta-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "a refused prune must delete nothing"
        [ -f "$ws/packages/prbeta/src/file" ] ||
            fail "a refused prune must delete no trees"
        kill "$holder" 2>/dev/null || true
        wait "$holder" 2>/dev/null || true

        # ── rc classes by exact code (§G.1) ──────────────────────────────
        run_engine "$ws" -M --state-dir "$state"
        [ "$FIXTURE_RC" = 2 ] || fail "bare -M is a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mc --state-dir "$state"
        [ "$FIXTURE_RC" = 2 ] || fail "-Mc without a selection is a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # ── strength 1 (-Mc): the selection's trees + archives only ──────
        run_engine "$ws" -Mc --state-dir "$state" pralpha prbeta
        [ "$FIXTURE_RC" = 0 ] || fail "-Mc is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        # The referenced recipe keeps everything, its archive named.
        has_row "$FIXTURE_OUTPUT" "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst keep referenced-by-run" "referenced archive kept"
        for tree in src pkg build; do
            has_row "$FIXTURE_OUTPUT" "$ws/packages/pralpha/$tree keep referenced-by-run" "referenced tree $tree kept"
            [ -d "$ws/packages/pralpha/$tree" ] || fail "referenced pralpha/$tree must survive strength 1"
        done
        [ -f "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the run-referenced archive must survive strength 1"
        # The unreferenced selection member is pruned, its symlink kept.
        for tree in src pkg build; do
            has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/$tree pruned staging" "pruned tree $tree"
            [ ! -e "$ws/packages/prbeta/$tree" ] || fail "prbeta/$tree must be pruned"
        done
        has_row "$FIXTURE_OUTPUT" "$ws/../.rr2-build/pkgs/prbeta-1.0.0-1-any.pkg.tar.zst pruned archive" "pruned archive"
        [ ! -f "$ws/../.rr2-build/pkgs/prbeta-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the unreferenced archive must be pruned"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst keep symlink" "symlink preserved"
        [ -L "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the symlinked archive must never be deleted"
        [ -f "$outside" ] || fail "pruning must never follow a symlink (outside target deleted)"
        # Strength 1 prunes ONLY the selection.
        absent_row "$FIXTURE_OUTPUT" "prgamma" "strength 1 must not touch an unselected recipe"
        [ -f "$ws/../.rr2-build/pkgs/prgamma-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "an unselected recipe's archive must survive strength 1"

        # ── a live process inside a tree keeps it ────────────────────────
        # The build cache can be shared by another STATE ROOT's run, and the
        # run lock is per state root: a `-Mccc` from a second root deleted
        # another run's in-flight staging (blind-review 2026-11-11,
        # data-center-ops). A live process with its cwd inside the tree is
        # the ownership proof that survives the state-root boundary.
        add_package "$ws" prdelta 'pkgver=1.0.0
pkgrel=1
arch=(any)'
        mkdir -p "$ws/packages/prdelta/build"
        printf 'in-flight\n' >"$ws/packages/prdelta/build/file"
        (
            cd "$ws/packages/prdelta/build" || exit 1
            exec sleep 30
        ) &
        live=$!
        for _ in $(seq 1 100); do
            [ "$(readlink "/proc/$live/cwd" 2>/dev/null || true)" = "$ws/packages/prdelta/build" ] && break
            sleep 0.05
        done
        run_engine "$ws" -Mc --state-dir "$state" prdelta
        [ "$FIXTURE_RC" = 0 ] || fail "the in-use prune plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "$ws/packages/prdelta/build keep in-use pid" >/dev/null ||
            fail "a tree a live process works in must be kept, not pruned: $FIXTURE_OUTPUT"
        [ -d "$ws/packages/prdelta/build" ] ||
            fail "the in-use staging tree was deleted while a process worked in it"
        kill "$live" 2>/dev/null || true
        wait "$live" 2>/dev/null || true
        run_engine "$ws" -Mc --state-dir "$state" prdelta
        [ "$FIXTURE_RC" = 0 ] || fail "the idle prune plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ ! -e "$ws/packages/prdelta/build" ] ||
            fail "without a live process the staging tree is pruned"

        # ── strength 2 (-Mcc): every archive in the workspace ────────────
        # Consent is the DESTROYED SET, not the strength number (§B.7): -Mcc
        # deletes archives exactly like -Mccc, so it prints its plan and
        # stops rc 3 without --noconfirm, and the refusal is paste-safe.
        run_engine "$ws" -Mcc --state-dir "$state"
        [ "$FIXTURE_RC" = 3 ] || fail "-Mcc without --noconfirm stops rc 3, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "confirmation-required" >/dev/null ||
            fail "the -Mcc stop must name confirmation-required: $FIXTURE_OUTPUT"
        # Paste-safe means the SAME state root: a replay that dropped
        # --state-dir would prune the default root instead (blind review).
        vgrep "$FIXTURE_OUTPUT" -F "gsa -Mcc --state-dir $state --noconfirm" >/dev/null ||
            fail "the -Mcc stop must carry the paste-safe command with its state root: $FIXTURE_OUTPUT"
        [ -f "$ws/../.rr2-build/pkgs/prgamma-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the unconfirmed strength-2 run deleted an archive"
        run_engine "$ws" -Mcc --noconfirm --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mcc --noconfirm is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst keep referenced-by-run" "referenced archive kept at strength 2"
        [ -f "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the run-referenced archive must survive strength 2"
        has_row "$FIXTURE_OUTPUT" "$ws/../.rr2-build/pkgs/prgamma-1.0.0-1-any.pkg.tar.zst pruned archive" "workspace-wide archive sweep"
        [ ! -f "$ws/../.rr2-build/pkgs/prgamma-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "strength 2 sweeps every unreferenced archive"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prgamma/prgamma-1.0.0-1-any.pkg.tar.zst.gsa-vcs-revisions pruned vcs-sidecar" "vcs sidecar sweep"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst keep symlink" "symlink preserved at strength 2"
        [ -L "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the symlinked archive must survive strength 2"
        [ -f "$outside" ] || fail "strength 2 must never follow the symlink"

        # ── strength 3 (-Mccc): confirmation model + pulled sources ──────
        run_engine "$ws" -Mccc --state-dir "$state"
        [ "$FIXTURE_RC" = 3 ] || fail "-Mccc without --noconfirm stops rc 3, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "confirmation-required" >/dev/null ||
            fail "the stop must name confirmation-required: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "gsa -Mccc --state-dir $state --noconfirm" >/dev/null ||
            fail "the -Mccc stop must carry the paste-safe command with its state root: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/bsrc.tar.gz prune source-download" "the plan lists the pulled download"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prgamma/gsrc prune source-clone" "the plan lists the source clone"
        # Nothing is deleted by the unconfirmed run.
        [ -f "$ws/packages/prbeta/bsrc.tar.gz" ] && [ -f "$ws/packages/prbeta/bsrc.tar.gz.sig" ] ||
            fail "the unconfirmed strength-3 run must delete no sources"
        [ -d "$ws/packages/prgamma/gsrc" ] || fail "the unconfirmed strength-3 run must delete no clones"
        [ -d "$ws/packages/prgamma/src" ] || fail "the unconfirmed strength-3 run must delete no trees"

        run_engine "$ws" -Mccc --noconfirm --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "-Mccc --noconfirm is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/bsrc.tar.gz pruned source-download" "download pruned"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/prbeta/bsrc.tar.gz.sig pruned source-companion" "companion pruned"
        [ ! -e "$ws/packages/prbeta/bsrc.tar.gz" ] && [ ! -e "$ws/packages/prbeta/bsrc.tar.gz.sig" ] ||
            fail "strength 3 must remove the pulled download and its companion"
        for tree in src pkg build; do
            [ ! -e "$ws/packages/prgamma/$tree" ] || fail "strength 3 must remove prgamma/$tree"
        done
        # The pulled source clone is a directory target: strength 3 removes
        # it recursively and the row agrees with the filesystem.
        clone_row=$(vgrep "$FIXTURE_OUTPUT" -F "$ws/packages/prgamma/gsrc " || true)
        case $clone_row in
        *" pruned source-clone"*)
            [ ! -e "$ws/packages/prgamma/gsrc" ] ||
                fail "a pruned source clone must be gone: $clone_row"
            ;;
        *)
            fail "strength 3 must prune the source clone with a coherent row: '$clone_row'"
            ;;
        esac
        # The referenced recipe keeps everything — including its pulled
        # sources — and the symlink/outside target still survive.
        has_row "$FIXTURE_OUTPUT" "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst keep referenced-by-run" "referenced archive kept at strength 3"
        has_row "$FIXTURE_OUTPUT" "$ws/packages/pralpha/hsrc keep referenced-by-run" "referenced clone kept at strength 3"
        [ -f "$ws/../.rr2-build/pkgs/pralpha-1.0.0-1-any.pkg.tar.zst" ] &&
            [ -d "$ws/packages/pralpha/hsrc" ] ||
            fail "a run-referenced recipe keeps its files at every strength (protect.rs)"
        [ -L "$ws/packages/prbeta/prbeta-link-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "the symlinked archive must survive every strength"
        [ -f "$outside" ] || fail "strength 3 must never follow the symlink"

        # ── an INTERACTIVE operator consents once (owner decision 2026-11-11)
        # The destroyed-set gate asks on a terminal instead of only printing
        # the refusal: `y` applies the same plan without --noconfirm, `n` is
        # NO and deletes nothing. A PTY is the only way to be interactive
        # (`prompt::interactive` needs stdin AND stderr to be terminals).
        mcc_pty() { # INPUT OUTFILE — run `-Mcc` under a PTY; sets MCC_PTY_RC
            local input=$1 outfile=$2
            local -a pty_argv=()
            rr2_engine_argv sudo "$ws" pty_argv -Mcc --state-dir "$state"
            local runner="$fixture/.mcc-pty.sh"
            {
                printf '#!/bin/bash\ncd %q || exit 127\nunset CI\nexec' "$ws"
                printf ' %q' "${pty_argv[@]}"
                printf '\n'
            } >"$runner"
            set +e
            printf '%b' "$input" |
                timeout 60 env TERM=dumb script -qec "/bin/bash $(printf %q "$runner")" /dev/null \
                    >"$outfile" 2>&1
            MCC_PTY_RC=$?
            set -e
        }
        : >"$ws/packages/prgamma/prgamma-pty-yes-1.0.0-1-any.pkg.tar.zst"
        mcc_pty 'y\n' "$fixture/h/pty-yes.out"
        [ "$MCC_PTY_RC" = 0 ] ||
            fail "interactive y is consent, got rc=$MCC_PTY_RC: $(cat "$fixture/h/pty-yes.out")"
        [ ! -e "$ws/packages/prgamma/prgamma-pty-yes-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "interactive y must apply the prune: $(cat "$fixture/h/pty-yes.out")"
        # A captured PLAN is not a consentable plan (contract §B.7): with
        # stdout redirected the gate must refuse with the paste-safe command
        # rather than block on a question about a plan that went into a file.
        : >"$ws/packages/prgamma/prgamma-pty-pipe-1.0.0-1-any.pkg.tar.zst"
        {
            pipe_argv=()
            rr2_engine_argv sudo "$ws" pipe_argv -Mcc --state-dir "$state"
            pipe_runner="$fixture/.mcc-pipe.sh"
            {
                printf '#!/bin/bash\ncd %q || exit 127\nunset CI\nexec' "$ws"
                printf ' %q' "${pipe_argv[@]}"
                printf ' >%q\n' "$fixture/h/pipe-stdout.out"
            } >"$pipe_runner"
            set +e
            printf 'y\n' |
                timeout 60 env TERM=dumb script -qec "/bin/bash $(printf %q "$pipe_runner")" /dev/null \
                    >"$fixture/h/pty-pipe.out" 2>&1
            pipe_rc=$?
            set -e
        }
        [ "$pipe_rc" = 3 ] ||
            fail "a piped-stdout -Mcc must refuse rc 3, got $pipe_rc: $(cat "$fixture/h/pty-pipe.out")"
        grep -F 'confirmation-required' "$fixture/h/pty-pipe.out" >/dev/null ||
            fail "the piped-stdout refusal must name confirmation-required: $(cat "$fixture/h/pty-pipe.out")"
        [ -f "$ws/packages/prgamma/prgamma-pty-pipe-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "a piped-stdout -Mcc must delete nothing"

        : >"$ws/packages/prgamma/prgamma-pty-no-1.0.0-1-any.pkg.tar.zst"
        mcc_pty 'n\n' "$fixture/h/pty-no.out"
        [ "$MCC_PTY_RC" = 3 ] ||
            fail "interactive n is a refusal, got rc=$MCC_PTY_RC: $(cat "$fixture/h/pty-no.out")"
        [ -f "$ws/packages/prgamma/prgamma-pty-no-1.0.0-1-any.pkg.tar.zst" ] ||
            fail "interactive n must delete nothing: $(cat "$fixture/h/pty-no.out")"
        /usr/bin/sudo -n rm -f "$ws/packages/prgamma/prgamma-pty-no-1.0.0-1-any.pkg.tar.zst"

        # ── an unreadable binpkg index refuses the strength (rc 3) ────────
        # The index names which instances died. A strength that cannot read
        # it mutates nothing and says so in a `failed` row — and the exit
        # code must carry that refusal, or the damage is visible only to a
        # reader of the report.
        printf 'fresh\n' >"$ws/packages/prgamma/keepme.pkg.tar.zst"
        idx="$state/index/binpkg.jsonl"
        /usr/bin/sudo -n mv "$idx" "$idx.saved"
        # A directory where the file belongs: the read fails (EISDIR) rather
        # than answering NotFound, whatever uid runs the engine.
        /usr/bin/sudo -n mkdir "$idx"
        run_engine "$ws" -Mcc --state-dir "$state"
        [ "$FIXTURE_RC" = 3 ] ||
            fail "an unreadable binpkg index must refuse the strength (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "binpkg-index failed" >/dev/null ||
            fail "the refusal must name the unreadable binpkg index: $FIXTURE_OUTPUT"
        [ -f "$ws/packages/prgamma/keepme.pkg.tar.zst" ] ||
            fail "a refused strength must delete nothing"
        /usr/bin/sudo -n rmdir "$idx"
        /usr/bin/sudo -n mv "$idx.saved" "$idx"
        assert_varlib_unchanged
    )
fi

# ─── i. -Mm permission split: the build-user fallback run lock (H10) ───────
if want i; then
    (
        set -euo pipefail
        ws="$fixture/i/ws"
        state="$fixture/i/state"
        make_workspace "$ws" 1 auto low

        # One duplicated git-source group so the post-lock mirror work has
        # an observable apply row: ffirst's clone is the canonical, fsecond
        # (missing clone) earns the link (section e's group model).
        for id in ffirst fsecond; do
            add_package "$ws" "$id" 'pkgver=1.0.0
pkgrel=1
arch=(any)
source=("git+https://example.invalid/fmirror.git")' git
        done
        mkdir -p "$ws/packages/ffirst/fmirror"
        GIT_CONFIG_COUNT=0 git -C "$ws/packages/ffirst/fmirror" init -q 2>/dev/null
        GIT_CONFIG_COUNT=0 git -C "$ws/packages/ffirst/fmirror" remote add origin \
            git+https://example.invalid/fmirror.git

        # The permission split, hermetic (the fixture is not the real build
        # user, so a MODE — not an owner — carries it): the §J.1 dirs EXIST
        # so StateRoot::open passes, but the tree and its locks/ are mode
        # 555 — the run.lock open needs write access this user does not
        # have, exactly the build user's EACCES on the root-owned state root.
        mkdir -p "$state/index" "$state/runs" "$state/kv" "$state/locks"
        chmod 555 "$state" "$state/locks"
        # The fallback lock's home is the build cache root (build_root:
        # GSA_BUILD_DIR > config build_dir > ~/.cache/gsa) — pinned to the
        # fixture tree on the env layer so the section is hermetic.
        export GSA_BUILD_DIR="$fixture/i/build-cache"

        if [ "$(id -u)" = 0 ]; then
            # Root cannot model the split (root ignores modes) and -Mm
            # refuses root anyway — as in section e, the refusal IS the
            # assertion and the model is skipped.
            run_engine "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 3 ] || fail "as root -Mm must refuse (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "must run as the build user" >/dev/null ||
                fail "the root refusal must say why: $FIXTURE_OUTPUT"
            echo "skip: -Mm fallback lock model (fixture runs as root; the engine's refusal was asserted)"
        else
            # (b) the root supervisor stays refused rc 3 naming the
            # build-user requirement — unchanged by the fallback.
            run_engine "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 3 ] || fail "sudo gsa -Mm must refuse (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "must run as the build user" >/dev/null ||
                fail "the root refusal must name the build-user requirement: $FIXTURE_OUTPUT"

            # (a) the build-user run passes the lock gate through the
            # fallback and REACHES its mirror work. --noconfirm is the
            # observable that crosses the gate: the no-`--noconfirm` stop
            # (confirmation-required) answers BEFORE the lock, so only the
            # applied row proves the gate passed.
            run_engine_user "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 0 ] || fail "-Mm as the build user past an untouchable state root is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
            absent_row "$FIXTURE_OUTPUT" "Permission denied" "the fallback absorbs the state-root permission failure"
            has_row "$FIXTURE_OUTPUT" "link applied -> ../ffirst/fmirror" "mirror work ran past the lock gate"
            [ -L "$ws/packages/fsecond/fmirror" ] || fail "the mirror work must have applied its link"

            # (c) a held fallback lock answers run-in-flight — and the
            # refusal names the FALLBACK path, pinning that the gate went
            # through the fallback here (never the state lock).
            mkdir -p "$GSA_BUILD_DIR"
            : >"$GSA_BUILD_DIR/run.lock"
            ready="$fixture/i/lock.ready"
            # flock(1) in fd mode (section h's model): the background pid
            # IS the lock holder and killing it releases the lock.
            (
                exec 9<"$GSA_BUILD_DIR/run.lock"
                flock -x 9
                : >"$ready"
                exec sleep 30
            ) &
            holder=$!
            for _ in $(seq 1 100); do
                [ -f "$ready" ] && break
                sleep 0.05
            done
            [ -f "$ready" ] || fail "the flock holder never took the fallback run lock"
            run_engine_user "$ws" -Mm --noconfirm --state-dir "$state"
            [ "$FIXTURE_RC" = 3 ] || fail "a held fallback lock is rc 3 (§K.3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "run-in-flight" >/dev/null ||
                fail "the refusal must name run-in-flight: $FIXTURE_OUTPUT"
            vgrep "$FIXTURE_OUTPUT" -F "$GSA_BUILD_DIR/run.lock" >/dev/null ||
                fail "the refusal must name the held fallback lock: $FIXTURE_OUTPUT"
            kill "$holder" 2>/dev/null || true
            wait "$holder" 2>/dev/null || true
        fi
        chmod 755 "$state" "$state/locks" # release the modeled split for cleanup
        assert_varlib_unchanged
    )
fi

if want j; then
    # ─── j. a REPORT verb never fetches the recipe store ────────────────────
    # `-Ma` run outside any workspace used to clone the whole recipe
    # repository from the network and then die on the unwritable
    # `recipes.last-fetch` stamp, reporting a permission failure as a usage
    # error. A cold audit must still report runtime coverage without a clone.
    (
        set -euo pipefail
        nowhere="$fixture/j/nowhere"
        recipes="$fixture/j/recipes"
        mkdir -p "$nowhere" "$fixture/j/conf"
        set +e
        out=$(cd "$nowhere" && env \
            XDG_CACHE_HOME="$fixture/j/cache" GSA_CONF_DIR="$fixture/j/conf" \
            GSA_STATE_DIR="$fixture/j/state" \
            GSA_BUILD_DIR="$fixture/j/build" \
            "${GSA_TEST_GSA_BIN}" -Ma 2>&1)
        rc=$?
        set -e
        [ "$rc" -eq 0 ] || fail "j: offline audit failed rc=$rc: $out"
        [[ $out == *'scope=catalog'* && $out == *'metadata unavailable'* && $out == *'state-integrity'* ]] \
            || fail "j: offline coverage missing: $out"
        [ ! -e "$fixture/j/cache/gsa/catalogs" ] || fail 'j: offline audit populated cache'
        [ ! -e "$recipes/.git" ] \
            || fail "j: a report verb must never fetch the store into $recipes"
    )
fi

# ─── k. side-car integrity: a torn store is reported, never folded as fact ─
if want k; then
    (
        set -euo pipefail
        ws="$fixture/k/ws"
        state="$fixture/k/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" histone "$gsa_meta_any" git
        add_package "$ws" histtwo "$gsa_meta_any" git

        # Two real runs seed the history AND the binpkg index.
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" histone
        [ "$FIXTURE_RC" = 0 ] || fail "k: seed run 1 rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" histtwo
        [ "$FIXTURE_RC" = 0 ] || fail "k: seed run 2 rc=$FIXTURE_RC: $FIXTURE_OUTPUT"

        # ── a truncated history is named, and --show refuses ────────────
        hist="$state/runs/history.jsonl"
        size=$(/usr/bin/stat -c %s "$hist")
        /usr/bin/sudo -n truncate -s $((size * 8 / 10)) "$hist"
        run_engine "$ws" -Mh --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "k: -Mh over a torn history is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -F 'corrupt-row runs' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: -Mh must name the torn history line: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mh --show 1 --state-dir "$state"
        [ "$FIXTURE_RC" != 0 ] \
            || fail "k: --show over a damaged history must refuse (ids shift): $FIXTURE_OUTPUT"
        grep -F 'run history is unreadable' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: --show must name the damage: $FIXTURE_OUTPUT"

        # ── a truncated binpkg index is a refusal, never a fold ─────────
        index="$state/index/binpkg.jsonl"
        size=$(/usr/bin/stat -c %s "$index")
        /usr/bin/sudo -n truncate -s $((size * 7 / 10)) "$index"
        run_engine "$ws" -Qi histone --state-dir "$state"
        [ "$FIXTURE_RC" != 0 ] \
            || fail "k: -Qi over a torn binpkg index must refuse: $FIXTURE_OUTPUT"
        grep -F 'binpkg index is unreadable' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: -Qi must name the torn index: $FIXTURE_OUTPUT"
        for verb in -Qb -Q; do
            run_engine "$ws" "$verb" --state-dir "$state"
            [ "$FIXTURE_RC" != 0 ] \
                || fail "k: $verb over a torn binpkg index must refuse: $FIXTURE_OUTPUT"
            grep -F 'binpkg index is unreadable' <<<"$FIXTURE_OUTPUT" >/dev/null \
                || fail "k: $verb must name the torn index: $FIXTURE_OUTPUT"
        done

        # ── -Ma reports the torn index and never calls it clean ─────────
        run_engine "$ws" -Ma --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "k: -Ma is report-only rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -E '^audit +state-integrity +[1-9]' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: -Ma must report state-integrity findings: $FIXTURE_OUTPUT"
        grep -F 'corrupt-row index' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: -Ma must name the torn index line: $FIXTURE_OUTPUT"
    )
fi

# ─── k2. an UNREADABLE history cannot stand the guards down (rule 71) ─────
# Two guards read the run history: the prune's `referenced-by-run` keep and
# `-U`'s park report. Collapsing an unreadable history to "nothing is
# referenced / nothing is parked" deleted the archive a continuation still
# owed and let a parked package's stale twin install (blind review,
# 2026-11-11).
if want k2; then
    (
        set -euo pipefail
        ws="$fixture/k2/ws"
        state="$fixture/k2/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" parked "$gsa_meta_any"
        # A real run seeds the index (an archive to prune) and the history
        # (the reference record).
        run_engine "$ws" -B --no-prefetch --leaf --state-dir "$state" parked
        [ "$FIXTURE_RC" = 0 ] || fail "k2: seed run rc=$FIXTURE_RC: $FIXTURE_OUTPUT"

        # The history becomes unreadable (a directory where the file belongs).
        /usr/bin/sudo -n rm -f "$state/runs/history.jsonl"
        /usr/bin/sudo -n mkdir "$state/runs/history.jsonl"

        run_engine "$ws" -Mcc --dry-run --state-dir "$state"
        [ "$FIXTURE_RC" = 3 ] \
            || fail "k2: a prune over an unreadable history must refuse (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -F 'cannot read the run history' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k2: the prune must name the unreadable history: $FIXTURE_OUTPUT"
        if grep -Eq ' prune +(archive|staging)' <<<"$FIXTURE_OUTPUT"; then
            fail "k2: an unreadable history must delete nothing: $FIXTURE_OUTPUT"
        fi

        run_engine "$ws" -U --dry-run --state-dir "$state" parked
        [ "$FIXTURE_RC" != 0 ] \
            || fail "k2: -U must refuse when the park state is unknown: $FIXTURE_OUTPUT"
        grep -F 'cannot read the run history' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k2: -U must name the unreadable history: $FIXTURE_OUTPUT"

        # `-Ma` is report-only rc 0, and an unreadable store is a FINDING:
        # "state-integrity clean" over a store nobody could read is the
        # fail-open the audit exists to catch.
        run_engine "$ws" -Ma --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "k2: -Ma is report-only rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -E '^audit +state-integrity +[1-9]' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k2: -Ma must not call an unreadable store clean: $FIXTURE_OUTPUT"
        grep -F 'run history is unreadable' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k2: -Ma must name the unreadable history: $FIXTURE_OUTPUT"
    )
fi

# ─── l. -Mc prunes a recipe's live trees without committed metadata ───────
if want l; then
    (
        set -euo pipefail
        ws="$fixture/l/ws"
        state="$fixture/l/state"
        build="$fixture/l/build"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        # A recipe with a PKGBUILD and NO committed `.SRCINFO` (mid-development
        # or freshly added): its live trees are named by the recipe id, the
        # same fallback the build side uses.
        add_package "$ws" notree "$gsa_meta_any" git
        mkdir -p "$build/build/notree/src" "$build/build/notree/pkg" "$build/pkg/notree"
        export GSA_BUILD_DIR="$build"

        run_engine "$ws" -Mc --dry-run --leaf --state-dir "$state" notree
        [ "$FIXTURE_RC" = 0 ] || fail "l: -Mc --dry-run rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "$build/build/notree prune staging" >/dev/null \
            || fail "l: the plan must name the live build tree: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "$build/pkg/notree prune staging" >/dev/null \
            || fail "l: the plan must name the live pkg tree: $FIXTURE_OUTPUT"
        [ -d "$build/build/notree" ] || fail "l: a dry run must delete nothing"

        run_engine "$ws" -Mc --leaf --state-dir "$state" notree
        [ "$FIXTURE_RC" = 0 ] || fail "l: -Mc rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        [ ! -e "$build/build/notree" ] \
            || fail "l: -Mc must remove the live build tree of a recipe with no .SRCINFO"
        [ ! -e "$build/pkg/notree" ] \
            || fail "l: -Mc must remove the live pkg tree of a recipe with no .SRCINFO"
    )
fi

# ─── m. -Ma recipe-integrity: absent local source, SKIP remote sums ───────
if want m; then
    (
        set -euo pipefail
        ws="$fixture/m/ws"
        state="$fixture/m/state"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" good "$gsa_meta_any"$'\nsource=(https://example.invalid/good-1.0.0.tar.gz)\nsha256sums=(0123456789abcdef)'
        add_package "$ws" abslocal "$gsa_meta_any"$'\nsource=(absent.patch)'
        add_package "$ws" skipsum "$gsa_meta_any"$'\nsource=(https://example.invalid/s-1.0.0.tar.gz)\nsha256sums=(SKIP)'
        add_package "$ws" vcsskip "$gsa_meta_any"$'\nsource=(git+https://example.invalid/v.git)\nsha256sums=(SKIP)'
        # A detached signature is makepkg's normal `SKIP` spelling (gpg
        # verifies it against the payload), and `git-lfs+` is a git
        # checkout — neither is an unverified sum (R2-juno-3).
        add_package "$ws" sigskip "$gsa_meta_any"$'\nsource=(https://example.invalid/g-1.0.0.tar.gz https://example.invalid/g-1.0.0.tar.gz.sig)\nsha256sums=(deadbeef SKIP)'
        add_package "$ws" gitlfsskip "$gsa_meta_any"$'\nsource=(body::git-lfs+https://example.invalid/b.git)\nsha256sums=(SKIP)'

        run_engine "$ws" -Ma --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "m: -Ma is report-only rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -E '^audit +recipe-integrity +2 finding' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "m: -Ma must report two recipe-integrity findings: $FIXTURE_OUTPUT"
        grep -E '^recipe-integrity +abslocal +local-source-missing absent\.patch' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "m: the absent local source must be named: $FIXTURE_OUTPUT"
        grep -E '^recipe-integrity +skipsum +unverified-sums' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "m: the SKIP-sum remote source must be named: $FIXTURE_OUTPUT"
        # A VCS source with SKIP is the normal spelling: never a finding, and
        # a plain verified source is clean. A detached signature's SKIP and a
        # `git-lfs+` transport are not findings either (R2-juno-3).
        if grep -E '^recipe-integrity +(vcsskip|good|sigskip|gitlfsskip) ' <<<"$FIXTURE_OUTPUT"; then
            fail "m: a VCS/signature SKIP sum or a verified remote source is not a finding: $FIXTURE_OUTPUT"
        fi
        # The family says what it means: a wrong-but-present sum is not its
        # question — upstream comparison belongs to the version-sync pass.
        grep -E '^audit +recipe-integrity +scope=.*version-sync' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "m: -Ma must state the recipe-integrity family's scope: $FIXTURE_OUTPUT"
        # The report accounts for itself: one total row whose count is the
        # number of finding rows, so a reader never counts lines (R2-juno-3).
        total=$(sed -nE 's/^audit +total +([0-9]+) finding\(s\)$/\1/p' <<<"$FIXTURE_OUTPUT")
        [ -n "$total" ] || fail "m: -Ma must print a total finding count: $FIXTURE_OUTPUT"
        findings=$(grep -vcE '^audit ' <<<"$FIXTURE_OUTPUT" || true)
        [ "$total" = "$findings" ] \
            || fail "m: the total row ($total) must equal the finding rows ($findings): $FIXTURE_OUTPUT"
    )
fi

# ─── n. -Mc never deletes outside its root (repository data is a NAME) ─────
if want n; then
    (
        set -euo pipefail
        ws="$fixture/n/ws"
        state="$fixture/n/state"
        build="$fixture/n/cache"
        make_workspace "$ws" 1 auto low
        maint_ws "$ws"
        add_package "$ws" escape "$gsa_meta_any"

        # `pkgbase` comes from committed `.SRCINFO` — repository data, and a
        # NAME, never a path. `../../victim` used to join into the build root
        # and delete a sibling cache tree as root (blind review, 2026-11-11).
        printf 'pkgbase = ../../victim\n\tpkgver = 1.0\n\tpkgrel = 1\n\tarch = any\npkgname = escape\n' \
            >"$ws/packages/escape/.SRCINFO"
        victim="$fixture/n/victim"
        mkdir -p "$victim/src" "$build/build"
        printf 'survivor\n' >"$victim/src/marker"
        export GSA_BUILD_DIR="$build"

        run_engine "$ws" -Mc --dry-run --leaf --state-dir "$state" escape
        [ "$FIXTURE_RC" = 0 ] || fail "n: dry-run rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -F "keep outside-workspace" >/dev/null \
            || fail "n: a pkgbase that walks out of the build root must be KEPT: [$FIXTURE_OUTPUT] rc=$FIXTURE_RC"
        run_engine "$ws" -Mc --leaf --state-dir "$state" escape
        [ -f "$victim/src/marker" ] \
            || fail "n: -Mc deleted a tree outside the build root: $FIXTURE_OUTPUT"

        # A symlinked recipe directory moves the delete without a single `..`
        # component: the recipe's own `src/` resolves outside the workspace.
        add_package "$ws" linked "$gsa_meta_any"
        mv "$ws/packages/linked" "$fixture/n/linked-out"
        ln -s "$fixture/n/linked-out" "$ws/packages/linked"
        mkdir -p "$fixture/n/linked-out/src"
        printf 'survivor\n' >"$fixture/n/linked-out/src/marker"
        run_engine "$ws" -Mc --dry-run --leaf --state-dir "$state" linked
        [[ $FIXTURE_RC == 2 && $FIXTURE_OUTPUT == *"unknown reference"* ]] || fail "n: symlink must be excluded from discovery: $FIXTURE_OUTPUT"
        run_engine "$ws" -Mc --leaf --state-dir "$state" linked
        [[ $FIXTURE_RC == 2 ]] || fail "n: prune accepted symlink"
        [ -f "$fixture/n/linked-out/src/marker" ] \
            || fail "n: -Mc followed a symlinked recipe directory: $FIXTURE_OUTPUT"
    )
fi


# ─── o. a read-only -M verb never CREATES the state root (§B.10) ───────────
# Contract §B.10 puts `-Ma` and every report form in the read-only class:
# "any user; never writes state". The verbs nevertheless opened the state root
# through the CREATING constructor, so a fresh box with no /var/lib/gsa (the
# box as the package leaves it — nothing creates it) refused with rc 3
# "cannot create state directory … pass --state-dir PATH", and the remedy it
# printed produced a report about a brand-new EMPTY directory: `-Ma` said
# `state-integrity clean` about state that does not exist (issue I1-ivy-2).
if want o; then
    (
        set -euo pipefail
        ws="$fixture/o/ws"
        make_workspace "$ws" 1 auto low
        add_package "$ws" audo "$gsa_meta_any" git

        # An UNWRITABLE parent is the fresh-box shape a root-owned
        # /var/lib/gsa reproduces for an unprivileged user, without needing
        # that user to exist: a report verb must not try to create inside it.
        blocked="$fixture/o/blocked"
        mkdir -p "$blocked"
        chmod 500 "$blocked"

        run_engine "$ws" -Ma --state-dir "$blocked/state"
        [ "$FIXTURE_RC" = 0 ] ||
            fail "o: -Ma must not need a creatable state root (§B.10 read-only), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ ! -e "$blocked/state" ] ||
            fail "o: -Ma CREATED the state root it reported on: $FIXTURE_OUTPUT"

        run_engine "$ws" -Mh --state-dir "$blocked/state"
        [ "$FIXTURE_RC" = 0 ] ||
            fail "o: -Mh is a read and must not need a creatable root, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ ! -e "$blocked/state" ] || fail "o: -Mh created the state root"

        run_engine "$ws" -Ml --state-dir "$blocked/state"
        [ "$FIXTURE_RC" = 0 ] ||
            fail "o: -Ml is a read and must not need a creatable root, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # A report about state that DOES NOT EXIST must say so rather than
        # certify it: `state-integrity clean` over an absent store is the
        # green light that made this defect dangerous, not merely awkward.
        run_engine "$ws" -Ma --state-dir "$blocked/state"
        summary=$(printf '%s\n' "$FIXTURE_OUTPUT" |
            awk '$1 == "audit" && $2 == "state-integrity" { print; exit }')
        [ -n "$summary" ] || fail "o: -Ma must still summarise state-integrity: $FIXTURE_OUTPUT"
        case $summary in
        *" clean")
            fail "o: -Ma certified state that does not exist ('$summary') — an absent store is not a clean one"
            ;;
        esac

        # A root that DOES exist is read as before: the fix is "do not
        # create", not "refuse to read". Pre-created here on purpose, since a
        # read-only verb must never be the thing that creates it.
        mkdir -p "$fixture/o/ok"
        run_engine "$ws" -Ma --state-dir "$fixture/o/ok"
        [ "$FIXTURE_RC" = 0 ] || fail "o: -Ma over an existing root must stay 0: $FIXTURE_OUTPUT"
        summary=$(printf '%s\n' "$FIXTURE_OUTPUT" |
            awk '$1 == "audit" && $2 == "state-integrity" { print; exit }')
        case $summary in
        *" clean") ;;
        *) fail "o: an existing empty root is clean, not absent ('$summary')" ;;
        esac
        [ -z "$(find "$fixture/o/ok" -mindepth 1 -print -quit)" ] ||
            fail "o: -Ma wrote into the state root it read: $(find "$fixture/o/ok" -mindepth 1)"
    )
fi

# ─── z. a SRCDEST mirror that exists but is unusable: row + --fix ─────────
# A bare mirror whose refs/ was removed answers "not a git repository" to
# every question, so its source is unbuildable AND unpinnable (2026-11-15:
# 208 of 505 host mirrors, invisible to all 1403 pre-existing doctor rows).
(
    set -euo pipefail
    ws="$fixture/z/ws"
    make_workspace "$ws" 1 1 low
    stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    state="$fixture/z/state"
    srcdest="$fixture/z/srcdest"
    mkdir -p "$srcdest"
    # The ROSTER decides what is a mirror, never a directory listing: the
    # source cache also holds extracted tarballs and hg checkouts, and a
    # listing-based scan reported those as unusable mirrors (it also leaked
    # the HOST cache into this clean-root fixture). Each name below is a
    # declared VCS source name, so the doctor looks at exactly these.
    add_package "$ws" healthy-mirror \
        'source=("healthy-mirror::git+https://example.invalid/healthy-mirror.git")'
    add_package "$ws" swept-mirror \
        'source=("swept-mirror::git+https://example.invalid/swept-mirror.git")'
    # One healthy mirror (a real bare repo) and one swept one.
    git -C "$srcdest" init -q --bare healthy-mirror
    git -C "$srcdest" init -q --bare swept-mirror
    rm -rf "$srcdest/swept-mirror/refs"
    # Neither a loose download nor a non-repository tree is a mirror.
    printf 'not-a-repo\n' >"$srcdest/some-download.tar.gz"
    mkdir -p "$srcdest/extracted-tree"
    printf 'x\n' >"$srcdest/extracted-tree/README"
    printf 'srcdest = %s\n' "$srcdest" >"$ws/../.rr2-conf/gsa.conf"

    run_engine "$ws" -Md --state-dir "$state"
    [ "$FIXTURE_RC" = 0 ] || fail "z: -Md is report-only rc 0 (§E.4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    grep -F "mirror:$srcdest/swept-mirror unusable" <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "z: the unusable mirror is not named:" <<<"$FIXTURE_OUTPUT"
    grep -F "not a git repository" <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "z: git's own words are missing from the row:" <<<"$FIXTURE_OUTPUT"
    if grep -F "mirror:$srcdest/healthy-mirror" <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "z: a HEALTHY mirror was reported:" <<<"$FIXTURE_OUTPUT"
    fi
    if grep -F "some-download.tar.gz" <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "z: a loose download was probed as a mirror:" <<<"$FIXTURE_OUTPUT"
    fi
    if grep -F "extracted-tree" <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "z: a non-repository tree was reported as an unusable mirror:" <<<"$FIXTURE_OUTPUT"
    fi

    # The dry run plans the repair and writes nothing.
    run_engine "$ws" -Md --fix --dry-run --state-dir "$state"
    grep -F "repair refs-restore" <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "z: the repair plan does not name refs-restore:" <<<"$FIXTURE_OUTPUT"
    [ ! -d "$srcdest/swept-mirror/refs" ] \
        || fail "z: --dry-run created refs/ — a plan must not write"

    run_engine "$ws" -Md --fix --state-dir "$state"
    grep -F "repaired refs-restored" <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "z: the repair was not reported:" <<<"$FIXTURE_OUTPUT"
    [ -d "$srcdest/swept-mirror/refs" ] || fail "z: refs/ was not restored"
    # GIT_CONFIG_COUNT=0: agent shells inject safe.bareRepository=explicit,
    # which refuses every bare repo and would redden a working repair.
    GIT_CONFIG_COUNT=0 git -C "$srcdest/swept-mirror" rev-parse --absolute-git-dir >/dev/null 2>&1 \
        || fail "z: the mirror is still unreadable after --fix"

    # And the finding is gone, on a read that is not the repair itself.
    run_engine "$ws" -Md --state-dir "$state"
    if grep -F "mirror:$srcdest/swept-mirror" <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "z: the repaired mirror still reports a finding:" <<<"$FIXTURE_OUTPUT"
    fi
    # Restoring refs cannot cure unrelated Git damage.
    printf 'invalid head\n' >"$srcdest/swept-mirror/HEAD"
    run_engine "$ws" -Md --fix --state-dir "$state"
    [[ $FIXTURE_RC == 3 && $FIXTURE_OUTPUT == *'swept-mirror failed'* ]] ||
        fail "z: malformed HEAD with existing refs was blessed: $FIXTURE_OUTPUT"
    rmdir "$srcdest/swept-mirror/refs"
    run_engine "$ws" -Md --fix --state-dir "$state"
    [[ $FIXTURE_RC == 3 && $FIXTURE_OUTPUT == *'mirror remains unusable'* ]] ||
        fail "z: restoring refs did not fix malformed HEAD: $FIXTURE_OUTPUT"

)

# ─── the fixture never touched the real state root (§J.3) ──────────────────
assert_varlib_unchanged
