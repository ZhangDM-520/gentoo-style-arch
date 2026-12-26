#!/usr/bin/env bash
set -euo pipefail

# tests/gsa-fetch-v2.sh — Phase-4 fetch-ahead of the NATIVE engine (`gsa`,
# docs/design/gsa-contract.md §B.4 `-Sw`, §B.8 `--prefetch-ahead`/`--no-prefetch`,
# §D.1 `--fetch-job`, docs/adr/0004-prefetch-advisory.md). Everything here
# is synthetic: `$TMPDIR` workspaces, a stub `makepkg` on PATH whose
# `--verifysource` half is the fetch oracle and whose other half is the
# build oracle — no network, no pacman call, no sudo, no host state.
# Expectations are DERIVED from the stub event log and the run records the
# runs produced (rule 25(j) / contract §L.3) — never from pinned counts.
#
# Pinned here (twelve ( subshell ) sections, one per scenario; run one alone
# with GSA_FETCH_V2_ONLY=<letter>):
#   a. fetch-ahead-while-compiling: an upcoming recipe's `--verifysource`
#      starts and ends while an earlier recipe is still compiling (stub
#      clocks), and the run's fate is unchanged.
#   b. flaky-host advisory: the first prefetch attempt fails and the retry
#      recovers (`ok retry-ok`, warning-class) — the run still exits 0, the
#      run-record row stays `succeeded ok`, `$STATE_DIR/prefetch.log` names
#      the failure, and the `prefetch-warnings: 1` scalar counts it (owner
#      decision 5: never rows, never a format bump).
#   c. window bound: `--prefetch-ahead 2` over a five-package chain — at
#      most 2 packages are ever fetched-but-not-started (reaching 2), and
#      the continuation mirrors `--prefetch-ahead 2`.
#   d. skipped packages are never prefetched: a pure-VCS recipe and a
#      local-source-only recipe produce ZERO `--verifysource` spawns (and
#      never re-spawn), while the plain-URL sibling fetches exactly once.
#   e. `gsa -Sw` verdict rows and record: `skipped vcs-only` for the
#      pure-VCS recipe, `ok` for the mixed and plain ones (the mixed recipe
#      IS prefetched in v1), plan rows `skip <reason>`/`fetch`, outcome rows
#      `succeeded` — plus the `--dry-run` plan (`never-started dry-run`,
#      continuation mirrors `--dry-run`, nothing fetched).
#   f. quarantine-retry (owner decision 4): a pinned-bad cached file is
#      renamed `<name>.gsa-bad-<ts>` and the one retry re-fetches — exactly
#      2 attempts, verdict `ok quarantined-retry-ok`, nothing left at the
#      final name.
#   h. source claims the fetch run must not paper over: a declared local
#      source that is ABSENT fails the run (`failed local-source-missing`,
#      rc 4, zero spawns, no silent `skipped`), a REMOTE source pinned
#      `SKIP` is `ok unverified-sums` with a warning (fetched, never
#      verified), and a local source that exists stays a routine
#      `not-a-candidate` skip (blind-review 2026-11-11).
#   g. operator surface: `gsa --help` names both fetch-ahead flags (§L.1)
#      and hides `--fetch-job`; `--no-prefetch` fetches nothing and prints
#      no `prefetch-warnings` scalar; the `--fetch-job` seam publishes its
#      typed result row (§D.1); pacman/sudo stub logs stay EMPTY everywhere.
#   i. `-Sw` takes the modifiers it uses (`--toolchain` reaches the
#      composite) and its deferral refusal names the verb's own set.
#   j. a SIGNATURE failure is never read as a checksum failure (R2-juno-4):
#      makepkg's stage headers separate the two classes, a payload whose
#      checksum PASSED is never quarantined, a key-trust problem is not
#      retried, and the refusal names the class, the key and the remedy.
#   k. the disk floor is ONE decision (R2-juno-6): a paused fetch is planned
#      `skip disk-floor`, recorded `deferred disk-floor` (never `succeeded` —
#      nothing happened), counted apart from a routine skip in the tally, and
#      the run is a deferral (rc 5) that keeps the package in `remaining:`.
#   l. a satisfied floor renders the OLD tally byte-for-byte: the `deferred`
#      key is additive (§L.2), so no consumer of `fetch-run` breaks on it.
#
# House conventions: `( subshell )` sections (each an isolated scenario with
# its own workspace), inline oracle stubs (§D.2), `fail()` prefixes, and
# tests/lib/rr-v2.bash's `format: 2` parser + run_engine with
# GSA_TEST_ENGINE=gsa.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-fetch-v2.XXXXXX")
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# fail_out MESSAGE — fail with the captured engine output as the evidence.
fail_out() {
    printf '%s\n' "$1" >&2
    printf '%s\n' "$FIXTURE_OUTPUT" | sed 's/^/    /' >&2
    exit 1
}

# Section filter: GSA_FETCH_V2_ONLY=<letter> runs exactly one section.
want() { [ -z "${GSA_FETCH_V2_ONLY:-}" ] || [ "${GSA_FETCH_V2_ONLY}" = "$1" ]; }

# ─── Stub-knob vocabulary (§D.2: declared here in the change that adds them) ─
rr2_stub_knob GSA_FAKE_FETCH_LOG "gsa-fetch-v2 makepkg stub: FETCH/BUILD event log with nanosecond clocks (plus its per-package attempt counters)"
rr2_stub_knob GSA_FAKE_FETCH_FLAKY "gsa-fetch-v2 makepkg stub: package whose first --verifysource attempt fails and whose retry succeeds"
rr2_stub_knob GSA_FAKE_FETCH_BADFILE "gsa-fetch-v2 makepkg stub: package whose first --verifysource reports 'bad.tar.gz ... FAILED' and whose retry succeeds"
rr2_stub_knob GSA_FAKE_FETCH_BADKEY "gsa-fetch-v2 makepkg stub: package whose --verifysource fails a PGP signature whose key the keyring lacks (makepkg's two-stage report, checksums PASSED)"
# GSA_FAKE_SUDO_LOG (sudo stub: argv log) and GSA_FAKE_PACMAN_LOG (trivial
# pacman stub: argv log) are the shared vocabulary's knobs — declared there,
# used here.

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

# ─── Oracle stubs (inline: §D.2 keeps oracles in the fixture that gives them
# meaning) ──────────────────────────────────────────────────────────────────

