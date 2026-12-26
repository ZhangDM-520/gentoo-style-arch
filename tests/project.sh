#!/usr/bin/env bash
set -euo pipefail

# tests/project.sh — package-reference resolution, range semantics, consumer
# expansion, strict loader errors and one failing run's continuation
# idempotence, driven through the NATIVE engine (`gsa`, docs/design/gsa-contract.md
# §B.3-§B.4, §C.1-§C.5, §G.1, §H.2). Real-repo sections are READ-ONLY (`-Sl`,
# `-Qt`, `-B --dry-run`); the synthetic sections build stub packages inside
# $TMPDIR trees only. Expectations are DERIVED (AGENTS.md rule 25(j)):
# selections are compared against the engine's own listing and record
# channels, the consumer closure is computed from `gsa -Qt` rows (never from
# config/), and continuation expectations come from the run record.
#
# Pinned here (one ( subshell ) section per scenario):
#   1. reference resolution — recipe ID, recipe path, case-variant ID
#      (announced), pacman pkgname incl. split outputs (announced); a typo is
#      NEVER auto-corrected: rc 2 naming the reference and the nearest
#      candidates (§C.1), and an unrelated name collects none.
#   2. range semantics — a range indexes the SELECTION in build order and the
#      listing keeps the anchors it addresses (22..22, 22..24, 22.., clamped
#      1..999); a range without a selection anchor is a usage error (§C.3).
#   3. consumer expansion over the committed topology — a selection grows
#      into its transitive CONSUMERS (closure computed from `gsa -Qt` rows)
#      and never into its prerequisites (§C.3).
#   4. the topology channel shape (`gsa -Qt`, five pipe fields, §B.3) and the
#      project configuration reconciliation (config/ contents, in-scope set
#      vs on-disk recipes, version-sync opt-in roster).
#   5. strict loader errors: one broken topology record breaks EVERY command
#      (listing, query, build), rc 2 naming the offending record and line
#      (§C.5/§G.1).
#   6. consumer expansion semantics synthetically (2-hop cross-group chain,
#      leaf-only, group selection, prerequisites never expanded, dry-run plan)
#      plus one failing run's continuation idempotence: the
#      `command:`/`remaining:` pair (§H.2) re-driven through the engine
#      yields the same semantics — the same remaining set, no growth, no
#      upstream return.
#   7. the ORDER contract of the consumer walk: a diamond's independent
#      consumers tie-break on record order, a doubly-seeded name is emitted
#      once, and a tip seeded alone never pulls its upstream in.
#   9. the snapshot alias — `<id>-snapshot` resolves for a recipe whose
#      primary VCS source is a `#commit=` pin, prints the TRUE id in every
#      output channel, and is refused (rc 2, naming the ref it tracks) for a
#      floating/branch/tag/non-VCS recipe; a real `-snapshot` id wins.
#  10. a selection's MISSING build-order prerequisites join it before their
#      consumer (announced by name), an installed prerequisite is never added
#      or rebuilt, and `--leaf` stays exact — on both the plan and the run.
#
# Flip notes (docs/gsa-fixture-migration.md row `tests/project.sh`; the row's
# phase cell reads "1 (continuation half at 2)" and the flip is whole-file —
# a fixture drives one engine — so this lands its phase-1 half as well):
#   * argv: fish `--list`/`-l` -> `gsa -Sl`, `--topology` -> `gsa -Qt`, `-n`
#     -> `gsa -B --dry-run`, `--no-deps` -> `--leaf`, `-g git` -> `@git`
#     (§B.3-§B.4/§B.8/§C.2). The deferred spellings `--no-sync` and
#     `--allow-broken-rustc` are DROPPED from the failing/resume scenario:
#     gsa refuses both ("deferred to a later phase", measured) and nothing
#     observable depended on them (no version-sync provider, no rustc probe
#     in the stub workspace); `-s`'s skip surface is another fixture's.
#   * prose: byte-pinned diagnostic wordings retire (gap G9). What is pinned
#     is the meaning: the §G.1 rc class, the offending reference/range/flag
#     being NAMED, and candidate NAMES (§C.1). Substitution-announcement
#     wordings stay rendering (tests/dashboard.sh's prose section); here an
#     announcement is pinned as "the given reference is echoed outside the
#     listing rows" and silence as the reverse.
#   * rr-format1 -> format: 2 (§H.2) through rr2_*: a cone-stop run with a
#     failure exits §G.1's 4 (not 1), and the fish-era `never-started`
#     consumer row becomes `parked … waits-on-failed` (§H.3) — the kept
#     behaviour is that the failure's consumers never build.
#   * gap G4 (§B.8 amendment 3): `--leaf` is the bare boolean and the ONLY
#     spelling — `--leaf=no`/`--leaf=yes` are refused (rc 2, naming `--leaf`)
#     and no engine output surface may contain them. Continuations mirror
#     bare `--leaf` for a leaf run and OMIT it when expansion applies (the
#     absence IS the negation, §H.2), and `selection-source`'s `leaf=<yes|no>`
#     is a VALUE, not a flag spelling. The ban pins below assert the refusal
#     and re-drive the bare spelling through the continuation.
#   * dry-run records parse through the strict rr2_body reader like every
#     other `format: 2` block: the §H.2 budget-conformance amendment renders
#     `lanes`/`normal-jobs`/`core-jobs` as the plan the dry run accepted
#     (F14) — integer, never `-` — and the pins below derive them from the
#     record's own continuation. The early lenient rr_dry_* extractors
#     retired with the `lanes: -` shape they were written for.
#   * the fish-era parallel pre-executor (column-0 run/run_split scraping and
#     its self-pin) retires with the fish argv it cached: gsa invocations are
#     cheap and every call now goes through run_engine (tests/lib/rr-v2.bash).
#     The one fish-era stream-split check (a data channel must not carry
#     diagnostics) survives as the gsa-split wrapper below.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-project.XXXXXX")
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# ─── Stub-knob vocabulary (§D.2: declared here in the change that adds them) ─
rr2_stub_knob GSA_FAKE_STDOUT_LOG "project.sh gsa-split wrapper: pure-stdout capture (stderr sidecar at <log>.err)"

# ─── The engine under test: the INSTALLED binary (contract §L.10);
# GSA_TEST_GSA_BIN is the explicit pre-install override (rr-v2.bash) ──────────────────────
if [ -z "${GSA_TEST_GSA_BIN:-}" ]; then
    GSA_TEST_GSA_BIN=$(command -v gsa) || {
        printf 'contract §L.10: no installed gsa on PATH — install gsa-pm, or set GSA_TEST_GSA_BIN explicitly\n' >&2
        exit 1
    }
fi
gsa_bin="$GSA_TEST_GSA_BIN"
[ -x "$gsa_bin" ] || fail "the engine under test is not executable: $gsa_bin"
export GSA_TEST_ENGINE=gsa
export GSA_TEST_GSA_BIN="$gsa_bin"

# One curated recipe census and one installed census serve external-capable
# plans. Stock name collisions still do not confer managed ownership.
if [[ -z ${GSA_PROJECT_ONLY:-} || $GSA_PROJECT_ONLY = startup_world_reuse ]]; then
    (
        ws="$fixture/startup"
        gsa_bin=$(realpath "$gsa_bin")
        make_workspace "$ws" 1 1 low
        add_package "$ws" seed "$gsa_meta_any"
        add_package "$ws" managed-consumer "$gsa_meta_any"
        add_package "$ws" stock-consumer "$gsa_meta_any"
        set_topology_record "$ws" managed-consumer git seed
        set_topology_record "$ws" stock-consumer git seed
        fixture_installed "$ws" managed-consumer
        mkdir -p "$ws/state"
        fixture_owners "$ws/state"
        fixture_installed "$ws" stock-consumer
        : >"$ws/gsa.conf"
        export GSA_CONF="$ws/gsa.conf" GSA_STATE_DIR="$ws/state" PATH="$ws/bin:$PATH"
        cd "$ws"
        if command -v strace >/dev/null; then
            strace -e trace=openat -qq -o "$ws/opens" "$gsa_bin" -S --dry-run seed >"$ws/plan"
            [[ $(grep -cF 'stock-consumer/.SRCINFO"' "$ws/opens") = 2 ]] ||
                fail 'startup_world_reuse: expected one topology read and one base recipe DB read'
            [[ $(grep -cF 'stock-consumer-1-1/desc"' "$ws/opens") = 1 ]] ||
                fail 'startup_world_reuse: expected one installed descriptor census'
            [[ $(grep -cF 'stock-consumer-1-1/files"' "$ws/opens") = 1 ]] ||
                fail 'startup_world_reuse: expected one installed file-readability census'
        else
            printf 'startup_world_reuse: SKIP open counts (strace unavailable)\n'
            "$gsa_bin" -S --dry-run seed >"$ws/plan"
        fi
        [[ $(rr2_scalar order <"$ws/plan") = 'seed managed-consumer' ]] ||
            fail 'startup_world_reuse: expected only the managed consumer in canonical order' "$ws/plan"
        rm "$ws/db/local/stock-consumer-1-1/files"
        mkdir "$ws/db/local/stock-consumer-1-1/files"
        rc=0
        "$gsa_bin" -S --dry-run seed >"$ws/refusal" 2>"$ws/diagnostic" || rc=$?
        [[ $rc = 3 && $(rr2_scalar rc <"$ws/refusal") = 3 ]] ||
            fail 'startup_world_reuse: expected unreadable file evidence to refuse' "$ws/refusal"
        grep -qF 'installed world is unknown' "$ws/diagnostic" ||
            fail 'startup_world_reuse: refusal did not report unknown world' "$ws/diagnostic"
    )
fi
[[ -z ${GSA_PROJECT_ONLY:-} ]] || exit 0

# ─── Stream-splitting wrapper: the data-channel purity checks need stdout
# alone. run_engine captures stdout+stderr merged; this wrapper puts the
# engine's pure stdout in $GSA_FAKE_STDOUT_LOG, its stderr in <log>.err, and
# replays both into run_engine's merged capture (all-stdout-then-all-stderr
# order — every assertion through it is presence- or channel-shaped).
gsa_split="$fixture/gsa-split"
cat >"$gsa_split" <<EOF
#!/usr/bin/env bash
set -u
log=\${GSA_FAKE_STDOUT_LOG:?}
"$gsa_bin" "\$@" >"\$log" 2>"\$log.err"
rc=\$?
cat "\$log" "\$log.err"
exit \$rc
EOF
chmod +x "$gsa_split"

# run_split_engine LOG WORKSPACE ARG... — run_engine through gsa-split; the
# engine's stdout lands in LOG, its stderr in LOG.err.
run_split_engine() {
    local log=$1 ws=$2
    shift 2
    local saved_bin=${GSA_TEST_GSA_BIN-} saved_log=${GSA_FAKE_STDOUT_LOG-}
    export GSA_TEST_GSA_BIN="$gsa_split" GSA_FAKE_STDOUT_LOG="$log"
    run_engine "$ws" "$@"
    export GSA_TEST_GSA_BIN="$saved_bin"
    if [ -n "$saved_log" ]; then
        export GSA_FAKE_STDOUT_LOG="$saved_log"
    else
        unset GSA_FAKE_STDOUT_LOG
    fi
}

# ─── Listing/channel readers (inline: the oracles stay where they mean) ─────

# listing_rows / listing_pairs — the `gsa -Sl` index rows of a capture, as
# bare names, or as 'anchor name' pairs. The indices ARE the anchor semantics
# (§C.3: ranges address the listing's rows), so the row rendering is data
# here; header/footer sentences are never pinned (gap G9).
listing_rows() {
    sed -n 's/^ *[0-9][0-9]*\. //p'
}

listing_pairs() {
    sed -n 's/^ *\([0-9][0-9]*\)\. /\1 /p'
}

# nonrow_lines — a listing capture minus its index rows. A substitution
# announcement echoes the GIVEN reference somewhere outside the rows; an
# exact match resolves silently. That presence/absence is the meaning, no
# announcement wording is pinned.
nonrow_lines() {
    awk '!/^ *[0-9]+\. /'
}

# consumers_closure EDGES-FILE ROOT — the transitive consumer cone of ROOT
# over the fixture's own build-order edges (`consumer prereq` per line), one
# id per line: how every expansion expectation is derived.
consumers_closure() {
    awk -v root="$2" '
        { edge[++n] = $1; pre[n] = $2 }
        END {
            seen[root] = 1; queue[1] = root; q = 1
            while (q > 0) {
                cur = queue[q--]
                for (i = 1; i <= n; i++) {
                    if (pre[i] == cur && !(edge[i] in seen)) {
                        seen[edge[i]] = 1; queue[++q] = edge[i]
                    }
                }
            }
            for (k in seen) if (k != root) print k
        }' "$1" | sort
}

# ─── The recipe tree: sections 1-4 read the committed `config/` + `packages/`,
# which the split moved to their own repository. The checkout is the operator
# input `GSA_RECIPE_CHECKOUT` (contract §B.8; `gsa_recipe_root` falls back to
# this repository only while both halves coexist). No tree → the fixture SKIPS
# loudly (rc 0, one line) rather than failing: an engine-only checkout is a
# supported state, and skipping must never look like passing.
root=$(gsa_recipe_root)
if [[ -z $root ]]; then
    printf 'project.sh: sections 1-4 (real recipe tree) skipped — GSA_RECIPE_CHECKOUT is unset and no recipe tree is present\n'
fi

if [[ -n $root ]]; then
# ─── 1. reference resolution: four exact forms, a typo is never guessed ─────
(
    set -euo pipefail

    # the candidate names a hint may offer are the topology channel's ids
    # (one reader, one truth — never config/ and never a .SRCINFO count)
    run_split_engine "$fixture/ref-topo.out" "$root" -Qt
    [ "$FIXTURE_RC" = 0 ] || fail "the topology channel failed (rc=$FIXTURE_RC): $FIXTURE_OUTPUT"
    mapfile -t known_ids < <(awk -F'|' 'NF == 5 { print $1 }' "$fixture/ref-topo.out")
    [ "${#known_ids[@]}" -gt 0 ] || fail "the topology channel listed no records"

    # a typo is reported with the nearest candidates (§C.1) — meaning: the
    # reference is named and the candidate NAMES appear (never a wording)
    run_engine "$root" -Sl --leaf mesa-gti
    [ "$FIXTURE_RC" = 2 ] || fail "the typo mesa-gti must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'mesa-gti'* ]] ||
        fail "the typo mesa-gti is not named: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'mesa-git'* ]] ||
        fail "the typo mesa-gti offers no mesa-git candidate: $FIXTURE_OUTPUT"

    run_engine "$root" -Sl --leaf mesa
    [ "$FIXTURE_RC" = 2 ] || fail "the partial name mesa must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'mesa-git'* ]] ||
        fail "the partial name mesa offers no mesa-git candidate: $FIXTURE_OUTPUT"

    # a hint is a hint: an unrelated name must not collect one, or the
    # suggestions become noise. Meaning: NO known recipe name is offered.
    run_engine "$root" -Sl --leaf zzzz
    [ "$FIXTURE_RC" = 2 ] || fail "the unrelated name zzzz must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'zzzz'* ]] ||
        fail "the unrelated name zzzz is not named: $FIXTURE_OUTPUT"
    noise=$(tr -cs 'A-Za-z0-9@._+-' '\n' <<<"$FIXTURE_OUTPUT" | sort -u |
        grep -Fx -f <(printf '%s\n' "${known_ids[@]}" | sort -u) || true)
    [ -z "$noise" ] ||
        fail "the unrelated name zzzz collected candidate(s) [$noise]: $FIXTURE_OUTPUT"

    # a group/set typo gets the same treatment through the @ namespace (§C.2),
    # and its diagnostic stays OFF the data channel (the fish-era bug class:
    # a diagnostic written to a captured stdout is swallowed). Pinned per
    # stream through gsa-split: named on stderr, nothing on stdout.
    run_split_engine "$fixture/ref-gti.out" "$root" -Sl @gti
    [ "$FIXTURE_RC" = 2 ] || fail "the unknown set @gti must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'@gti'* ]] ||
        fail "the unknown set @gti is not named: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'@git'* ]] ||
        fail "the unknown set @gti offers no @git candidate: $FIXTURE_OUTPUT"
    [[ $(cat "$fixture/ref-gti.out") != *'@gti'* ]] ||
        fail "the unknown-set diagnostic leaked onto the stdout data channel: $(cat "$fixture/ref-gti.out")"
    [[ $(cat "$fixture/ref-gti.out.err") == *'@gti'* ]] ||
        fail "the unknown-set diagnostic is not on stderr: $(cat "$fixture/ref-gti.out.err")"

    # exact extra forms resolve (each substitution is announced — the
    # announcement echoes the GIVEN reference outside the rows; its wording
    # is rendering, pinned in tests/dashboard.sh). What is pinned here is
    # the RESOLUTION, as rows.
    run_engine "$root" -Sl --leaf MESA-GIT
    [ "$FIXTURE_RC" = 0 ] || fail "the case-variant ID MESA-GIT was refused: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == 'mesa-git' ]] ||
        fail "MESA-GIT resolved to '$(listing_rows <<<"$FIXTURE_OUTPUT")', not mesa-git"
    [[ $(nonrow_lines <<<"$FIXTURE_OUTPUT") == *'MESA-GIT'* ]] ||
        fail "the case-variant substitution of MESA-GIT is not announced: $FIXTURE_OUTPUT"

    run_engine "$root" -Sl --leaf zen-browser
    [ "$FIXTURE_RC" = 0 ] || fail "the pacman name zen-browser was refused: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == 'zen-browser-pgo' ]] ||
        fail "zen-browser resolved to '$(listing_rows <<<"$FIXTURE_OUTPUT")', not zen-browser-pgo"
    [[ $(nonrow_lines <<<"$FIXTURE_OUTPUT") == *'zen-browser'* ]] ||
        fail "the pkgname substitution of zen-browser is not announced: $FIXTURE_OUTPUT"

    # a split output must reach its recipe too — the case that would be
    # dangerous to guess at
    run_engine "$root" -Sl --leaf libstdc++-snapshot
    [ "$FIXTURE_RC" = 0 ] || fail "the split output libstdc++-snapshot was refused: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == 'gcc-snapshot' ]] ||
        fail "libstdc++-snapshot resolved to '$(listing_rows <<<"$FIXTURE_OUTPUT")', not gcc-snapshot"
    [[ $(nonrow_lines <<<"$FIXTURE_OUTPUT") == *'libstdc++-snapshot'* ]] ||
        fail "the split-output substitution of libstdc++-snapshot is not announced: $FIXTURE_OUTPUT"

    # the two original forms resolve and stay silent (nothing substituted,
    # nothing echoed outside the rows)
    run_engine "$root" -Sl --leaf mesa-git
    [ "$FIXTURE_RC" = 0 ] || fail "the recipe ID mesa-git was refused: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == 'mesa-git' ]] ||
        fail "the recipe ID mesa-git resolved to '$(listing_rows <<<"$FIXTURE_OUTPUT")'"
    [[ $(nonrow_lines <<<"$FIXTURE_OUTPUT") != *'mesa-git'* ]] ||
        fail "the exact recipe ID was not resolved silently: $FIXTURE_OUTPUT"

    mesa_path=$(awk -F'|' '$1 == "mesa-git" {print $2}' "$fixture/ref-topo.out")
    run_engine "$root" -Sl --leaf "$mesa_path"
    [ "$FIXTURE_RC" = 0 ] || fail "the recipe path $mesa_path was refused: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == 'mesa-git' ]] ||
        fail "the recipe path resolved to '$(listing_rows <<<"$FIXTURE_OUTPUT")'"
    [[ $(nonrow_lines <<<"$FIXTURE_OUTPUT") != *"$mesa_path"* ]] ||
        fail "the exact recipe path was not resolved silently: $FIXTURE_OUTPUT"

    # a mistyped option is a usage error naming the flag (§G.1). gsa offers
    # no nearest-flag suggestion (§C.1's candidates cover references only) —
    # the fish-era "'--intensity' hint" pin retires with the prose class.
    run_engine "$root" -B --intenstiy max @git
    [ "$FIXTURE_RC" = 2 ] || fail "the mistyped option --intenstiy must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'--intenstiy'* ]] ||
        fail "the mistyped option --intenstiy is not named: $FIXTURE_OUTPUT"

    # gap G4 (§B.8 amendment 3): `--leaf` is the bare boolean — `--leaf=no`
    # and `--leaf=yes` are not accepted spellings and NO engine output may
    # contain them. Both are refused (rc 2, naming `--leaf`) in-grammar and
    # before the family, and the refusal echoes neither spelling.
    for spelling in --leaf=no --leaf=yes; do
        run_engine "$root" -B "$spelling" @git
        [ "$FIXTURE_RC" = 2 ] || fail "$spelling must be refused (§B.8 gap G4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT == *'--leaf'* ]] ||
            fail "$spelling is refused without naming --leaf: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT != *"$spelling"* ]] ||
            fail "the refusal of $spelling echoes the banned spelling (§B.8 gap G4): $FIXTURE_OUTPUT"
        run_engine "$root" "$spelling" -B @git
        [ "$FIXTURE_RC" = 2 ] || fail "$spelling before the family must be refused (§B.8 gap G4), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT != *"$spelling"* ]] ||
            fail "the pre-family refusal of $spelling echoes the banned spelling (§B.8 gap G4): $FIXTURE_OUTPUT"
    done
    # The continuation surface mirrors bare `--leaf` and never a `=value`
    # spelling (§H.2 gap G4): the whole record surface is spelling-free.
    run_engine "$root" -B --dry-run --leaf mesa-git
    [ "$FIXTURE_RC" = 0 ] || fail "the leaf dry run failed: $FIXTURE_OUTPUT"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "the leaf dry-run record is not strict format: 2 (§H.2): $FIXTURE_OUTPUT"
    # Bare `--leaf` — a token, never `--leaf=…`; the resolved budget flags
    # ride between it and the targets, so the pin is membership, not
    # adjacency.
    leaf_cmd=$(rr2_continuation command <<<"$FIXTURE_OUTPUT")
    case " $leaf_cmd " in
    *" --leaf "*) ;;
    *) fail "the leaf continuation does not mirror bare --leaf (§H.2 gap G4): $leaf_cmd" ;;
    esac
    case " $leaf_cmd " in
    *" mesa-git "*) ;;
    *) fail "the leaf continuation drops the target: $leaf_cmd" ;;
    esac
    [[ $FIXTURE_OUTPUT != *'--leaf=no'* && $FIXTURE_OUTPUT != *'--leaf=yes'* ]] ||
        fail "an engine output surface contains a banned --leaf=<value> spelling (§B.8 gap G4): $FIXTURE_OUTPUT"

    printf 'reference resolution fixture: PASS\n'
)