# write_fetch_makepkg DIR — the makepkg oracle. `--verifysource` is the
# FETCH half (owner decision 2's only fetch engine): FETCH_START/FETCH_END
# event lines with nanosecond clocks into $GSA_FAKE_FETCH_LOG, the flaky and
# bad-file knobs scripting the two advisory paths, one attempt counter file
# per package beside the log. Everything else is the BUILD half: BUILD_START
# /BUILD_END clocks and a trivial archive.
write_fetch_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -u
id=$(basename "$PWD")
log="${GSA_FAKE_FETCH_LOG:?}"
if [[ " $* " == *" --verifysource "* ]]; then
    n=$(cat "$log.count.$id" 2>/dev/null || echo 0)
    n=$((n + 1))
    printf '%s\n' "$n" >"$log.count.$id"
    # FETCH_CONF records the engine-owned makepkg composite the engine handed
    # `--verifysource` (§B.11): the FAMILY picks it, so the row is what proves
    # `--toolchain` reaches a fetch run (I1-ren-2). A distinct $1 kind keeps
    # every other parser in this fixture reading the same lines as before.
    conf=$(printf '%s\n' "$@" | awk 'p { print; exit } $0 == "--config" { p = 1 }')
    printf 'FETCH_CONF %s %s\n' "$id" "${conf:--}" >>"$log"
    printf 'FETCH_START %s %s\n' "$id" "$(date +%s%N)" >>"$log"
    if [[ ${GSA_FAKE_FETCH_FLAKY:-} == "$id" && $n -eq 1 ]]; then
        printf 'stub flake: attempt %s failed\n' "$n" >&2
        printf 'FETCH_END %s %s\n' "$id" "$(date +%s%N)" >>"$log"
        exit 1
    fi
    if [[ ${GSA_FAKE_FETCH_BADFILE:-} == "$id" && $n -eq 1 ]]; then
        printf '    bad.tar.gz ... FAILED\n' >&2
        printf 'FETCH_END %s %s\n' "$id" "$(date +%s%N)" >>"$log"
        exit 1
    fi
    if [[ ${GSA_FAKE_FETCH_BADKEY:-} == "$id" ]]; then
        # makepkg's real two-stage report (verify_checksum.sh then
        # verify_signature.sh, integrity.sh:42-43): the checksum stage PASSES
        # the payload and SKIPS the signature, then the signature stage blames
        # the payload for a key the keyring does not hold. This is the
        # R2-juno-4 shape verbatim.
        printf '==> Validating source files with sha256sums...\n' >&2
        printf '    good.tar.gz ... Passed\n' >&2
        printf '    good.tar.gz.asc ... Skipped\n' >&2
        printf '==> Verifying source file signatures with gpg...\n' >&2
        printf '    good.tar.gz ... FAILED (unknown public key 6909546B2C52EC2D)\n' >&2
        printf '==> ERROR: One or more PGP signatures could not be verified!\n' >&2
        printf 'FETCH_END %s %s\n' "$id" "$(date +%s%N)" >>"$log"
        exit 1
    fi
    printf 'FETCH_END %s %s\n' "$id" "$(date +%s%N)" >>"$log"
    exit 0
fi
printf 'BUILD_START %s %s\n' "$id" "$(date +%s%N)" >>"$log"
printf 'BUILD_CACHE %s %s\n' "$id" "${PKGDEST:-}" >>"$log"
sleep "${GSA_FAKE_BUILD_SECONDS:-0}"
printf 'BUILD_END %s %s\n' "$id" "$(date +%s%N)" >>"$log"
: >"$PWD/$id-1.0.0-1-any.pkg.tar.zst"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# write_log_sudo DIR — the sudo passthrough stub with an argv log (a fetch
# run never escalates; the log is the evidence).
write_log_sudo() {
    cat >"$1/bin/sudo" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'sudo %s\n' "$*" >>"${GSA_FAKE_SUDO_LOG:?}"
args=()
for a in "$@"; do
    case $a in
    -n | -v | --preserve-env | --preserve-env=* | --) ;;
    *) args+=("$a") ;;
    esac
done
((${#args[@]})) || exit 0
exec "${args[@]}"
EOF
    chmod +x "$1/bin/sudo"
}

# write_log_pacman DIR — the pacman stub that only records (a fetch run
# never transacts; a build run here has no install step).
write_log_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
exit 0
EOF
    chmod +x "$1/bin/pacman"
}

# fetch_ws DIR — one synthetic workspace with the three stubs on PATH, the
# shared source cache under the workspace (SRCDEST: env wins in the fetch
# engine's lookup) and zero retry delay (fixture speed; the policy under
# test is the ATTEMPT count and the advisory, not the sleep).
fetch_ws() {
    local ws=$1
    make_workspace "$ws" 1 1 low
    write_fetch_makepkg "$ws"
    write_log_sudo "$ws"
    write_log_pacman "$ws"
    mkdir -p "$ws/srcdest"
    export PATH="$ws/bin:$PATH"
    # The ENGINE owns SRCDEST now (§B.11): it reads the `srcdest` key from its
    # own config and no longer honours the environment rung, so the fixture
    # hands it a hermetic config directory. The shell variable stays for the
    # stub-side writes the assertions inspect.
    export SRCDEST="$ws/srcdest"
    export GSA_CONF_DIR="$fixture/conf"
    mkdir -p "$GSA_CONF_DIR"
    printf 'srcdest = %s\n' "$ws/srcdest" >"$GSA_CONF_DIR/gsa.conf"
    export GSA_FAKE_FETCH_LOG="$ws/fetch.log"
    export GSA_FAKE_PACMAN_LOG="$ws/pacman.log"
    export GSA_FAKE_SUDO_LOG="$ws/sudo.log"
    export _GSA_FETCH_RETRY_S=0
}

# fetch_attempts PKG — how many `--verifysource` spawns the stub saw.
fetch_attempts() {
    awk -v id="$1" '$1 == "FETCH_START" && $2 == id { n++ } END { print n + 0 }' "$GSA_FAKE_FETCH_LOG"
}

# event_ts KIND PKG — the stub clock of one event (empty when absent).
event_ts() {
    awk -v kind="$1" -v id="$2" '$1 == kind && $2 == id { print $3; exit }' "$GSA_FAKE_FETCH_LOG"
}

# Build-child clock skew (2026-10-17 open item, resolved 2026-10-30): the
# engine frees a prefetch-window slot at lane DISPATCH (its `Started`
# state — the spawned lane cannot be taken back, so that is the disk-
# exposure boundary), while these stub clocks only observe the build CHILD
# logging BUILD_START ~0.5–1 ms later. Under load an instant fetch fits in
# that gap and strict log ordering flakes (measured: FETCH_END 405 µs
# before BUILD_START). The pins therefore order BUILD_* clocks 50 ms EARLY
# — spawn-lag noise, three orders under the fixture's 2 s builds: a real
# window overshoot spans until the next BUILD_START and still fires.
build_lag_ns=50000000

# assert_no_transactions WHAT — fetch-ahead never transacts. The toolchain
# preflight's read-only `pacman -Q rust-git` probe runs on every build-family
# run (2026-10-14, the probe-gating decision) and is tolerated here; what must
# stay absent is any TRANSACTION or any other pacman call.
assert_no_transactions() {
    if grep < <(grep -v '^pacman -Q rust-git$' "$GSA_FAKE_PACMAN_LOG" 2>/dev/null) -q .; then
        fail "$1: the pacman stub logged a call beyond the rust-git probe:" "$GSA_FAKE_PACMAN_LOG"
    fi
    [ ! -s "$GSA_FAKE_SUDO_LOG" ] || fail "$1: the sudo stub log must stay empty:" "$GSA_FAKE_SUDO_LOG"
}

# assert_verdict_row PKG VERDICT REASON WHAT — one `-Sw` verdict row
# (`<pkg> <verdict> <dur> <reason…>`, §D.1's own vocabulary on stdout).
assert_verdict_row() {
    vgrep "$FIXTURE_OUTPUT" -Eq "^$1 $2 [0-9]+ $3$" \
        || fail "$4: want verdict row '$1 $2 <dur> $3' (§D.1), got:
$FIXTURE_OUTPUT"
}

# max_fetched_unstarted — the window-bound measurement (docs/plans/plan.md §2.1): the
# largest number of packages that were fetched (FETCH_END) and had not yet
# started compiling (BUILD_START) at any one instant, from the stub clocks.
# BUILD_START clocks are ordered build_lag_ns early (see above).
max_fetched_unstarted() {
    awk -v lag="$build_lag_ns" '
        $1 == "FETCH_END" { printf "%.0f %s %s\n", $3, $1, $2 }
        $1 == "BUILD_START" { printf "%.0f %s %s\n", $3 - lag, $1, $2 }
    ' "$GSA_FAKE_FETCH_LOG" |
        sort -k1,1n | awk '
            $2 == "FETCH_END" && !($3 in open) { open[$3] = 1; n++ }
            $2 == "BUILD_START" && ($3 in open) { delete open[$3]; n-- }
            n > max { max = n }
            END { print max + 0 }'
}

if want a; then
    # ─── a. fetch-ahead-while-compiling (docs/plans/plan.md §2.1) ─────────────────────
    (
        set -euo pipefail
        ws="$fixture/a/ws"
        fetch_ws "$ws"
        add_package "$ws" p1 "$gsa_meta_any"$'\nsource=(https://example.invalid/p1-1.0.0.tar.gz)'
        add_package "$ws" p2 "$gsa_meta_any"$'\nsource=(https://example.invalid/p2-1.0.0.tar.gz)'
        set_topology_record "$ws" p2 git p1
        # The consumer is INSTALLED in a fabricated world (§C.3 amendment
        # 2026-11-20: expansion is intersected with it).
        fixture_installed "$fixture/a" p2
        fixture_owners "$ws/state"
        export PATH="$fixture/a/bin:$PATH"
        export GSA_FAKE_BUILD_SECONDS=2

        export GSA_BUILD_DIR="$fixture/a/stale cache"
        chosen="$fixture/a/chosen cache"
        run_engine "$ws" -B --state-dir "$ws/state" --build-dir "$chosen" p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "a: fetch-ahead must not change the run's fate (rc $FIXTURE_RC):"

        b1=$(event_ts BUILD_START p1)
        e1=$(event_ts BUILD_END p1)
        f2=$(event_ts FETCH_START p2)
        { [ -n "$b1" ] && [ -n "$e1" ] && [ -n "$f2" ]; } \
            || fail "a: missing FETCH/BUILD clocks in the stub log:" "$GSA_FAKE_FETCH_LOG"
        # Order the build clock build_lag_ns early (see build_lag_ns): a
        # spawn-lag tie between the build child's BUILD_START and the fetch
        # child's start is noise, not a fetch racing the compile.
        b1=$((b1 - build_lag_ns))
        [ "$b1" -lt "$f2" ] || fail "a: p2's fetch ($f2) must start while p1 compiles (build start $b1)" "$GSA_FAKE_FETCH_LOG"
        [ "$f2" -lt "$e1" ] || fail "a: p2's fetch ($f2) must start before p1's build ends ($e1)" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts p2)" = 1 ] || fail "a: p2 must fetch exactly once" "$GSA_FAKE_FETCH_LOG"
        missing_cache=()
        grep -qF "BUILD_CACHE p1 $chosen/pkgs" "$GSA_FAKE_FETCH_LOG" \
            || missing_cache+=("the lane did not use the selected cache")
        grep -F 'FETCH_CONF p2 ' "$GSA_FAKE_FETCH_LOG" | grep -qF " $chosen/" \
            || missing_cache+=("the fetch did not use the selected cache")
        if (("${#missing_cache[@]}")); then
            fail "a: ${missing_cache[*]}" "$GSA_FAKE_FETCH_LOG"
        fi

        [ "$(rr2_outcome p1 status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "a: p1 row must succeed:"
        [ "$(rr2_outcome p2 status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "a: p2 row must succeed:"
        [ "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" = 0 ] || fail_out "a: the run succeeds (rc 0):"
        assert_no_transactions a
    )
fi

if want b; then
    # ─── b. flaky-host advisory (docs/plans/plan.md §3.1, owner decision 5) ───────────
    (
        set -euo pipefail
        ws="$fixture/b/ws"
        fetch_ws "$ws"
        add_package "$ws" p1 "$gsa_meta_any"$'\nsource=(https://example.invalid/p1-1.0.0.tar.gz)'
        add_package "$ws" p2 "$gsa_meta_any"$'\nsource=(https://example.invalid/p2-1.0.0.tar.gz)'
        set_topology_record "$ws" p2 git p1
        fixture_installed "$fixture/b" p2
        fixture_owners "$ws/state"
        export PATH="$fixture/b/bin:$PATH"
        export GSA_FAKE_BUILD_SECONDS=2
        export GSA_FAKE_FETCH_FLAKY=p2

        run_engine "$ws" -B --state-dir "$ws/state" p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "b: an advisory prefetch failure never gates the run (rc $FIXTURE_RC):"

        # The lane's own build succeeded — the run-record row is the build's.
        [ "$(rr2_outcome p2 status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "b: p2's build row must succeed:"
        [ "$(rr2_outcome p2 reason <<<"$FIXTURE_OUTPUT")" = ok ] || fail_out "b: p2's build row keeps the build's reason, not the flake:"
        # The advisory: prose section + one warning + the scalar (never rows).
        vgrep "$FIXTURE_OUTPUT" -q 'WARNING prefetch-summary advisory=1 note=lanes_retry_at_build_time' \
            || fail_out "b: the prose prefetch-warning section is missing:"
        vgrep "$FIXTURE_OUTPUT" -q 'WARNING prefetch pkg=p2 verdict=ok reason=retry-ok' \
            || fail_out "b: want the per-warning line for p2:" 
        [ "$(rr2_scalar prefetch-warnings <<<"$FIXTURE_OUTPUT")" = 1 ] \
            || fail_out "b: want prefetch-warnings: 1 (owner decision 5):"
        grep -q 'gsa-fetch: p2: attempt 1 failed' "$ws/state/prefetch.log" \
            || fail "b: prefetch.log must name the failed attempt:" "$ws/state/prefetch.log"
        [ "$(fetch_attempts p2)" = 2 ] || fail "b: the flaky host costs exactly one retry" "$GSA_FAKE_FETCH_LOG"
        assert_no_transactions b
    )
fi

if want c; then
    # ─── c. window bound (docs/plans/plan.md §2.1/§2.3, owner decision 1) ────────────
    (
        set -euo pipefail
        ws="$fixture/c/ws"
        fetch_ws "$ws"
        for n in 1 2 3 4 5; do
            add_package "$ws" "p$n" "$gsa_meta_any"$'\nsource=(https://example.invalid/p'"$n"$'-1.0.0.tar.gz)'
        done
        for n in 2 3 4 5; do
            set_topology_record "$ws" "p$n" git "p$((n - 1))"
        done
        fixture_installed "$fixture/c" p2 p3 p4 p5
        fixture_owners "$ws/state"
        export PATH="$fixture/c/bin:$PATH"
        export GSA_FAKE_BUILD_SECONDS=2

        # A dry run leaves everything remaining, so its continuation carries
        # the command and must mirror the window knob (§H.2). The real run
        # below succeeds completely: nothing remains and the line is omitted.
        run_engine "$ws" -B --dry-run --state-dir "$ws/state" --prefetch-ahead 2 p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "c: the --dry-run plan is rc 0 (rc $FIXTURE_RC):"
        case $(rr2_continuation command <<<"$FIXTURE_OUTPUT") in
        *"--prefetch-ahead 2"*) ;;
        *) fail "c: the plan's continuation must mirror --prefetch-ahead 2" ;;
        esac

        run_engine "$ws" -B --state-dir "$ws/state" --prefetch-ahead 2 p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "c: the run must succeed (rc $FIXTURE_RC):"

        max=$(max_fetched_unstarted)
        [ "$max" -le 2 ] || fail "c: more than 2 fetched-but-unstarted packages at once (max $max)" "$GSA_FAKE_FETCH_LOG"
        [ "$max" = 2 ] || fail "c: the window must actually reach its bound of 2 (max $max)" "$GSA_FAKE_FETCH_LOG"

        if grep -q '^command: ' < <(rr2_continuation <<<"$FIXTURE_OUTPUT"); then
            fail "c: a fully successful run has nothing to replay and omits the command (§H.2): $(rr2_continuation <<<"$FIXTURE_OUTPUT")"
        fi
        assert_no_transactions c
    )
fi

if want d; then
    # ─── d. skipped packages are never prefetched (owner decision 3) ──────
    (
        set -euo pipefail
        ws="$fixture/d/ws"
        fetch_ws "$ws"
        add_package "$ws" decoy "$gsa_meta_any"$'\nsource=(https://example.invalid/decoy-1.0.0.tar.gz)'
        add_package "$ws" p-plain "$gsa_meta_any"$'\nsource=(https://example.invalid/plain-1.0.0.tar.gz)'
        add_package "$ws" p-vcs "$gsa_meta_any"$'\nsource=(git+https://example.invalid/x.git)'
        add_package "$ws" p-local "$gsa_meta_any"$'\nsource=(fix.patch)'
        set_topology_record "$ws" p-plain git decoy
        set_topology_record "$ws" p-vcs git decoy
        set_topology_record "$ws" p-local git decoy
        fixture_installed "$fixture/d" p-plain p-vcs p-local
        fixture_owners "$ws/state"
        export PATH="$fixture/d/bin:$PATH"
        export GSA_FAKE_BUILD_SECONDS=1

        run_engine "$ws" -B --state-dir "$ws/state" decoy
        [ "$FIXTURE_RC" = 0 ] || fail_out "d: the run must succeed (rc $FIXTURE_RC):"

        [ "$(fetch_attempts p-plain)" = 1 ] || fail "d: the plain-URL recipe must prefetch exactly once" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts p-vcs)" = 0 ] || fail "d: the pure-VCS recipe must never be prefetched" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts p-local)" = 0 ] || fail "d: the local-source-only recipe must never be prefetched" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts decoy)" = 0 ] || fail "d: a started recipe must never be prefetched (no fetch races a lane)" "$GSA_FAKE_FETCH_LOG"
        for p in decoy p-plain p-vcs p-local; do
            [ "$(rr2_outcome "$p" status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "d: $p must build:"
        done
        assert_no_transactions d
    )