# ─── 2. a range indexes the selection, and the listing says which ───────────
(
    set -euo pipefail

    # Seed prerequisite outputs as stock so the plan tests range anchors
    # independently of the machine's installed package set.
    run_engine "$root" -Qt
    mapfile -t prerequisites < <(cut -d'|' -f1 <<<"$FIXTURE_OUTPUT")
    fixture_installed "$fixture/range" "${prerequisites[@]}"
    export PATH="$fixture/range/bin:$PATH"
    run_engine "$root" -Sl @git
    [ "$FIXTURE_RC" = 0 ] || fail "the @git listing failed: $FIXTURE_OUTPUT"
    git_rows=$(listing_rows <<<"$FIXTURE_OUTPUT" | wc -l)
    [ "$git_rows" -gt 24 ] ||
        fail "-Sl @git lists $git_rows packages - row 22 would not exist"
    git_listing=$FIXTURE_OUTPUT

    run_engine "$root" -Sl
    [ "$FIXTURE_RC" = 0 ] || fail "the whole-set listing failed: $FIXTURE_OUTPUT"
    all_rows=$(listing_rows <<<"$FIXTURE_OUTPUT" | wc -l)
    [ "$git_rows" -lt "$all_rows" ] ||
        fail "-Sl @git listed $git_rows packages - the selection was ignored (whole set is $all_rows)"

    # the listing's own rows are the index map (the "Ranges index this list"
    # note is rendering, gap G9)
    listed_22=$(listing_rows <<<"$git_listing" | sed -n '22p')
    [ -n "$listed_22" ] || fail "-Sl @git lists $git_rows packages - row 22 is empty"

    run_engine "$root" -Sl @git 22..22
    [ "$FIXTURE_RC" = 0 ] || fail "the range @git 22..22 failed: $FIXTURE_OUTPUT"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT") == "$listed_22" ]] ||
        fail "range index 22 selects '$(listing_rows <<<"$FIXTURE_OUTPUT")' but the listing shows '$listed_22'"
    [[ $(listing_pairs <<<"$FIXTURE_OUTPUT" | cut -d' ' -f1 | paste -sd' ' -) == '22' ]] ||
        fail "range 22..22 did not keep its selection anchor: $FIXTURE_OUTPUT"

    # With a range applied the rows keep their SELECTION anchors — the very
    # numbers the range parser addresses — instead of renumbering from 1
    # (owner directive 2026-10-06), and every anchor carries the SAME name
    # the unfiltered listing pairs it with (owner directive 2026-10-08).
    run_engine "$root" -Sl @git 22..24
    [ "$FIXTURE_RC" = 0 ] || fail "the ranged listing @git 22..24 failed: $FIXTURE_OUTPUT"
    [[ $(listing_pairs <<<"$FIXTURE_OUTPUT" | cut -d' ' -f1 | paste -sd' ' -) == '22 23 24' ]] ||
        fail "ranged -Sl printed anchors '$(listing_pairs <<<"$FIXTURE_OUTPUT" | cut -d' ' -f1 | paste -sd' ' -)' - rows must keep the selection anchors a range addresses"
    want_pairs=$(listing_pairs <<<"$git_listing" | sed -n '22,24p' | paste -sd' ' -)
    [ "$(listing_pairs <<<"$FIXTURE_OUTPUT" | paste -sd' ' -)" = "$want_pairs" ] ||
        fail "ranged -Sl pairs '$(listing_pairs <<<"$FIXTURE_OUTPUT" | paste -sd' ' -)' but the listing pairs anchors 22-24 as '$want_pairs'"

    # the dry-run plan of the same range agrees with the listing: same names
    # at the same anchors, and the record says which range it applied (§H.2
    # selection-source) — one selection, two renderings
    run_engine "$root" -B --dry-run @git 22..24
    [ "$FIXTURE_RC" = 0 ] || fail "the ranged dry run @git 22..24 failed: $FIXTURE_OUTPUT"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "the ranged dry-run record is not strict format: 2 (§H.2): $FIXTURE_OUTPUT"
    [[ $(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT") == 'sets=@git leaf=no range=22..24' ]] ||
        fail "the ranged dry run did not record its selection source: $(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT")"
    [[ $(rr2_scalar order <<<"$FIXTURE_OUTPUT") == "$(listing_rows <<<"$git_listing" | sed -n '22,24p' | paste -sd' ' -)" ]] ||
        fail "ranged dry-run order [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")] but listing anchors 22-24 are [$(listing_rows <<<"$git_listing" | sed -n '22,24p' | paste -sd' ' -)]"

    # one open-ended form end-to-end: N.. runs from its anchor to the end of
    # the selection — numbers and names alike
    run_engine "$root" -Sl @git 22..
    [ "$FIXTURE_RC" = 0 ] || fail "the open-ended range @git 22.. failed: $FIXTURE_OUTPUT"
    want_anchors=$(seq 22 "$git_rows" | paste -sd' ' -)
    [ "$(listing_pairs <<<"$FIXTURE_OUTPUT" | cut -d' ' -f1 | paste -sd' ' -)" = "$want_anchors" ] ||
        fail "open-ended 22.. printed anchors '$(listing_pairs <<<"$FIXTURE_OUTPUT" | cut -d' ' -f1 | paste -sd' ' -)', want '$want_anchors'"
    want_tail=$(listing_rows <<<"$git_listing" | sed -n "22,\$p" | paste -sd' ' -)
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | paste -sd' ' -)" = "$want_tail" ] ||
        fail "open-ended 22.. rows '$(listing_rows <<<"$FIXTURE_OUTPUT" | paste -sd' ' -)' but the listing from anchor 22 on is '$want_tail'"

    # range mistakes are named (§G.1 usage class): the offending range, and
    # for an out-of-bounds range the selection size it exceeded
    run_engine "$root" -Sl @git 900..950
    [ "$FIXTURE_RC" = 2 ] || fail "the out-of-bounds range 900..950 must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'900..950'* ]] ||
        fail "the out-of-bounds range is not named: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *"1..$git_rows"* ]] ||
        fail "the refusal does not name the $git_rows-package selection's valid range: $FIXTURE_OUTPUT"

    # clamping is DATA: 1..999 covers the whole selection — exactly
    # $git_rows rows — and it is ANSWERED: a range that shrank says so
    # (owner decision 2026-11-11), never a silent adjustment.
    run_engine "$root" -Sl @git 1..999
    [ "$FIXTURE_RC" = 0 ] || fail "the over-long range 1..999 failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | wc -l)" -eq "$git_rows" ] ||
        fail "1..999 selected $(listing_rows <<<"$FIXTURE_OUTPUT" | wc -l) packages, not the whole $git_rows-package selection"
    [[ $FIXTURE_OUTPUT == *"clamped_to_$git_rows"* || $FIXTURE_OUTPUT == *"clamped to $git_rows"* ]] ||
        fail "the clamped range 1..999 does not say it was clamped to $git_rows: $FIXTURE_OUTPUT"

    run_engine "$root" -Sl @git ..
    [ "$FIXTURE_RC" = 2 ] || fail "the empty range .. must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *"'".."'"* ]] ||
        fail "the empty range is not named: $FIXTURE_OUTPUT"

    run_engine "$root" -Sl @git 38..22
    [ "$FIXTURE_RC" = 2 ] || fail "the reversed range 38..22 must be a usage error (§G.1), got $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT == *'38..22'* ]] ||
        fail "the reversed range is not named: $FIXTURE_OUTPUT"

    # A `..` inside a NAME is not a range (numeric grammar, §C.3): the token
    # reaches path classification instead of answering with a range error
    # (blind-review finding, 2026-11-11: every relative path spelling was
    # swallowed by the range classifier).
    run_engine "$root" -Sl @git
    first_id=$(listing_rows <<<"$FIXTURE_OUTPUT" | awk 'NR == 1 { print $1 }')
    [ -n "$first_id" ] || fail "the @git listing is empty: $FIXTURE_OUTPUT"
    # The token reaches REFERENCE resolution (which does not normalize `..`
    # — no traversal) instead of a range error, and the diagnosis names the
    # token itself.
    run_engine "$root" -Sl "packages/../packages/$first_id"
    [ "$FIXTURE_RC" = 2 ] ||
        fail "a '..' path spelling must reach reference resolution, got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *"unknown reference 'packages/../packages/$first_id'"* ]] ||
        fail "the '..' token is not diagnosed as a reference: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'index ranges address'* ]] ||
        fail "the '..' token was classified as a range: $FIXTURE_OUTPUT"

    # the anchor rule (§C.3): a bare range is a usage error — a range never
    # silently selects the whole set
    run_engine "$root" -Sl 22..38
    [ "$FIXTURE_RC" = 2 ] ||
        fail "a bare range must be refused (§C.3: a range needs a selection anchor), got $FIXTURE_RC"

    printf 'range semantics fixture: PASS (%s-package selection indexed)\n' "$git_rows"
)

# ─── 3. consumer expansion over the committed topology (never config/) ─────
(
    set -euo pipefail

    # the derivation source is the topology channel: id|path|groups|edges|tags
    run_split_engine "$fixture/exp-topo.out" "$root" -Qt
    [ "$FIXTURE_RC" = 0 ] || fail "the topology channel failed (rc=$FIXTURE_RC): $FIXTURE_OUTPUT"
    exp_edges="$fixture/exp-edges"
    awk -F'|' 'NF == 5 && $4 != "" {
        n = split($4, e, ",")
        for (i = 1; i <= n; i++) if (e[i] != "") print $1, e[i]
    }' "$fixture/exp-topo.out" >"$exp_edges"

    # §C.3 amendment 2026-11-20: the expansion is intersected with the
    # installed world. Fabricate a DB holding exactly the derived closure, so
    # this fixture pins the RULE and never this host's install state.
    export GSA_STATE_DIR="$fixture/exp-state"
    fixture_installed "$fixture/exp-db"
    export PATH="$fixture/exp-db/bin:$PATH"

    for target in glib2-git niri-spicy-git; do
        # X plus its transitive consumers, derived as a reverse-edge closure
        # over the channel rows; the expected SET is what the graph says
        expected=$( { printf '%s\n' "$target"; consumers_closure "$exp_edges" "$target"; } | sort)
        rm -rf "$fixture/exp-db/db/local"
        mkdir -p "$fixture/exp-db/db/local"
        # shellcheck disable=SC2086 # ids are whitespace-free by construction
        fixture_installed "$fixture/exp-db" $expected
        fixture_owners "$GSA_STATE_DIR"

        run_engine "$root" -Sl "$target"
        [ "$FIXTURE_RC" = 0 ] || fail "the listing of $target failed: $FIXTURE_OUTPUT"
        got=$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)
        [ "$got" = "$expected" ] ||
            fail "a bare $target selected [$(printf '%s' "$got" | tr '\n' ' ')], expected [$(printf '%s' "$expected" | tr '\n' ' ')] ($target + its transitive consumers over the topology edges): $(comm -3 <(printf '%s\n' "$got") <(printf '%s\n' "$expected") | head -5 | tr '\n' ' ')"
        [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sed -n 1p)" = "$target" ] ||
            fail "a bare $target does not list $target first: [$(listing_rows <<<"$FIXTURE_OUTPUT" | head -3 | tr '\n' ' ')]"

        # One member NOT installed: it is skipped, and the listing — the only
        # surface that names skips — says so. Naming it puts it back in scope
        # (an explicit seed is authoritative).
        #
        # A target whose closure is itself (a leaf nothing consumes) has no
        # member to skip: the rule is inapplicable, not violated, and the
        # sub-case is skipped BY NAME rather than silently (`grep -vx` exits
        # 1 on an all-filtered set, which `set -e`/pipefail would turn into
        # a mute abort).
        skipped=$(printf '%s\n' "$expected" | grep -vx -- "$target" | tail -n 1 || true)
        if [ -z "$skipped" ]; then
            printf '  note: %s has no consumer in this topology — skip case not applicable\n' "$target" >&2
        else
        rm -rf "$fixture/exp-db/db/local/$skipped-1-1"
        run_engine "$root" -Sl "$target"
        [ "$FIXTURE_RC" = 0 ] || fail "the listing of $target failed after uninstalling $skipped: $FIXTURE_OUTPUT"
        got=$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)
        want=$(printf '%s\n' "$expected" | grep -vx -- "$skipped" | sort)
        [ "$got" = "$want" ] ||
            fail "a bare $target expanded to an uninstalled consumer [$skipped] (issue #5)"
        [[ $FIXTURE_OUTPUT == *"Not expanded on a run (1 consumer(s) without current GSA ownership): $skipped"* ]] ||
            fail "the listing does not name the skipped consumer $skipped: $FIXTURE_OUTPUT"
        run_engine "$root" -Sl "$target" "$skipped"
        [ "$FIXTURE_RC" = 0 ] || fail "naming $skipped failed: $FIXTURE_OUTPUT"
        [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)" = "$expected" ] ||
            fail "naming the uninstalled consumer $skipped did not put it in scope: $FIXTURE_OUTPUT"
        fi

        # --leaf suppresses the expansion: exactly the named recipe (§C.3)
        run_engine "$root" -Sl --leaf "$target"
        [ "$FIXTURE_RC" = 0 ] || fail "--leaf $target failed: $FIXTURE_OUTPUT"
        [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = "$target" ] ||
            fail "--leaf $target listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want exactly [$target]"
    done

    printf 'consumer expansion (committed topology) fixture: PASS (closure derived from gsa -Qt rows)\n'
)