fi

if want e; then
    # ─── e. `gsa -Sw` verdict rows and record (§B.4/§D.1/§H) ──────────────
    (
        set -euo pipefail
        ws="$fixture/e/ws"
        fetch_ws "$ws"
        add_package "$ws" p-vcs "$gsa_meta_any"$'\nsource=(git+https://example.invalid/x.git)'
        add_package "$ws" p-mixed "$gsa_meta_any"$'\nsource=(https://example.invalid/mixed-1.0.0.tar.gz git+https://example.invalid/y.git)'
        add_package "$ws" p-plain "$gsa_meta_any"$'\nsource=(https://example.invalid/plain-1.0.0.tar.gz)'

        run_engine "$ws" -Sw p-plain p-mixed p-vcs
        [ "$FIXTURE_RC" = 0 ] || fail_out "e: the fetch run must succeed (rc $FIXTURE_RC):"

        [[ "$FIXTURE_OUTPUT" != *':: Fetching sources'* ]] ||
            fail_out "e: captured fetch must use the machine vocabulary:"

        # Verdict rows: own vocabulary on stdout (§D.1).
        assert_verdict_row p-vcs skipped vcs-only e
        assert_verdict_row p-mixed ok ok e
        assert_verdict_row p-plain ok ok e
        # The §H record renders the same outcomes (expectations derived from
        # the rows above, rule 25(j)).
        [ "$(rr2_plan p-vcs plan <<<"$FIXTURE_OUTPUT")" = skip ] || fail_out "e: p-vcs plan row must be skip:"
        [ "$(rr2_plan p-vcs reason <<<"$FIXTURE_OUTPUT")" = vcs-only ] || fail_out "e: p-vcs plan reason must be vcs-only:"
        [ "$(rr2_plan p-mixed plan <<<"$FIXTURE_OUTPUT")" = fetch ] || fail_out "e: p-mixed plan row must be fetch (mixed recipes fetch in v1):"
        [ "$(rr2_outcome p-vcs status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "e: a skipped fetch is succeeded (remaining: never re-fetches it):"
        [ "$(rr2_outcome p-vcs rc <<<"$FIXTURE_OUTPUT")" = - ] || fail_out "e: a skipped fetch produced no process code:"
        [ "$(rr2_outcome p-vcs reason <<<"$FIXTURE_OUTPUT")" = vcs-only ] || fail_out "e: the skip reason survives into the row:"
        [ "$(rr2_outcome p-mixed status <<<"$FIXTURE_OUTPUT")" = succeeded ] || fail_out "e: p-mixed row must succeed:"
        [ "$(rr2_scalar outcome <<<"$FIXTURE_OUTPUT")" = success ] || fail_out "e: run outcome is success:"
        [ "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" = 0 ] || fail_out "e: rc follows §G.1 from the rows:"
        # Only the candidates touched makepkg.
        [ "$(fetch_attempts p-mixed)" = 1 ] || fail "e: p-mixed must fetch exactly once" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts p-plain)" = 1 ] || fail "e: p-plain must fetch exactly once" "$GSA_FAKE_FETCH_LOG"
        [ "$(fetch_attempts p-vcs)" = 0 ] || fail "e: p-vcs must never fetch" "$GSA_FAKE_FETCH_LOG"

        # `--dry-run` (§B.8): plan rows, `never-started dry-run`, nothing fetched.
        run_engine "$ws" -Sw --dry-run p-plain p-mixed p-vcs
        [ "$FIXTURE_RC" = 0 ] || fail_out "e: the dry run must succeed (rc $FIXTURE_RC):"
        [ "$(rr2_scalar outcome <<<"$FIXTURE_OUTPUT")" = planned ] || fail_out "e: a dry run's outcome is planned:"
        [ "$(rr2_outcome p-plain status <<<"$FIXTURE_OUTPUT")" = never-started ] || fail_out "e: dry-run rows are never-started:"
        [ "$(rr2_outcome p-plain reason <<<"$FIXTURE_OUTPUT")" = dry-run ] || fail_out "e: dry-run reason key:"
        [ "$(fetch_attempts p-plain)" = 1 ] || fail "e: --dry-run must not fetch" "$GSA_FAKE_FETCH_LOG"
        case $(rr2_continuation command <<<"$FIXTURE_OUTPUT") in
        *"gsa -Sw --dry-run"*) ;;
        *) fail "e: the continuation must mirror --dry-run" ;;
        esac
        (
            cd "$ws"
            rr2_engine_argv sudo "$ws" argv -Sw p-plain
            printf -v command '%q ' "${argv[@]}"
            TERM=dumb script -qec "$command" /dev/null </dev/null
        ) >"$ws/fetch-tty.log" 2>&1 || fail "e: terminal fetch failed" "$ws/fetch-tty.log"
        grep -aFq ':: Fetching sources...' "$ws/fetch-tty.log" ||
            fail "e: terminal fetch must announce the phase" "$ws/fetch-tty.log"
        assert_no_transactions e
    )
fi

if want f; then
    # ─── f. quarantine-retry (owner decision 4) ────────────────────────────
    (
        set -euo pipefail
        ws="$fixture/f/ws"
        fetch_ws "$ws"
        add_package "$ws" p-q "$gsa_meta_any"$'\nsource=(https://example.invalid/bad.tar.gz)'
        # The wall class: a pinned-bad file sitting in the shared cache.
        printf 'not what the recipe pins\n' >"$SRCDEST/bad.tar.gz"
        export GSA_FAKE_FETCH_BADFILE=p-q

        run_engine "$ws" -Sw p-q
        [ "$FIXTURE_RC" = 0 ] || fail_out "f: the fetch run must succeed after quarantine+retry (rc $FIXTURE_RC):"

        assert_verdict_row p-q ok quarantined-retry-ok f
        # Diagnostic: keep the pipeline but capture its rc, so a red names the
        # class (1 = content missing, 141 = SIGPIPE, 126/127 = spawn failure).
        greprc=0
        vgrep "$FIXTURE_OUTPUT" -q 'quarantined-retry-ok' || greprc=$?
        [ "$greprc" = 0 ] \
            || fail_out "f: the quarantine must be loud (warning line) — pipeline rc $greprc:"
        [ "$(fetch_attempts p-q)" = 2 ] || fail "f: exactly 2 attempts (quarantine, then the one retry)" "$GSA_FAKE_FETCH_LOG"
        # A bad file is never left at its final name (docs/plans/plan.md §3.5).
        [ ! -e "$SRCDEST/bad.tar.gz" ] || fail "f: bad.tar.gz must not survive at its final name" "$SRCDEST"
        ls -la "$SRCDEST" >"$fixture/f.srcdest.txt" 2>&1 || true
        ls "$SRCDEST"/bad.tar.gz.gsa-bad-* >/dev/null 2>&1 \
            || fail "f: want a quarantined rename bad.tar.gz.gsa-bad-<ts>:" "$fixture/f.srcdest.txt"
        assert_no_transactions f
    )