# ─── 4. the topology channel shape and the project configuration ────────────
(
    set -euo pipefail

    # `gsa -Qt` is THE tooling data channel (§B.3): resolved records,
    # `id|path|groups|edges|tags`, one per line, on STDOUT — captured as
    # such (diagnostics must never corrupt a data channel).
    run_split_engine "$fixture/topo.out" "$root" -Qt
    [ "$FIXTURE_RC" = 0 ] || fail "the topology channel failed (rc=$FIXTURE_RC): $(cat "$fixture/topo.out.err")"
    topo_rows=$(grep -c '' "$fixture/topo.out")
    [ "$topo_rows" -gt 0 ] || fail "the topology channel listed no records"
    if ! awk -F'|' 'NF != 5 { exit 1 }' "$fixture/topo.out"; then
        fail "the topology channel emitted a record without exactly five pipe fields:" "$fixture/topo.out"
    fi

    # The in-scope set is the ENABLED topology records read through the
    # channel (one reader, one truth), never a second parser of config/ and
    # never a bare .SRCINFO count. On-disk recipe dirs are reconciled against
    # it symmetrically, so the two sets cannot drift and stay "accidentally
    # equal".
    mapfile -t topo_paths < <(cut -d'|' -f2 "$fixture/topo.out" | sort)
    depth=2
    mapfile -t recipe_paths < <(
        cd "$root" || exit 1
        find packages -mindepth "$depth" -maxdepth "$depth" -name .SRCINFO |
            sed 's|/\.SRCINFO$||' | sort
    )
    recipes=${#recipe_paths[@]}
    [ "$recipes" -gt 0 ] || fail "no recipe .SRCINFO files found under $root/packages"

    excluded_paths=''
    declare -A topo_set=() recipe_set=() excluded_set=()
    for p in "${topo_paths[@]}"; do topo_set["$p"]=1; done
    for p in "${recipe_paths[@]}"; do recipe_set["$p"]=1; done
    while IFS= read -r p; do
        [[ -n $p ]] && excluded_set["$p"]=1
    done <<<"$excluded_paths"

    for p in "${!excluded_set[@]}"; do
        [[ -n ${recipe_set[$p]:-} ]] ||
            fail "excluded recipe '$p' is not a .SRCINFO-bearing recipe dir - fix the exclusion list"
        [[ -z ${topo_set[$p]:-} ]] ||
            fail "recipe '$p' is both excluded and in the topology - pick one"
    done
    for p in "${topo_paths[@]}"; do
        [[ -n ${recipe_set[$p]:-} ]] ||
            fail "in-scope recipe '$p' has no .SRCINFO - pacman-name resolution would silently miss it"
    done
    unaccounted=()
    for p in "${recipe_paths[@]}"; do
        [[ -n ${topo_set[$p]:-} || -n ${excluded_set[$p]:-} ]] && continue
        unaccounted+=("$p")
    done
    [[ ${#unaccounted[@]} -eq 0 ]] ||
        fail "recipe dirs neither in the topology nor excluded: ${unaccounted[*]} - an accidental comment-out looks exactly like this"

    marker=recipe-store.toml
    expected_files=(abi-exclusions.conf build-defaults.conf "$marker")
    mapfile -t config_files < <(
        find "$root/config" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort
    )
    [[ "${config_files[*]}" == "${expected_files[*]}" ]] ||
        fail "unexpected config/ contents: ${config_files[*]} (expected: ${expected_files[*]})"

    # the whole-set listing covers exactly the in-scope set
    run_engine "$root" -Sl
    [ "$FIXTURE_RC" = 0 ] || fail "the whole-set listing failed: $FIXTURE_OUTPUT"
    all_rows=$(listing_rows <<<"$FIXTURE_OUTPUT" | wc -l)
    [ "$all_rows" -eq "$topo_rows" ] ||
        fail "the whole-set listing has $all_rows rows but the topology channel has $topo_rows in-scope recipes ($recipes recipe dirs on disk, ${#excluded_set[@]} excluded)"
    listing_rows <<<"$FIXTURE_OUTPUT" | grep -Fx 'xorg-xwayland-git' >/dev/null ||
        fail "the whole-set listing omitted xorg-xwayland-git"

    # version-sync opt-in rides the channel's tags field — the roster the
    # topology records state, ratcheted here so an accidental opt-in is loud
    sync_ids=$(awk -F'|' 'index("," $5 ",", ",version-sync=nvchecker,") { print $1 }' \
        "$fixture/topo.out" | sort)
    expected_sync_ids=$'bettbox\nzen-browser-pgo'
    [[ $sync_ids == "$expected_sync_ids" ]] ||
        fail "version-sync topology opt-in is [$(tr '\n' ' ' <<<"$sync_ids")], expected [$(tr '\n' ' ' <<<"$expected_sync_ids")]"

    # a build without a selection is a usage error (§B.1: selection is
    # mandatory) — the fish-era bare `-n` whole-set dry run retires; the
    # whole-set listing is `gsa -Sl` above
    run_engine "$root" -B --dry-run
    [ "$FIXTURE_RC" = 2 ] ||
        fail "a bare build must refuse to start (§B.1), got $FIXTURE_RC: $FIXTURE_OUTPUT"

    printf 'topology channel fixture: PASS (%s in-scope, %s excluded; channel rows are 5-field)\n' \
        "$topo_rows" "${#excluded_set[@]}"
)
fi

# ─── 5. strict loader: one broken record breaks every command, rc 2 ────────
(
    set -euo pipefail

    ws="$fixture/loader/ws"
    make_workspace "$ws" 1 2 low
    add_package "$ws" versioned "$gsa_meta_any" misc

    assert_refused() { # description record-id expected-needles...
        local desc=$1 what=$2 needle
        shift 2
        [ "$FIXTURE_RC" = 2 ] ||
            fail "$desc must break the command as a usage error (§G.1), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT == *"packages/$what/gsa.toml"* ]] ||
            fail "$desc does not name the offending declaration $what: $FIXTURE_OUTPUT"
        for needle in "$@"; do
            [[ $FIXTURE_OUTPUT == *"$needle"* ]] ||
                fail "$desc does not name '$needle': $FIXTURE_OUTPUT"
        done
    }

    # the supported tag round-trips through the channel (row content shape)
    set_topology_record "$ws" versioned misc '' 'version-sync=nvchecker'
    run_engine "$ws" -Qt
    [ "$FIXTURE_RC" = 0 ] || fail "the supported version-sync tag was rejected: $FIXTURE_OUTPUT"
    grep -Fqx 'versioned|packages/versioned|misc||version-sync=nvchecker' <<<"$FIXTURE_OUTPUT" ||
        fail "-Qt did not round-trip the supported tag: $FIXTURE_OUTPUT"
    run_engine "$ws" -Sl
    [ "$FIXTURE_RC" = 0 ] || fail "-Sl rejected the supported version-sync tag: $FIXTURE_OUTPUT"

    # an unsupported provider is refused naming the record, the tag and line
    set_topology_record "$ws" versioned misc '' 'version-sync=unsupported'
    run_engine "$ws" -Sl
    assert_refused 'an unsupported version-sync provider' versioned \
        'versioned' 'version-sync=unsupported'
    run_engine "$ws" -Qt
    assert_refused 'an unsupported version-sync provider (query path)' versioned \
        'versioned' 'version-sync=unsupported'

    set_topology_record "$ws" versioned misc '' \
        'version-sync=nvchecker,version-sync=nvchecker'
    run_engine "$ws" -Sl
    assert_refused 'a duplicate version-sync tag' versioned \
        'versioned' 'version-sync=nvchecker'

    # a structurally malformed record breaks EVERY command — listing, query
    # and build — naming the offending record and its line (§C.5)
    set_topology_record "$ws" versioned misc ''
    add_package "$ws" broken
    printf 'broken|only-two-fields\n' >>"$ws/packages/broken/gsa.toml"
    run_engine "$ws" -Sl
    assert_refused 'a malformed topology record (listing)' broken \
        'broken|only-two-fields'
    run_engine "$ws" -Qt
    assert_refused 'a malformed topology record (query)' broken \
        'broken|only-two-fields'
    run_engine "$ws" -B --dry-run versioned
    assert_refused 'a malformed topology record (build)' broken \
        'broken|only-two-fields'

    printf 'strict loader fixture: PASS\n'
)

# ─── 6. consumer expansion semantics + continuation idempotence ─────────────
(
    set -euo pipefail

    ws="$fixture/expansion/ws"
    make_workspace "$ws" 1 2 low
    add_package "$ws" x "$gsa_meta_any" git
    add_package "$ws" c1 "$gsa_meta_any" misc
    add_package "$ws" c2 "$gsa_meta_any" core
    add_package "$ws" lone "$gsa_meta_any" git
    set_topology_record "$ws" c1 misc 'x'
    set_topology_record "$ws" c2 core 'c1'
    # The expected consumers are INSTALLED in a fabricated DB (§C.3
    # amendment 2026-11-20: the expansion is intersected with the installed
    # world). The skip half below uninstalls one on purpose.
    fixture_installed "$fixture/expansion" x c1 c2
    export GSA_STATE_DIR="$fixture/expansion/state"
    fixture_owners "$GSA_STATE_DIR"
    export PATH="$fixture/expansion/bin:$ws/bin:$PATH"
    # the fixture's build-order edges (consumer prereq) — the derivation
    # source for every expected set below
    edges="$fixture/expansion/edges"
    printf 'c1 x\nc2 c1\n' >"$edges"

    # a. bare X grows into its transitive CONSUMERS (2 hops, other groups),
    # X first — never the upstream chain. Expected set derived from $edges.
    x_expected=$( { printf 'x\n'; consumers_closure "$edges" x; } | sort)
    run_engine "$ws" -Sl x
    [ "$FIXTURE_RC" = 0 ] || fail "a: listing of bare x failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)" = "$x_expected" ] ||
        fail "a: bare x selected [$(listing_rows <<<"$FIXTURE_OUTPUT" | sort | tr '\n' ' ')], want [$(printf '%s' "$x_expected" | tr '\n' ' ')] (x + its transitive consumers)"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sed -n 1p)" = x ] ||
        fail "a: bare x does not list x first: [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')]"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'x c1 c2 ' ] ||
        fail "a: the chain is not in build order: [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')]"

    # a2. a consumer installed NOWHERE is not expanded, and the LISTING names
    # it (runs stay silent — owner decision); naming it puts it back in scope.
    mv "$fixture/expansion/db/local/c2-1-1" "$fixture/expansion/c2-uninstalled"
    run_engine "$ws" -Sl x
    [ "$FIXTURE_RC" = 0 ] || fail "a2: listing of x failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'x c1 ' ] ||
        fail "a2: x selected [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want [x c1] — c2 is installed nowhere"
    [[ $FIXTURE_OUTPUT == *'Not expanded on a run (1 consumer(s) without current GSA ownership): c2'* ]] ||
        fail "a2: the listing does not name the skipped consumer c2: $FIXTURE_OUTPUT"
    run_engine "$ws" -B --dry-run x
    [ "$FIXTURE_RC" = 0 ] || fail "a2: dry run of x failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'x c1' ] ||
        fail "a2: the plan of x carries an uninstalled consumer: $(rr2_scalar order <<<"$FIXTURE_OUTPUT")"
    run_engine "$ws" -Sl x c2
    [ "$FIXTURE_RC" = 0 ] || fail "a2: listing of x c2 failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'x c1 c2 ' ] ||
        fail "a2: naming c2 did not put it in scope: $(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')"
    mv "$fixture/expansion/c2-uninstalled" "$fixture/expansion/db/local/c2-1-1"

    # b. --leaf is leaf-only: exactly the named package (§C.3)
    run_engine "$ws" -Sl --leaf x
    [ "$FIXTURE_RC" = 0 ] || fail "b: listing of --leaf x failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = x ] ||
        fail "b: --leaf x listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want exactly [x]"

    # c. a group selection expands consumers too, even across groups: @git
    # holds x and lone only, but x's consumers c1 (misc) and c2 (core) ride
    # in — the chain in build order, lone unordered against it
    group_expected=$( {
        printf 'x\nlone\n'
        consumers_closure "$edges" x
    } | sort)
    run_engine "$ws" -Sl @git
    [ "$FIXTURE_RC" = 0 ] || fail "c: listing of @git failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)" = "$group_expected" ] ||
        fail "c: @git selected [$(listing_rows <<<"$FIXTURE_OUTPUT" | sort | tr '\n' ' ')], want [$(printf '%s' "$group_expected" | tr '\n' ' ')] (cross-group consumers pulled)"
    [[ $(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ') == *x*c1*c2* ]] ||
        fail "c: the chain is not in build order within [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')]"

    # d. a consumer-free selection stays exactly one row
    run_engine "$ws" -Sl lone
    [ "$FIXTURE_RC" = 0 ] || fail "d: listing of bare lone failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = lone ] ||
        fail "d: bare lone listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want exactly [lone]"

    # e. prerequisites are NEVER expanded: selecting c2 must not pull the
    # chain it consumes (x, c1) back in
    run_engine "$ws" -Sl c2
    [ "$FIXTURE_RC" = 0 ] || fail "e: listing of bare c2 failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = c2 ] ||
        fail "e: bare c2 listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want exactly [c2] (prerequisites are never expanded)"

    # f. --dry-run renders the plan without building (§B.8): the record
    # carries the selection source, the order, and nothing is built
    run_engine "$ws" -B --dry-run x
    [ "$FIXTURE_RC" = 0 ] || fail "f: dry run of x failed: $FIXTURE_OUTPUT"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "f: the dry-run record is not strict format: 2 (§H.2): $FIXTURE_OUTPUT"
    [ "$(rr2_scalar format <<<"$FIXTURE_OUTPUT")" = 2 ] || fail "f: dry-run record is not format 2: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT")" = 'sets=x leaf=no range=-' ] ||
        fail "f: unexpected selection source: $(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT")"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'x c1 c2' ] ||
        fail "f: dry-run order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want [x c1 c2]"
    [ "$(rr2_scalar outcome <<<"$FIXTURE_OUTPUT")" = planned ] ||
        fail "f: a dry run must record outcome 'planned': $FIXTURE_OUTPUT"
    [ "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" = 0 ] || fail "f: a dry run exits 0: $FIXTURE_OUTPUT"
    # §H.2 budget conformance: a plan renders the budget it accepted (F14)
    # — integer scalars, never `-`, never zeros. The values are host-derived,
    # so derive the expectation from the same record's continuation (one
    # derivation, two views) instead of pinning a host's numbers.
    for budget in lanes normal-jobs core-jobs; do
        value=$(rr2_scalar "$budget" <<<"$FIXTURE_OUTPUT")
        case $value in
        '' | *[!0-9]*) fail "f: dry-run budget scalar $budget is [$value], want a planned integer (§H.2)" ;;
        esac
        [ "$value" -ge 1 ] ||
            fail "f: dry-run budget scalar $budget is [$value], want the plan it accepted (§H.2/F14)"
    done
    plan_cmd=$(rr2_continuation command <<<"$FIXTURE_OUTPUT")
    case " $plan_cmd " in
    *" --lanes $(rr2_scalar lanes <<<"$FIXTURE_OUTPUT") "*) ;;
    *) fail "f: the plan's lanes scalar disagrees with its continuation: [$plan_cmd]" ;;
    esac
    case " $plan_cmd " in
    *" --jobs $(rr2_scalar normal-jobs <<<"$FIXTURE_OUTPUT") "*) ;;
    *) fail "f: the plan's normal-jobs scalar disagrees with its continuation: [$plan_cmd]" ;;
    esac
    [[ $(rr2_continuation command <<<"$FIXTURE_OUTPUT") == *'--dry-run'* ]] ||
        fail "f: the dry-run continuation does not mirror --dry-run (§H.2): $(rr2_continuation command <<<"$FIXTURE_OUTPUT")"
    [ "$(rr2_continuation remaining <<<"$FIXTURE_OUTPUT")" = 'x c1 c2' ] ||
        fail "f: dry-run remaining [$(rr2_continuation remaining <<<"$FIXTURE_OUTPUT")] != its rows [x c1 c2]"
    if grep < <(find "$ws/packages" -name '*.pkg.tar.zst' -print -quit) -q .; then
        fail "f: --dry-run built an archive (it must never build)"
    fi

    # g. one failing run's continuation idempotence (the resume surface): a
    # consumer-expanded run that fails midway parks its cone and hands the
    # record's remaining set to the continuation; re-driving `command:`
    # itself must give back exactly the same semantics — no growth, no
    # upstream x returning.
    #
    # `x` is pinned INSTALLED in a fabricated DB: the missing-prerequisite
    # rule (section 10) adds an unselected prerequisite the SYSTEM lacks, and
    # a build-only run never installs, so without this the replay would
    # legitimately re-add x. This scenario is about consumer expansion, and
    # that rule has its own section.
    # x, c1 and c2 are already installed in the section's fabricated DB
    # (fixture_installed at the top), and the stub is already on PATH.
    stub_makepkg "$ws"
    export GSA_STATE_DIR="$fixture/expansion/state"
    export GSA_FAKE_FAIL_PACKAGE=c1
    run_engine "$ws" -B --intensity low x
    unset GSA_FAKE_FAIL_PACKAGE
    g_output=$FIXTURE_OUTPUT
    printf '%s\n' "$g_output" >"$fixture/expansion/first.txt"
    [ "$FIXTURE_RC" = 4 ] ||
        fail "g: a cone-stop run with a failure exits 4 (§G.1), got $FIXTURE_RC:" "$fixture/expansion/first.txt"
    [ "$FIXTURE_RC" = "$(rr2_scalar rc <<<"$g_output")" ] ||
        fail "g: the record's rc scalar disagrees with the process exit code:" "$fixture/expansion/first.txt"
    [ "$(rr2_scalar outcome <<<"$g_output")" = failed ] ||
        fail "g: a cone-stop run with a failure must record outcome 'failed':" "$fixture/expansion/first.txt"
    [ "$(rr2_scalar order <<<"$g_output")" = 'x c1 c2' ] ||
        fail "g: first run recorded order [$(rr2_scalar order <<<"$g_output")], want [x c1 c2]"
    [ "$(rr2_outcome x status <<<"$g_output")" = succeeded ] ||
        fail "g: x did not run to completion:" "$fixture/expansion/first.txt"
    [ "$(rr2_outcome c1 status <<<"$g_output")" = failed ] ||
        fail "g: c1 row is not failed: $(rr2_outcome c1 <<<"$g_output")"
    [ "$(rr2_outcome c1 rc <<<"$g_output")" = 1 ] ||
        fail "g: a build failure is lane code 1 (§F.1): $(rr2_outcome c1 <<<"$g_output")"
    # the failure's consumer never builds — §H.3 parks it (the fish-era
    # `never-started` row; the kept behaviour is that nothing of c2 was built)
    [ "$(rr2_outcome c2 status <<<"$g_output")" = parked ] ||
        fail "g: the consumer of the failure must park (§I.1): $(rr2_outcome c2 <<<"$g_output")"
    [ "$(rr2_outcome c2 reason <<<"$g_output")" = waits-on-failed ] ||
        fail "g: the parked consumer must carry waits-on-failed (§H.3): $(rr2_outcome c2 <<<"$g_output")"

    remaining=$(rr2_remaining <<<"$g_output" | paste -sd' ' -)
    [ "$remaining" = 'c1 c2' ] ||
        fail "g: resume set is [$remaining], want [c1 c2]"
    [ "$remaining" = "$(rr2_continuation remaining <<<"$g_output")" ] ||
        fail "g: continuation remaining [$(rr2_continuation remaining <<<"$g_output")] != rows-derived [$remaining]"

    cmd=$(rr2_continuation command <<<"$g_output")
    [ -n "$cmd" ] || fail "g: no continuation command in the record:" "$fixture/expansion/first.txt"
    # §H.2's flag-rule table mirrors the resolved parallelism values as
    # explicit flags and warns about environment inputs rather than baking
    # them in; a non-leaf run mirrors no --leaf at all (§B.8's spelling) so
    # the replay re-expands (gap G4: the engine's DRY-RUN continuations use
    # the undefined `--leaf=no` form — see the flip notes)
    [[ $cmd == *"--intensity $(rr2_scalar intensity <<<"$g_output")"* ]] ||
        fail "g: the continuation does not mirror the resolved intensity: $cmd"
    [[ $cmd == *"--lanes $(rr2_scalar lanes <<<"$g_output")"* ]] ||
        fail "g: the continuation does not mirror the resolved lanes: $cmd"
    [[ $cmd == *'--jobs '* ]] ||
        fail "g: the continuation does not mirror the resolved jobs: $cmd"
    [[ $cmd != *'--leaf'* ]] ||
        fail "g: the continuation of an expanded run must carry no --leaf (the replay must re-expand): $cmd"
    [[ $cmd != *"$GSA_STATE_DIR"* ]] ||
        fail "g: the continuation baked the state dir in instead of warning (§H.2): $cmd"
    rr2_continuation env-required <<<"$g_output" | tr ' ' '\n' | grep -Fx GSA_STATE_DIR >/dev/null ||
        fail "g: the ambient GSA_STATE_DIR is not warned about (§H.2 env-required): $(rr2_continuation env-required <<<"$g_output")"
    [[ $cmd == *" $remaining" ]] ||
        fail "g: the continuation command does not end with the remaining set [$remaining]: $cmd"

    # re-drive the continuation's command: itself (translated to the current
    # engine argv) — same semantics: the same set, no growth, no upstream x
    # A privileged run's continuation replays as root (§H.2): strip the
    # optional `sudo ` before handing the rest to the engine under test.
    replay=${cmd#sudo }
    read -ra cmd_argv <<<"${replay#gsa }"
    run_engine "$ws" "${cmd_argv[@]}"
    r_output=$FIXTURE_OUTPUT
    printf '%s\n' "$r_output" >"$fixture/expansion/resume.txt"
    [ "$FIXTURE_RC" = 0 ] ||
        fail "g: the re-driven continuation failed: $FIXTURE_RC:" "$fixture/expansion/resume.txt"
    [ "$(rr2_scalar outcome <<<"$r_output")" = success ] ||
        fail "g: the re-driven run's outcome is not success: $(rr2_scalar outcome <<<"$r_output")"
    [ "$(rr2_scalar order <<<"$r_output")" = 'c1 c2' ] ||
        fail "g: the continuation re-expanded to [$(rr2_scalar order <<<"$r_output")], want [c1 c2] (same remaining set — no growth, no upstream x)"
    [ -z "$(rr2_remaining <<<"$r_output")" ] ||
        fail "g: the resumed run left rows: $(rr2_remaining <<<"$r_output" | paste -sd' ' -)"

    printf 'consumer expansion (synthetic chain) fixture: PASS (2-hop chain, cross-group consumer, dry-run plan, idempotent continuation)\n'
)

# ─── 7. consumer expansion ORDER: diamond, duplicate seed, tip alone ────────
(
    set -euo pipefail

    ws="$fixture/expansion-order/ws"
    make_workspace "$ws" 1 2 low
    add_package "$ws" d "$gsa_meta_any" misc
    add_package "$ws" m1 "$gsa_meta_any" misc
    add_package "$ws" m2 "$gsa_meta_any" misc
    add_package "$ws" top "$gsa_meta_any" misc
    set_topology_record "$ws" m1 misc 'd'
    set_topology_record "$ws" m2 misc 'd'
    set_topology_record "$ws" top misc 'm1,m2'
    # The diamond is INSTALLED (§C.3 amendment 2026-11-20): expansion is
    # intersected with the installed world.
    fixture_installed "$fixture/expansion-order" d m1 m2 top
    export GSA_STATE_DIR="$fixture/expansion-order/state"
    fixture_owners "$GSA_STATE_DIR"
    export PATH="$fixture/expansion-order/bin:$ws/bin:$PATH"
    edges="$fixture/expansion-order/edges"
    printf 'm1 d\nm2 d\ntop m1\ntop m2\n' >"$edges"

    # the diamond expands to exactly four rows: d first, top last, and the
    # two independent middle consumers in record order (m1's record lists d
    # before m2's record does — the tie-break is the expansion order)
    diamond_expected=$( { printf 'd\n'; consumers_closure "$edges" d; } | sort)
    run_engine "$ws" -Sl d
    [ "$FIXTURE_RC" = 0 ] || fail "a: listing of bare d failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | sort)" = "$diamond_expected" ] ||
        fail "a: bare d selected [$(listing_rows <<<"$FIXTURE_OUTPUT" | sort | tr '\n' ' ')], want [$(printf '%s' "$diamond_expected" | tr '\n' ' ')]"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'd m1 m2 top ' ] ||
        fail "a: bare d listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want [d m1 m2 top] (diamond in build order, record-order tie-break)"

    # the same package seeded twice is one selection: identical rows, no
    # doubled member (this is what a misaligned key/name queue would break)
    run_engine "$ws" -Sl d d
    [ "$FIXTURE_RC" = 0 ] || fail "b: listing of d d failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'd m1 m2 top ' ] ||
        fail "b: d d listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want the same [d m1 m2 top] (duplicate seed is idempotent)"

    # the diamond tip seeded alone stays one row — nothing consumes top, and
    # the upstream diamond is never pulled in (prerequisites never expand)
    run_engine "$ws" -Sl top
    [ "$FIXTURE_RC" = 0 ] || fail "c: listing of bare top failed: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = top ] ||
        fail "c: bare top listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want exactly [top] (upstream is never expanded)"

    printf 'consumer expansion order fixture: PASS (diamond, record-order tie-break, duplicate seed)\n'
)