fi

if want g; then
    # ─── g. operator surface (§L.1), --no-prefetch, the --fetch-job seam ──
    (
        set -euo pipefail
        ws="$fixture/g/ws"
        fetch_ws "$ws"
        add_package "$ws" p1 "$gsa_meta_any"$'\nsource=(https://example.invalid/p1-1.0.0.tar.gz)'
        add_package "$ws" p2 "$gsa_meta_any"$'\nsource=(https://example.invalid/p2-1.0.0.tar.gz)'
        set_topology_record "$ws" p2 git p1
        fixture_installed "$fixture/g" p2
        fixture_owners "$ws/state"
        export PATH="$fixture/g/bin:$PATH"
        export GSA_FAKE_BUILD_SECONDS=1

        run_engine "$ws" --help
        [ "$FIXTURE_RC" = 0 ] || fail_out "g: --help must succeed"
        vgrep "$FIXTURE_OUTPUT" -q -- '--no-prefetch' || fail_out "g: --help must name --no-prefetch (§L.1)"
        vgrep "$FIXTURE_OUTPUT" -q -- '--prefetch-ahead' || fail_out "g: --help must name --prefetch-ahead (§L.1)"
        vgrep "$FIXTURE_OUTPUT" -q -- '--fetch-job' && fail_out "g: --help must hide --fetch-job (§D.1)"

        # --no-prefetch: zero fetch spawns, no scalar (owner decision 5).
        run_engine "$ws" -B --state-dir "$ws/state" --no-prefetch p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "g: --no-prefetch run must succeed (rc $FIXTURE_RC):"
        [ "$(fetch_attempts p1)" = 0 ] && [ "$(fetch_attempts p2)" = 0 ] \
            || fail "g: --no-prefetch must spawn zero fetch children" "$GSA_FAKE_FETCH_LOG"
        vgrep "$FIXTURE_OUTPUT" -q '^prefetch-warnings: ' \
            && fail_out "g: --no-prefetch runs print no prefetch-warnings scalar:"

        # The --fetch-job seam (§D.1): one recipe, one typed result row.
        run_engine "$ws" --fetch-job p1 "$ws/p1.fetch.result"
        [ "$FIXTURE_RC" = 0 ] || fail_out "g: --fetch-job must exit 0 (failed is data, not process failure)"
        grep -Eq '^v2 p1 ok [0-9]+ ok$' "$ws/p1.fetch.result" \
            || fail "g: want a typed 'v2 p1 ok <dur> ok' result row:" "$ws/p1.fetch.result"
        assert_no_transactions g
    )
fi

if want h; then
    # ─── h. missing local source and SKIP sums are not a clean success ─────
    (
        set -euo pipefail
        ws="$fixture/h/ws"
        fetch_ws "$ws"
        add_package "$ws" p-missing "$gsa_meta_any"$'\nsource=(absent.patch)\nsha256sums=(SKIP)'
        add_package "$ws" p-skipsum "$gsa_meta_any"$'\nsource=(https://example.invalid/skipsum-1.0.0.tar.gz)\nsha256sums=(SKIP)'
        add_package "$ws" p-local "$gsa_meta_any"$'\nsource=(present.patch)\nsha256sums=(SKIP)'
        printf 'fixture local patch\n' >"$ws/packages/p-local/present.patch"

        run_engine "$ws" -Sw p-missing p-skipsum p-local
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/h/run.txt"

        # rc follows §G.1 from the rows: the missing local source is a
        # failed row, so the run is a failure — never a silent success.
        [ "$FIXTURE_RC" = 4 ] \
            || fail "h: a missing local source must fail the fetch run (rc 4), got $FIXTURE_RC:" "$fixture/h/run.txt"
        vgrep "$FIXTURE_OUTPUT" -Eq '^p-missing failed [0-9]+ local-source-missing$' >/dev/null \
            || fail "h: the verdict row must name the missing local source: $FIXTURE_OUTPUT"
        [ "$(rr2_plan p-missing plan <<<"$FIXTURE_OUTPUT")" = fetch ] \
            || fail "h: p-missing must be planned as a fetch attempt:" "$fixture/h/run.txt"
        [ "$(rr2_plan p-missing reason <<<"$FIXTURE_OUTPUT")" = local-source-missing ] \
            || fail "h: the plan reason must name the missing local source:" "$fixture/h/run.txt"
        [ "$(rr2_outcome p-missing status <<<"$FIXTURE_OUTPUT")" = failed ] \
            || fail "h: the record row must be failed:" "$fixture/h/run.txt"
        [ "$(rr2_outcome p-missing reason <<<"$FIXTURE_OUTPUT")" = local-source-missing ] \
            || fail "h: the record reason must survive:" "$fixture/h/run.txt"
        [ "$(fetch_attempts p-missing)" = 0 ] \
            || fail "h: a missing local source costs no makepkg spawn" "$GSA_FAKE_FETCH_LOG"

        vgrep "$FIXTURE_OUTPUT" -Eq '^p-skipsum ok [0-9]+ unverified-sums$' >/dev/null \
            || fail "h: a SKIP-sum remote source must report unverified-sums: $FIXTURE_OUTPUT"
        grep -F 'unverified-sums' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "h: the unverified sources must be named loudly: $FIXTURE_OUTPUT"
        [ "$(rr2_outcome p-skipsum status <<<"$FIXTURE_OUTPUT")" = succeeded ] \
            || fail "h: a fetched-but-unverified source is not a failed row:" "$fixture/h/run.txt"
        [ "$(fetch_attempts p-skipsum)" = 1 ] \
            || fail "h: p-skipsum is still fetched" "$GSA_FAKE_FETCH_LOG"

        vgrep "$FIXTURE_OUTPUT" -Eq '^p-local skipped [0-9]+ not-a-candidate$' >/dev/null \
            || fail "h: an existing local source stays not-a-candidate: $FIXTURE_OUTPUT"
        assert_no_transactions h
    )