# ─── 8. the frozen oracle parses (the root shim retired at the split) ──────
# The fish ENGINE lives under tests/assets/ as the frozen differential oracle:
# the fixtures' fish-only deviation sections run a copy of it, so it must keep
# parsing. Its retirement shim (`build-all.fish` at the repository root) was
# deleted with the recipe split — one release past its 2026-10-14 window — and
# nothing here may resurrect it.
(
    set -euo pipefail

    fish -n "$gsa_repo_root/tests/assets/build-all.fish" ||
        fail "the frozen fish oracle no longer parses (tests/assets/build-all.fish)"
    fish -n "$gsa_repo_root/tests/assets/lib/sources.fish" ||
        fail "the frozen oracle's lib/sources.fish no longer parses"
    fish -n "$gsa_repo_root/tests/assets/lib/audit.fish" ||
        fail "the frozen oracle's lib/audit.fish no longer parses"
    [ ! -e "$gsa_repo_root/build-all.fish" ] ||
        fail "the retired root shim is back (build-all.fish) — it must stay deleted"

    printf 'retired-engine surface fixture: PASS (frozen oracle parses, root shim gone)\n'
)

# ─── 9. the snapshot alias: a `#commit=` pin IS the snapshot name ──────────
# The recipe keeps its `-git` identity everywhere (ids, dirs, pkgnames,
# provides, topology); `<id>-snapshot` is an INPUT spelling only. Derived from
# the source ref, so the alias needs no topology vocabulary and no per-recipe
# opt-in, and a refusal names the ref the recipe actually tracks. A real id
# ending in `-snapshot` (`gcc-snapshot` in the recipe tree) is resolved by
# exact-id lookup before the alias can see it.
(
    set -euo pipefail

    ws="$fixture/snapshot/ws"
    state="$fixture/snapshot/state"
    make_workspace "$ws" 1 1 low
    # an empty GSA_CONF: the auto-read config layers must never steer a fixture
    conf="$fixture/snapshot/gsa.conf"
    : >"$conf"
    add_package "$ws" pinned-git "$gsa_meta_any
source=('git+https://example.invalid/pinned.git#commit=0123456789abcdef0123456789abcdef01234567')"
    add_package "$ws" floating-git "$gsa_meta_any
source=('git+https://example.invalid/floating.git')"
    add_package "$ws" branch-git "$gsa_meta_any
source=('git+https://example.invalid/branch.git#branch=main')"
    add_package "$ws" tag-git "$gsa_meta_any
source=('git+https://example.invalid/tag.git#tag=v1.0')"
    add_package "$ws" tarball "$gsa_meta_any
source=('https://example.invalid/tarball-1.0.tar.gz')"
    add_package "$ws" tool-snapshot "$gsa_meta_any
source=('https://example.invalid/tool.tar.gz')"

    # a. a pinned recipe resolves through its snapshot name, and the listing
    # carries the TRUE id — a record must never misname what it installed.
    GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -Sl pinned-git-snapshot
    [ "$FIXTURE_RC" = 0 ] ||
        fail "a: a pinned recipe's snapshot name must resolve (rc=$FIXTURE_RC): $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = pinned-git ] ||
        fail "a: the alias listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')], want the true id [pinned-git]"
    grep -F "'pinned-git-snapshot'" <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "a: the substitution is not announced outside the listing rows: $FIXTURE_OUTPUT"

    # b. the alias reaches the BUILD path: the plan/record print the true id,
    # `selection-source` echoes the input spelling, and the continuation
    # replays the resolved id (never the alias).
    GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -B --dry-run pinned-git-snapshot
    [ "$FIXTURE_RC" = 0 ] || fail "b: dry run through the alias failed: $FIXTURE_OUTPUT"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "b: the alias dry-run record is not strict format: 2: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = pinned-git ] ||
        fail "b: dry-run order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want [pinned-git] (the true id)"
    [ "$(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT")" = 'sets=pinned-git-snapshot leaf=no range=-' ] ||
        fail "b: selection-source is [$(rr2_scalar selection-source <<<"$FIXTURE_OUTPUT")] — the input spelling is echoed"
    [[ $(rr2_continuation command <<<"$FIXTURE_OUTPUT") != *'-snapshot'* ]] ||
        fail "b: the continuation replays the alias instead of the resolved id: $(rr2_continuation command <<<"$FIXTURE_OUTPUT")"
    [[ $(rr2_continuation command <<<"$FIXTURE_OUTPUT") == *' pinned-git' ]] ||
        fail "b: the continuation does not end with the true id: $(rr2_continuation command <<<"$FIXTURE_OUTPUT")"

    # c-e. a recipe that is NOT pinned refuses, naming itself and the ref it
    # tracks (rc 2, usage class — never a silent empty selection).
    for base in floating-git branch-git tag-git; do
        case $base in
            floating-git) ref='the VCS default ref' ;;
            branch-git) ref='#branch=main' ;;
            tag-git) ref='#tag=v1.0' ;;
        esac
        GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -Sl "$base-snapshot" || true
        [ "$FIXTURE_RC" = 2 ] ||
            fail "c: '$base-snapshot' must be a usage error (rc 2), got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        grep -F "'$base' is not a snapshot" <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "c: the refusal must name '$base' as a non-snapshot: $FIXTURE_OUTPUT"
        grep -F "$ref" <<<"$FIXTURE_OUTPUT" >/dev/null ||
            fail "c: the refusal must name the ref it tracks ($ref): $FIXTURE_OUTPUT"
    done

    # f. a recipe with no VCS source is not a snapshot either (a tarball
    # release is an exact input, not a moving ref).
    GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -Sl tarball-snapshot || true
    [ "$FIXTURE_RC" = 2 ] || fail "f: 'tarball-snapshot' must be rc 2, got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    grep -F "'tarball' is not a snapshot" <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "f: the refusal must name 'tarball' as a non-snapshot: $FIXTURE_OUTPUT"
    grep -F 'no VCS source' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "f: the refusal must say the recipe has no VCS source: $FIXTURE_OUTPUT"

    # g. a REAL id ending in -snapshot wins over the alias (the tree's
    # `gcc-snapshot` is the live instance; here a synthetic one pins it).
    GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -Sl tool-snapshot
    [ "$FIXTURE_RC" = 0 ] || fail "g: the real id 'tool-snapshot' must resolve, got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT")" = tool-snapshot ] ||
        fail "g: exact-id lookup must win over the suffix: listed [$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')]"

    # h. a snapshot spelling with no base recipe stays the ordinary unknown
    # reference (nearest candidates), never a snapshot refusal.
    GSA_CONF="$conf" GSA_STATE_DIR="$state" run_engine "$ws" -Sl nosuch-git-snapshot || true
    [ "$FIXTURE_RC" = 2 ] || fail "h: an unresolvable snapshot name must be rc 2, got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    grep -F "unknown reference 'nosuch-git-snapshot'" <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "h: the unknown reference must be reported by name: $FIXTURE_OUTPUT"
    if grep -F 'is not a snapshot' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "h: a missing base recipe is an unknown reference, not a snapshot refusal: $FIXTURE_OUTPUT"
    fi

    printf 'snapshot alias fixture: PASS (pinned resolves, four refusals name the ref, real id wins)\n'
)

# ─── 10. a MISSING build-order prerequisite joins the selection ─────────────
# Owner decision 2026-11-11: `-S app` planned `ok` and then died in makepkg's
# "Missing dependencies" for a prerequisite nobody selected. The expansion is
# MISSING-only — an installed prerequisite is neither added nor rebuilt — and
# `--leaf` still builds exactly what was named. The dry run reads the same
# installed DB as the run, so the plan shows the additions it would build.
(
    set -euo pipefail

    ws="$fixture/prereq/ws"
    state="$fixture/prereq/state"
    make_workspace "$ws" 1 1 low
    add_package "$ws" lib "$gsa_meta_any" git
    add_package "$ws" app "$gsa_meta_any" app
    set_topology_record "$ws" app app 'lib'
    stub_makepkg "$ws"

    # The fabricated installed DB behind `pacman-conf DBPath`: the engine
    # must judge this machine's installed set, never the host's local DB.
    db="$fixture/prereq/db"
    mkdir -p "$fixture/prereq/bin"
    cat >"$fixture/prereq/bin/pacman-conf" <<'EOF'
#!/usr/bin/env bash
set -u
if [ "${1:-}" = DBPath ]; then
    printf '%s\n' "${GSA_FAKE_DB_PATH:?}"
    exit 0
fi
exit 1
EOF
    chmod +x "$fixture/prereq/bin/pacman-conf"
    export GSA_FAKE_DB_PATH="$db"
    export PATH="$fixture/prereq/bin:$ws/bin:$PATH"
    export GSA_STATE_DIR="$state"

    # db_install NAME — one fabricated local-DB entry for NAME (the shape
    # crates/gsa-install/src/localdb.rs reads: `<db>/local/<name>-<ver>/desc`).
    db_install() {
        local dir="$db/local/$1-1-1"
        mkdir -p "$dir"
        {
            printf '%%NAME%%\n%s\n\n' "$1"
            printf '%%VERSION%%\n1-1\n\n'
            printf '%%BASE%%\n%s\n' "$1"
        } >"$dir/desc"
        printf '%%FILES%%\n' >"$dir/files"
    }

    # a. an EMPTY installed DB: the plan carries the prerequisite first and
    # says it added it — the dry run shows what the run would build.
    rm -rf "$db"
    run_engine "$ws" -B --dry-run app
    [ "$FIXTURE_RC" = 0 ] || fail "a: dry run of a prerequisite-owning selection failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'lib app' ] ||
        fail "a: dry-run order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want [lib app] (the missing prerequisite joins before its consumer)"
    [ "$(rr2_plan lib plan <<<"$FIXTURE_OUTPUT")" = build ] ||
        fail "a: the added prerequisite has no build row: $(rr2_plan lib <<<"$FIXTURE_OUTPUT" 2>&1)"
    [ "$(rr2_plan app plan <<<"$FIXTURE_OUTPUT")" = build ] ||
        fail "a: the selected recipe is not planned as a build: $(rr2_plan app <<<"$FIXTURE_OUTPUT" 2>&1)"
    grep -F 'note: added build-order prerequisite lib (not installed)' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "a: the addition is not announced by name and reason: $FIXTURE_OUTPUT"
    if grep < <(find "$ws/packages" -name '*.pkg.tar.zst' -print -quit) -q .; then
        fail "a: --dry-run built an archive (it must never build)"
    fi

    # b. an INSTALLED prerequisite is never added and never rebuilt.
    db_install lib
    run_engine "$ws" -B --dry-run app
    [ "$FIXTURE_RC" = 0 ] || fail "b: dry run with an installed prerequisite failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = app ] ||
        fail "b: dry-run order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want exactly [app] (an installed prerequisite is never added)"
    if rr2_plan lib plan <<<"$FIXTURE_OUTPUT" >/dev/null 2>&1; then
        fail "b: the installed prerequisite got a plan row (it must never be rebuilt): $(rr2_plan lib <<<"$FIXTURE_OUTPUT")"
    fi
    if grep -F 'added build-order prerequisite' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "b: an installed prerequisite still produced the addition note: $FIXTURE_OUTPUT"
    fi

    # c. `--leaf` builds exactly what was named, missing prerequisite or not.
    rm -rf "$db"
    run_engine "$ws" -B --dry-run --leaf app
    [ "$FIXTURE_RC" = 0 ] || fail "c: --leaf dry run failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = app ] ||
        fail "c: --leaf order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want exactly [app] (the absence of expansion IS the flag, §H.2)"
    if grep -F 'added build-order prerequisite' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "c: --leaf produced the addition note: $FIXTURE_OUTPUT"
    fi

    # d. the RUN path, not only the plan: with the DB empty again, the real
    # build dispatches the prerequisite first and both succeed.
    rm -rf "$db"
    run_engine "$ws" -B --intensity low app
    [ "$FIXTURE_RC" = 0 ] || fail "d: the run of a prerequisite-owning selection failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'lib app' ] ||
        fail "d: the run recorded order [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want [lib app]"
    for pkg in lib app; do
        [ "$(rr2_outcome "$pkg" status <<<"$FIXTURE_OUTPUT")" = succeeded ] ||
            fail "d: $pkg did not succeed: $(rr2_outcome "$pkg" <<<"$FIXTURE_OUTPUT")"
    done
    grep -F 'note: added build-order prerequisite lib (not installed)' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "d: the run did not announce the addition: $FIXTURE_OUTPUT"
    # e. the FETCH run reads the same selection rule: `-Sw` is the verb that
    # runs before a disconnect, so a prerequisite whose sources are never
    # fetched is the same failure one step later.
    rm -rf "$db"
    run_engine "$ws" -Sw --dry-run app
    [ "$FIXTURE_RC" = 0 ] || fail "e: the fetch plan failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'lib app' ] ||
        fail "e: the fetch plan order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want [lib app]"
    grep -F 'note: added build-order prerequisite lib (not installed)' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "e: the fetch plan did not announce the addition: $FIXTURE_OUTPUT"
    run_engine "$ws" -Sw --dry-run --leaf app
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = app ] ||
        fail "e: a leaf fetch must fetch exactly the named recipes: $(rr2_scalar order <<<"$FIXTURE_OUTPUT")"
    # f. an UNREADABLE installed DB cannot answer "what is missing", so the
    # fetch refuses instead of fetching a set the build will not reproduce
    # (rule 71: an unreadable file is never read as an absent one).
    : >"$fixture/prereq/db-not-a-dir"
    export GSA_FAKE_DB_PATH="$fixture/prereq/db-not-a-dir"
    run_engine "$ws" -Sw --dry-run app
    [ "$FIXTURE_RC" = 3 ] ||
        fail "f: an unreadable installed DB must refuse the fetch (rc 3), got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    grep -F 'cannot read' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "f: the refusal must name the unreadable database: $FIXTURE_OUTPUT"
    if grep -F 'added build-order prerequisite' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "f: an unreadable DB was guessed past (a prerequisite was added anyway): $FIXTURE_OUTPUT"
    fi
    export GSA_FAKE_DB_PATH="$db"

    # g. R2-juno-5: `-Sl` is the ONLY surface an operator has before a run,
    # so a listing that showed ONE package where a run of the same argv
    # fetched thirty-four is a plan/run disagreement. The ROWS stay the
    # selection as given (§C.3) and the footer NAMES what a run would add.
    rm -rf "$db"
    run_engine "$ws" -Sl app
    [ "$FIXTURE_RC" = 0 ] || fail "g: the listing failed: $FIXTURE_OUTPUT"
    listing=$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')
    [ "$listing" = 'app ' ] ||
        fail "g: -Sl rows are the selection as given, got [$listing]: $FIXTURE_OUTPUT"
    grep -F 'Also fetches/builds on a run (1 missing build-order prerequisite(s)): lib' \
        <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "g: the listing footer must name what a run adds: $FIXTURE_OUTPUT"
    # the installed case is unchanged: nothing is added, nothing is named
    db_install lib
    run_engine "$ws" -Sl app
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'app ' ] ||
        fail "g: an installed prerequisite entered the listing: $FIXTURE_OUTPUT"
    if grep -F 'Also fetches/builds on a run' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "g: a listing with no addition named one: $FIXTURE_OUTPUT"
    fi
    # an unreadable DB cannot answer "what is missing": the listing shows the
    # selection as GIVEN and names the refusal a run would make (rule 71).
    : >"$fixture/prereq/db-not-a-dir"
    export GSA_FAKE_DB_PATH="$fixture/prereq/db-not-a-dir"
    run_engine "$ws" -Sl app
    [ "$FIXTURE_RC" = 0 ] ||
        fail "g: a listing must not refuse on an unreadable DB, got rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
    [ "$(listing_rows <<<"$FIXTURE_OUTPUT" | tr '\n' ' ')" = 'app ' ] ||
        fail "g: an unreadable DB was guessed past: $FIXTURE_OUTPUT"
    grep -F 'a run of this selection refuses' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "g: an unreadable DB must be named, not silently ignored: $FIXTURE_OUTPUT"
    export GSA_FAKE_DB_PATH="$db"

    # h. R2-juno-5: the summary splits the NAMED selection from the
    # prerequisites the run added, so a failure in somebody else's package is
    # never read as the operator's own. Both recipes get a plain-URL source so
    # they are FETCH candidates, and the stub makepkg's `--verifysource` half
    # fails for `lib` only.
    rm -rf "$db"
    for id in lib app; do
        printf "pkgver=1.0.0\npkgrel=1\narch=(any)\nsource=('https://example.invalid/%s-1.0.0.tar.gz')\nsha256sums=('SKIP')\n" "$id" \
            >"$ws/packages/$id/PKGBUILD"
        printf "source = https://example.invalid/%s-1.0.0.tar.gz\n" "$id" >>"$ws/packages/$id/.SRCINFO"
    done
    cat >"$ws/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -u
for a in "$@"; do
    if [ "$a" = "--verifysource" ]; then
        case "$PWD" in
        */lib)
            printf '==> Retrieving sources...\n'
            printf '  -> Found lib-1.0.0.tar.gz\n'
            printf '==> Validating source files with sha256sums...\n'
            printf '    lib-1.0.0.tar.gz ... FAILED\n'
            exit 1
            ;;
        esac
        exit 0
    fi
done
exit 0
EOF
    chmod +x "$ws/bin/makepkg"
    export GSA_FAKE_DB_PATH="$db"
    run_engine "$ws" -Sw app
    [ "$FIXTURE_RC" = 4 ] ||
        fail "h: the prerequisite's fetch failure is rc 4, got $FIXTURE_RC: $FIXTURE_OUTPUT"
    # the machine tally splits the two populations (captured output is the
    # machine vocabulary, §L.9): the failure count is the run's, the NAMED
    # count is what the operator asked for.
    grep -F 'WARNING fetch-run packages=2 fetched=1 failed=1 skipped=0 named=1 added=1' \
        <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "h: the tally must split the named selection from the additions: $FIXTURE_OUTPUT"
    # and the failure is attributed, by name, to the ADDED prerequisite
    grep -F 'lib failed 0 verify-failed' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "h: the added prerequisite's failed row is missing: $FIXTURE_OUTPUT"
    grep -F 'app ok' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "h: the NAMED recipe must still fetch clean: $FIXTURE_OUTPUT"
    # the contradiction is gone: a fetch run's row is its WORK, so no line
    # calls it advisory while the run exits non-zero on it.
    if grep -F 'advisory' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "h: a fetch verdict is not advisory on a fetch run: $FIXTURE_OUTPUT"
    fi
    grep -F 'a later build retries the fetch' <<<"$FIXTURE_OUTPUT" >/dev/null ||
        fail "h: the warning must still say what a later build does: $FIXTURE_OUTPUT"

    # i. the installed boundary STOPS the traversal (§C.3: an installed
    # prerequisite is never added, and its own prerequisites must not be
    # installed on the strength of this expansion). app -> mid (INSTALLED)
    # -> deep (not installed): the plan is exactly [app], not [deep app].
    add_package "$ws" mid "$gsa_meta_any" git
    add_package "$ws" deep "$gsa_meta_any" git
    set_topology_record "$ws" mid git 'deep'
    set_topology_record "$ws" deep git ''
    set_topology_record "$ws" app app 'mid'
    rm -rf "$db"
    db_install mid
    run_engine "$ws" -B --dry-run app
    [ "$FIXTURE_RC" = 0 ] || fail "i: dry run through an installed prerequisite failed: $FIXTURE_OUTPUT"
    [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = app ] ||
        fail "i: dry-run order is [$(rr2_scalar order <<<"$FIXTURE_OUTPUT")], want exactly [app] (an installed prerequisite stops the traversal)"
    if rr2_plan deep plan <<<"$FIXTURE_OUTPUT" >/dev/null 2>&1; then
        fail "i: a prerequisite of an INSTALLED prerequisite was added: $(rr2_plan deep <<<"$FIXTURE_OUTPUT")"
    fi
    if grep -F 'added build-order prerequisite' <<<"$FIXTURE_OUTPUT" >/dev/null; then
        fail "i: an installed boundary still produced an addition note: $FIXTURE_OUTPUT"
    fi

    printf 'missing prerequisite fixture: PASS (missing joins before its consumer, installed stops the traversal, --leaf exact, listing and summary agree)\n'
)