fi

if want i; then
    # ─── i. -Sw takes the modifiers it USES, and its refusal says which ─────
    # I1-ren-2: `-Sw --toolchain gcc` answered "deferred to a later phase:
    # --toolchain (a later phase owns it; a build run accepts … --toolchain)" —
    # a refusal enumerating the very flag it refused, in a build-family run.
    # Two defects: the blanket build-run roster was printed unconditionally,
    # and `--toolchain` is a REAL fetch input that was being refused (the
    # `--verifysource` composite is chosen by the family, §B.11).
    (
        set -euo pipefail
        ws="$fixture/i/ws"
        fetch_ws "$ws"
        add_package "$ws" p1 "$gsa_meta_any"$'\nsource=(https://example.invalid/p1-1.0.0.tar.gz)'

        run_engine "$ws" -Sw --toolchain clang p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "i: -Sw --toolchain clang must be accepted (rc $FIXTURE_RC):"
        assert_verdict_row p1 ok ok "i: the fetch runs under --toolchain"
        vgrep "$(cat "$GSA_FAKE_FETCH_LOG")" -q -- 'lane-makepkg-clang.conf' \
            || fail "i: the fetch was not handed the clang composite — the family chooses it (§B.11):" "$GSA_FAKE_FETCH_LOG"

        # The default family is the OTHER composite, so the pin discriminates
        # rather than matching some path that happens to be there.
        : >"$GSA_FAKE_FETCH_LOG"
        run_engine "$ws" -Sw p1
        [ "$FIXTURE_RC" = 0 ] || fail_out "i: a plain -Sw must stay accepted:"
        vgrep "$(cat "$GSA_FAKE_FETCH_LOG")" -q -- 'lane-makepkg-gcc.conf' \
            || fail "i: a plain -Sw must use the default (gcc) composite:" "$GSA_FAKE_FETCH_LOG"

        # A build-only modifier is still refused — but the message names what
        # THIS verb takes, never a roster that lists the refused flag.
        run_engine "$ws" -Sw --lanes 1 p1
        [ "$FIXTURE_RC" = 2 ] || fail_out "i: -Sw --lanes must be a usage error (rc $FIXTURE_RC):"
        vgrep "$FIXTURE_OUTPUT" -q -- 'deferred to a later phase: --lanes' \
            || fail_out "i: the refusal must name the flag through the deferral vocabulary:"
        vgrep "$FIXTURE_OUTPUT" -q -- 'this verb takes: --state-dir, --toolchain' \
            || fail_out "i: the refusal must name what -Sw actually takes:"
        vgrep "$FIXTURE_OUTPUT" -q -- 'accepts --lanes' \
            && fail_out "i: the refusal claims this verb accepts the flag it refuses:"
        assert_no_transactions i
    )
fi

printf 'gsa-fetch-v2: ok\n'

if want j; then
    # ─── j. a signature failure is never a checksum failure (R2-juno-4) ────
    # The persona's blocker: `-Sw zint` quarantined a tarball whose sha256 was
    # exactly the one the recipe pins, reported the whole thing as one word
    # (`verify-failed`), and never named the key. makepkg's signature stage
    # prints `    <payload> ... FAILED (unknown public key <key>)` — it names
    # the PAYLOAD, so a stage-blind reader indicts bytes that verified.
    (
        set -euo pipefail
        ws="$fixture/j/ws"
        fetch_ws "$ws"
        add_package "$ws" p-sig "$gsa_meta_any"$'\nsource=(https://example.invalid/good.tar.gz)'$'\nvalidpgpkeys=(AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)'
        # The byte-perfect payload and its companion already sit in the cache.
        printf 'exactly the bytes the recipe pins\n' >"$SRCDEST/good.tar.gz"
        printf 'a signature\n' >"$SRCDEST/good.tar.gz.asc"
        export GSA_FAKE_FETCH_BADKEY=p-sig

        run_engine "$ws" -Sw p-sig
        [ "$FIXTURE_RC" = 4 ] || fail_out "j: a failed fetch row is a run failure (rc 4), got $FIXTURE_RC:"

        # (1) The reason names the CLASS, not the blanket word.
        assert_verdict_row p-sig failed sig-key-unknown "j: the failure class must be named"
        vgrep "$FIXTURE_OUTPUT" -Eq '^p-sig failed [0-9]+ verify-failed$' \
            && fail_out "j: a signature failure must never report the checksum reason:"

        # (2) A payload whose checksum PASSED is never quarantined.
        [ -e "$SRCDEST/good.tar.gz" ] \
            || fail "j: the byte-perfect payload must survive a signature failure:" "$(ls -la "$SRCDEST")"
        ls "$SRCDEST"/good.tar.gz.gsa-bad-* >/dev/null 2>&1 \
            && fail "j: the payload must not be renamed .gsa-bad (its checksum passed):" "$(ls -la "$SRCDEST")"

        # (3) A trust failure re-fetches NOTHING: the same bytes cannot help,
        #     so the attempt budget is spent once, not twice.
        [ "$(fetch_attempts p-sig)" = 1 ] \
            || fail "j: a key problem must not be retried (1 attempt):" "$GSA_FAKE_FETCH_LOG"

        # (4) The remedy is named, and it distinguishes the two repairs.
        vgrep "$FIXTURE_OUTPUT" -q 'remedy:' || fail_out "j: a trust refusal owes a remedy line:"
        vgrep "$FIXTURE_OUTPUT" -q '6909546B2C52EC2D' \
            || fail_out "j: the refusal must name the signing key it could not check:"
        vgrep "$FIXTURE_OUTPUT" -q 'keyring' \
            || fail_out "j: an unknown key is a KEYRING repair:"
        vgrep "$FIXTURE_OUTPUT" -q 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' \
            || fail_out "j: the remedy must name this recipe's allowed key set:"
        vgrep "$FIXTURE_OUTPUT" -q 'cannot change the outcome' \
            || fail_out "j: it must say a re-fetch cannot change the verdict:"

        # (5) The record agrees with the row (one record, one reading).
        [ "$(rr2_outcome p-sig reason <<<"$FIXTURE_OUTPUT")" = sig-key-unknown ] \
            || fail "j: the record reason must carry the class:" "$FIXTURE_OUTPUT"
        [ "$(rr2_outcome p-sig status <<<"$FIXTURE_OUTPUT")" = failed ] \
            || fail "j: the record status must be failed:" "$FIXTURE_OUTPUT"
        assert_no_transactions j
    )
fi

if want k; then
    # ─── k. the disk floor is ONE decision (R2-juno-6) ─────────────────────
    # The persona's report: `-Sw zint` on a filesystem with 412 MB free said
    # `skipped disk-floor` in the event stream and the tally, `fetch ok` in
    # the plan and `succeeded` in the outcome — three readings of one fact,
    # and the record (what they would script against) was the one claiming an
    # action that never happened. The floor now decides ONCE, and all three
    # renditions read it.
    (
        set -euo pipefail
        ws="$fixture/k/ws"
        fetch_ws "$ws"
        add_package "$ws" p-plain "$gsa_meta_any"$'\nsource=(https://example.invalid/plain-1.0.0.tar.gz)'
        add_package "$ws" p-vcs "$gsa_meta_any"$'\nsource=(git+https://example.invalid/x.git)'
        # A floor no filesystem can satisfy: the pause, never a real 5 GiB
        # measurement (the knob is the unadvertised `_GSA_*` fixture class).
        export _GSA_DISK_FLOOR_GIB=1048576
        : >"$GSA_FAKE_FETCH_LOG"

        run_engine "$ws" -Sw p-plain p-vcs
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/k/run.txt"

        # Nothing was fetched, and no process was spawned to find that out.
        [ "$(fetch_attempts p-plain)" = 0 ] \
            || fail "k: a paused fetch must not spawn makepkg" "$GSA_FAKE_FETCH_LOG"

        # (1) The PLAN names the floor instead of promising the fetch.
        [ "$(rr2_plan p-plain plan <<<"$FIXTURE_OUTPUT")" = skip ] \
            || fail "k: a floor-paused candidate is planned skip, never fetch:" "$fixture/k/run.txt"
        [ "$(rr2_plan p-plain reason <<<"$FIXTURE_OUTPUT")" = disk-floor ] \
            || fail "k: the plan reason must name the floor:" "$fixture/k/run.txt"

        # (2) The OUTCOME row says nothing happened — a deferral, not success.
        [ "$(rr2_outcome p-plain status <<<"$FIXTURE_OUTPUT")" = deferred ] \
            || fail "k: a floor-paused fetch is deferred, never succeeded:" "$fixture/k/run.txt"
        [ "$(rr2_outcome p-plain rc <<<"$FIXTURE_OUTPUT")" = - ] \
            || fail "k: a fetch that never ran produced no process code:" "$fixture/k/run.txt"
        [ "$(rr2_outcome p-plain reason <<<"$FIXTURE_OUTPUT")" = disk-floor ] \
            || fail "k: the outcome reason must survive:" "$fixture/k/run.txt"

        # (3) The run is a deferral (rc 5), never a success: a script must not
        # read it as "the sources are cached".
        [ "$(rr2_scalar outcome <<<"$FIXTURE_OUTPUT")" = deferral ] \
            || fail "k: a floor-paused run is a deferral:" "$fixture/k/run.txt"
        [ "$FIXTURE_RC" = 5 ] \
            || fail "k: a deferral-only fetch exits 5, got $FIXTURE_RC:" "$fixture/k/run.txt"

        # (4) The continuation re-offers the paused package — that is what a
        # deferral buys, and `remaining:` is how a queue retries it.
        grep -F 'remaining: p-plain' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: the paused package must stay in remaining:" "$fixture/k/run.txt"

        # (5) Every rendition agrees: the verdict row, the tally and the
        # stderr note all say skipped/disk-floor for the same package.
        assert_verdict_row p-plain skipped disk-floor k
        grep -F 'skipped disk-floor' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: the engine's own note must name the pause:" "$fixture/k/run.txt"
        # (4) The tally must not bury a pause in `skipped`: those rows are work
        # a script has to retry, so they are counted as deferred — and the
        # routine skip is not swept in with them.
        grep -F 'skipped=1 deferred=1' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "k: the tally must count the pause as deferred, not skipped:" "$fixture/k/run.txt"
        # A routine skip is NOT swept into the floor's verdict.
        assert_verdict_row p-vcs skipped vcs-only k
        [ "$(rr2_outcome p-vcs status <<<"$FIXTURE_OUTPUT")" = succeeded ] \
            || fail "k: a routine skip stays succeeded (nothing was to be fetched):" "$fixture/k/run.txt"
        assert_no_transactions k
    )
fi

if want l; then
    # ─── l. a fetch with no pause keeps the OLD tally byte-for-byte ────────
    # The `deferred` key is additive (§L.2): a run whose floor is satisfied
    # must render exactly the line it rendered before R2-juno-6, or every
    # consumer of `fetch-run` breaks on a change that fixed a bug.
    (
        set -euo pipefail
        ws="$fixture/l/ws"
        fetch_ws "$ws"
        add_package "$ws" p-plain "$gsa_meta_any"$'\nsource=(https://example.invalid/plain-1.0.0.tar.gz)'
        add_package "$ws" p-vcs "$gsa_meta_any"$'\nsource=(git+https://example.invalid/x.git)'
        export _GSA_DISK_FLOOR_GIB=0

        run_engine "$ws" -Sw p-plain p-vcs
        [ "$FIXTURE_RC" = 0 ] || fail_out "l: a satisfied floor must succeed (rc $FIXTURE_RC):"
        grep -F 'fetch-run' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "l: the tally line must still be printed:" "$FIXTURE_OUTPUT"
        grep -F 'deferred' <<<"$FIXTURE_OUTPUT" >/dev/null \
            && fail "l: a run with no pause must not grow a deferred field:" "$FIXTURE_OUTPUT"
        grep -F 'fetch-run packages=2 fetched=1 failed=0 skipped=1' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "l: the machine tally keeps its old shape:" "$FIXTURE_OUTPUT"
        [ "$(rr2_plan p-plain plan <<<"$FIXTURE_OUTPUT")" = fetch ] \
            || fail "l: a satisfiable candidate is still planned fetch:" "$FIXTURE_OUTPUT"
        [ "$(rr2_outcome p-plain status <<<"$FIXTURE_OUTPUT")" = succeeded ] \
            || fail "l: a fetched package is succeeded:" "$FIXTURE_OUTPUT"
        assert_no_transactions l
    )
fi
