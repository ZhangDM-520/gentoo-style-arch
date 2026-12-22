#!/usr/bin/env bash
set -euo pipefail

# TTY live dashboard + pipe STATUS fixture (the ux surface, contract §L.5).
#
# PARTIAL-FLIP sibling of tests/app-group.sh's PTY sections: this fixture
# drives the NATIVE engine on a real PTY (script(1)) and pins the three run
# views the UX wave made:
#   A. TTY + human (the default): the redrawn progress box — Progress header,
#      per-lane rows with RUN-SCOPED log tails (the `<run>/<pkg>.started`
#      log-offset), spinner + last-event footer, and balanced cursor
#      hide/show (`\033[?25l` once in, `\033[?25h` once out before the record).
#   B. a human-mode non-interactive stream (PTY with TERM=dumb — `--human`
#      is retired, H2): append-only event lines + the 10 s `STATUS:` hint;
#      the retired `--human` flag itself answers a usage error (rc 2);
#      (the "is it stuck?" surface for redirected logs).
#   C. pipe + machine (default): the leveled kv stream gains NO dashboard
#      noise — no STATUS lines, no cursor sequences.
# TERM=xterm on purpose (unlike app-group's TERM=dumb for fish's DA1 queries):
# the dashboard gate is `stdout is a terminal && TERM != dumb`.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-dashboard-pty.XXXXXX")
# root-safe cleanup: engine state under $fixture is root-owned (W5 §B.10)
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf 'dashboard-pty: %s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

ws=$fixture/ws
# At low intensity, 8 threads and 22 GiB leave two CPU slots and 7 GiB
# after the reserve and scaling. Both lanes can reserve one 3-GiB worker.
make_workspace "$ws" 2 1 low
add_package "$ws" p1 "$gsa_meta_any" git
add_package "$ws" p2 "$gsa_meta_any" git
# One core record the selection never names: on install runs it rides the
# node list as a remediation LATENT (owner rule 2026-10-02) — section D pins
# that the latent pool never inflates the box's progress total.
add_package "$ws" cx "$gsa_meta_any" core

# The makepkg stub is the clock: two log steps, each GSA_FAKE_BUILD_SECONDS
# (the knob shape tests/prefetch.rs already owns), so a section sizes its own
# run — 2 s proves spinner ticks, 6 s spans the 10 s STATUS window.
cat >"$ws/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -eu
id=$(basename "$PWD")
echo "step 1: preparing $id"
sleep "${GSA_FAKE_BUILD_SECONDS:-1}"
echo "step 2: building $id"
sleep "${GSA_FAKE_BUILD_SECONDS:-1}"
if [ -n "${GSA_FAKE_REAL_ARCHIVE:-}" ]; then
    # The install run (section D) needs .PKGINFO truth (rule 9): a real
    # one-output archive, the gsa-abi-v2 shape.
    stage="$PWD/.stage-$id"
    mkdir -p "$stage"
    {
        printf 'pkgbase = %s\n' "$id"
        printf 'pkgname = %s\n' "$id"
        printf 'pkgver = 1.0.0-1\n'
        printf 'arch = any\n'
    } >"$stage/.PKGINFO"
    mkdir -p "$GSA_BUILD_DIR/pkgs"
    tar --zstd -cf "$GSA_BUILD_DIR/pkgs/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
    rm -rf "$stage"
else
    : >"$PWD/$id-1.0.0-1-any.pkg.tar.zst"
fi
EOF
chmod +x "$ws/bin/makepkg"

# The install section's transaction oracle: the engine's inner `sudo -n …`
# resolves to this passthrough (never /usr/bin/sudo's secure_path), pacman
# logs its argv, and pacman-conf answers the fixture's DB root.
cat >"$ws/bin/sudo" <<'EOF'
#!/usr/bin/env bash
set -u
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
chmod +x "$ws/bin/sudo"
cat >"$ws/bin/pacman" <<EOF
#!/usr/bin/env bash
set -u
printf 'pacman %s\n' "\$*" >>"$fixture/pacman.log"
[ "\${1:-}" = -U ] || exit 0
[ ! -t 1 ] || printf 'fixture pacman native tty\n'
printf 'fixture pacman progress 0%%\rfixture pacman progress 100%%\n'
printf 'warning: fixture pacman hook\n' >&2
if [ -f "$fixture/pacman-observe" ]; then
    read -r observe <"$fixture/pacman-observe"
    # Make the child observe its own output while it is still running. A
    # replay at exit cannot satisfy the fixture, even if its ordering looks right.
    for ((i=0; i<100; i++)); do
        if grep -Fq 'fixture pacman progress 100%' "\$observe" &&
           grep -Fq 'warning: fixture pacman hook' "\$observe"; then
            touch "$fixture/pacman-live"
            break
        fi
        sleep .05
    done
fi
if [ -f "$fixture/pacman-fail" ]; then
    printf 'error: fixture install failed\n' >&2
    exit 1
fi
if [ -f "$fixture/pacman-lock" ]; then
    printf 'error: unable to lock database\n' >&2
    printf 'If you are sure a package manager is not already\n' >&2
    printf 'running, you can remove %s\n' "$fixture/db/db.lck" >&2
    exit 1
fi
exit 0
EOF
chmod +x "$ws/bin/pacman"
cat >"$ws/bin/pacman-conf" <<EOF
#!/usr/bin/env bash
set -u
if [ "\${1:-}" = DBPath ]; then printf '%s\n' "$fixture/db"; exit 0; fi
exit 1
EOF
chmod +x "$ws/bin/pacman-conf"
mkdir -p "$fixture/db"
printf '[options]\n' >"$ws/pacman.conf"
mkdir -p "$fixture/tmp" "$ws/home"

gsa_bin=${GSA_TEST_GSA_BIN:-$(command -v gsa || true)}
[[ -x ${gsa_bin:-} ]] || fail "engine under test is not executable: ${GSA_TEST_GSA_BIN:-gsa}"
# Absolute: run_pty execs it from inside the workspace.
gsa_bin=$(readlink -f "$gsa_bin")

# run_pty SECONDS STATE-DIR [extra gsa args...] — the engine on a PTY, like
# app-group's run_pty but privileged (W5 §B.10: -B is a root mutation) and
# TERM=xterm so the dashboard gate opens (GSA_FIXTURE_TERM overrides TERM —
# section B drives the non-interactive human surface with TERM=dumb). $out
# keeps the raw PTY stream.
run_pty() {
    local secs=$1 state=$2 out=$3 term=${GSA_FIXTURE_TERM:-xterm}
    shift 3
    set +e
    timeout 90 script -qec \
        "/usr/bin/sudo -n env GSA_BUILD_HISTORY=off PATH='$ws/bin:/usr/bin:/bin' HOME='$ws/home' \
            TMPDIR='$fixture/tmp' GSA_STATE_DIR='$state' GSA_BUILD_DIR='$fixture/build' \
 GSA_CPU_THREADS=8 GSA_MEMORY_GIB=22 \
            GSA_FAKE_BUILD_SECONDS='$secs' TERM='$term' \
            bash -c 'cd \"$ws\" && exec $gsa_bin -B --leaf --lanes 2 --intensity low \
                --state-dir \"$state\" $* p1 p2'" /dev/null >"$out" 2>&1
    RC=$?
    set -e
    return "$RC"
}

# run_pipe SECONDS STATE-DIR OUT [extra gsa args...] — the same run with
# stdout a pipe (the §J.3 guard mirrors tests/lib/rr-v2.bash's).
run_pipe() {
    local secs=$1 state=$2 out=$3
    shift 3
    set +e
    (cd "$ws" && timeout 90 /usr/bin/sudo -n env GSA_BUILD_HISTORY=off PATH="$ws/bin:/usr/bin:/bin" \
        HOME="$ws/home" TMPDIR="$fixture/tmp" GSA_STATE_DIR="$state" \
        GSA_BUILD_DIR="$fixture/build" \
        GSA_CPU_THREADS=8 GSA_MEMORY_GIB=22 GSA_FAKE_BUILD_SECONDS="$secs" \
        "$gsa_bin" -B --leaf --lanes 2 --intensity low --state-dir "$state" "$@" p1 p2) \
        >"$out" 2>&1
    RC=$?
    set -e
    return "$RC"
}

# ─── A. the TTY box ─────────────────────────────────────────────────────────
echo "A: TTY box (progress, lanes, tails, spinner, cursor balance)"
out=$fixture/tty.out
run_pty 2 "$fixture/state-tty" "$out" || fail "the PTY run failed (rc=$RC)" "$out"
# PTY output carries \r (the slave's ONLCR) and per-row erase sequences:
# `tty.raw` keeps the ESC bytes (the cursor-balance checks read them),
# `tty.txt` is the dashboard's own sanitize — control-free content lines.
tr -d '\r' <"$out" >"$fixture/tty.raw"
sed -E 's#\x1b\[[0-9;?]*[[:alpha:]]##g' "$fixture/tty.raw" >"$fixture/tty.txt"

grep -Fq 'Progress: 2/2 started | 2 done | 0 failed | ✓ DONE' "$fixture/tty.txt" \
    || fail "the progress header never reached its DONE state:" "$out"
grep -Fq 'Lane 1: → RUNNING p1 ' "$fixture/tty.txt" \
    || fail "lane 1 never rendered its RUNNING row:" "$out"
grep -Fq '  > step 1: preparing p1' "$fixture/tty.txt" \
    || fail "lane 1's run-scoped log tail never rendered:" "$out"
grep -Fq '  · idle' "$fixture/tty.txt" \
    || fail "an idle lane never rendered its idle rows:" "$out"
grep -Fq ' Event: ' "$fixture/tty.txt" \
    || fail "the event footer never rendered:" "$out"

grep -Fq ':: Build run: 2 package(s)' "$fixture/tty.txt" \
    || fail "the human outcome summary is missing:" "$out"
if grep -Eq '^--- run record begin ---$|privileged run: engine and pacman|gsa: (note|warning|error|hint):' "$fixture/tty.txt"; then
    fail "the human output includes run metadata, an ownership banner, or a double prefix:" "$out"
fi
if ! grep -q '"format":2' "$fixture/state-tty/runs/history.jsonl"; then
    fail "the human run did not persist its record:" "$out"
fi

# The spinner advances only on the view tick: ≥2 distinct frames prove the
# ~1s heartbeat crossed a quiet build (frames: - \ | /). `|| true` keeps a
# zero-match grep from aborting the fixture silently under pipefail.
frames=$( (grep -oE '^[\\|/-] Event: ' "$fixture/tty.txt" || true) | sort -u | wc -l)
[ "$frames" -ge 2 ] \
    || fail "the spinner never advanced ($frames distinct frame(s)) — no view tick?: " "$out"

# Cursor balance: hidden exactly once on first draw, shown exactly once in
# finish() before the final summary. Any imbalance leaves a dead terminal.
hides=$(grep -cF $'\033[?25l' "$fixture/tty.raw" || true)
shows=$(grep -cF $'\033[?25h' "$fixture/tty.raw" || true)
[ "$hides" = 1 ] && [ "$shows" = 1 ] \
    || fail "cursor hide/show unbalanced (hide=$hides show=$shows):" "$out"
# The 2-lane box is 10 rows (1 header + 2×4 lanes + 1 footer): the redraw
# moves the cursor up over exactly that block.
grep -qF $'\033[10A' "$fixture/tty.raw" \
    || fail "the redraw never moved the cursor up over the 10-row box:" "$out"

# ─── B. the non-interactive human surface (and the retired --human flag) ──
echo "B: dumb-TTY human event lines + STATUS hint; --human is a usage error"
out=$fixture/pipe-human.out
GSA_FIXTURE_TERM=dumb run_pty 6 "$fixture/state-human" "$out" \
    || fail "the dumb-TTY human run failed (rc=$RC)" "$out"
grep -Fq ':: Building p1 -j1' "$out" \
    || fail "the human event lines are gone:" "$out"
grep -Eq -- '--> STATUS: lane 1: p1 \([0-9]+s\) \| lane 2: p2 \([0-9]+s\)' "$out" \
    || fail "the 10 s STATUS hint never fired on the human stream:" "$out"
if grep -qF $'\033[' "$out"; then
    fail "the non-interactive human stream gained cursor sequences:" "$out"
fi
out=$fixture/human-flag.out
run_pipe 1 "$fixture/state-human-flag" "$out" --human || true
[ "$RC" -eq 2 ] \
    || fail "the retired --human flag must answer rc 2, got rc=$RC:" "$out"
grep -Fq "unknown flag '--human'" "$out" \
    || fail "the refusal must name the retired flag:" "$out"

# ─── C. the machine stream stays clean ─────────────────────────────────────
echo "C: machine pipe gains no dashboard noise"
out=$fixture/pipe-machine.out
run_pipe 1 "$fixture/state-machine" "$out" \
    || fail "the machine pipe run failed (rc=$RC)" "$out"
grep -Fq 'INFO lane-start pkg=p1' "$out" \
    || fail "the machine kv stream is gone:" "$out"
if grep -Fq 'STATUS:' "$out"; then
    fail "the machine stream gained a STATUS hint:" "$out"
fi
if grep -qF $'\033[' "$out"; then
    fail "the machine stream gained cursor sequences:" "$out"
fi

grep -Fq -- '--- run record begin ---' "$out" \
    || fail "captured stdout lost the record:" "$out"
out=$fixture/tty-machine.out
run_pty 1 "$fixture/state-tty-machine" "$out" --machine \
    || fail "the forced machine PTY run failed (rc=$RC):" "$out"
grep -Fq -- '--- run record begin ---' "$out" \
    || fail "--machine lost the record on a PTY:" "$out"

# ─── D. the box counts the run's own packages (latent accounting) ──────────
echo "D: a --leaf install run shows its own count, never the latent pool"
run_install_pty() {
    local state=$1 out=$2
    shift 2
    set +e
    timeout 90 script -qec \
        "/usr/bin/sudo -n env GSA_BUILD_HISTORY=off PATH='$ws/bin:/usr/bin:/bin' HOME='$ws/home' \
            TMPDIR='$fixture/tmp' GSA_STATE_DIR='$state' \
            GSA_BUILD_DIR='$fixture/build' \
            GSA_CPU_THREADS=8 GSA_MEMORY_GIB=22 GSA_FAKE_BUILD_SECONDS=1 \
            GSA_FAKE_REAL_ARCHIVE=1 TERM=xterm \
            bash -c 'cd \"$ws\" && exec $gsa_bin -S --leaf --lanes 2 --intensity low \
                --config \"$ws/pacman.conf\" --no-prefetch \
                --state-dir \"$state\" $* p1'" /dev/null >"$out" 2>&1
    RC=$?
    set -e
    return "$RC"
}
out=$fixture/latent.out
printf "%s\n" "$out" >"$fixture/pacman-observe"
run_install_pty "$fixture/state-latent" "$out" || true
rm "$fixture/pacman-observe"
[ "$RC" = 0 ] || fail "the latent-accounting install run failed (rc=$RC)" "$out"
tr -d '\r' <"$out" | sed -E 's#\x1b\[[0-9;?]*[[:alpha:]]##g' >"$fixture/latent.txt"
grep -Fq 'Progress: 1/1 started | 1 done | 0 failed | ✓ DONE' "$fixture/latent.txt" \
    || fail "the box must count the run's own packages (1 selection + parked latents = 1/1): $(grep -o 'Progress: [^|]*' "$fixture/latent.txt" | head -3)" "$out"
if grep -oE 'Progress: [0-9]+/[0-9]+' "$fixture/latent.txt" | grep -vq '/1$'; then
    fail "a Progress total counted the remediation latent pool:" "$out"
fi
grep -q 'pacman ' "$fixture/pacman.log" \
    || fail "the install never reached the pacman stub:" "$out"

[ -f "$fixture/pacman-live" ] \
    || fail "pacman progress and hook warning did not arrive before exit:" "$out"
assert_handoff() {
    local out=$1
    python3 - "$out" <<'PYTHON' || fail "pacman handoff did not preserve terminal ordering:" "$out"
import pathlib
import re
import sys

stream = pathlib.Path(sys.argv[1]).read_bytes()
takeover = stream.index(b"fixture pacman native tty")
before, after = stream[:takeover], stream[takeover:]
assert re.search(rb"\x1b\[\d+A(?:\r|\n|\x1b\[[0-9;?]*[A-Za-z])+\x1b\[\?25h", before), "old frame was not erased"
assert b"fixture pacman progress 0%\rfixture pacman progress 100%" in after, "pacman progress was rewritten"
repaint = after.index(b"\x1b[?25l")
assert after.index(b"warning: fixture pacman hook") < repaint, "dashboard redrew during pacman"
assert b"Progress:" in after[repaint:], "no fresh frame after pacman"
assert stream.count(b"\x1b[?25l") == stream.count(b"\x1b[?25h"), "cursor visibility unbalanced"
PYTHON
}
assert_handoff "$out"

# A warm skip claim installs the existing archive without a lane. Exercise
# the same foreground handoff and confirm the machine record keeps its
# cache-claim reason and absent lane rc and duration.
out=$fixture/cached-install.out
run_install_pty "$fixture/state-latent" "$out" --skip-built \
    || fail "the cached install failed (rc=$RC):" "$out"
assert_handoff "$out"
out=$fixture/cached-machine-install.out
run_install_pty "$fixture/state-latent" "$out" --skip-built --machine \
    || fail "the cached machine install failed (rc=$RC):" "$out"
tr -d '\r' <"$out" | grep -Fxq 'p1 succeeded - - skip-built' \
    || fail "the cached record lost its skip settlement:" "$out"
if grep -Eq $'fixture pacman|\033\[' "$out"; then
    fail "the cached machine install gained pacman text or cursor sequences:" "$out"
fi

out=$fixture/failed-install.out
: >"$fixture/pacman-fail"
run_install_pty "$fixture/state-failed-install" "$out" || true
rm "$fixture/pacman-fail"
[ "$RC" -eq 4 ] || fail "failed pacman transaction should settle with rc 4, got $RC:" "$out"
grep -Fq 'error: fixture install failed' "$out" \
    || fail "the failure from pacman was hidden:" "$out"
grep -Fq '0 done | 1 failed' "$out" \
    || fail "the failed transaction did not settle on the dashboard:" "$out"

out=$fixture/lock-install.out
: >"$fixture/pacman-lock"
run_install_pty "$fixture/state-lock-install" "$out" || true
rm "$fixture/pacman-lock"
[ "$RC" -eq 4 ] || fail "pacman database lock failure should settle with rc 4, got $RC:" "$out"
grep -Fq 'another package manager holds the database lock' "$out" \
    || fail "the database lock failure lost its wait-and-retry diagnostic:" "$out"
if grep -Eq 'package manager is not already|you can remove' "$out"; then
    fail "the database lock failure leaked unsafe pacman advice:" "$out"
fi

out=$fixture/machine-install.out
run_install_pty "$fixture/state-machine-install" "$out" --machine \
    || fail "the machine install failed (rc=$RC):" "$out"
grep -Fq -- '--- run record begin ---' "$out" \
    || fail "the machine install lost the run record:" "$out"
if grep -Eq $'fixture pacman|\033\[' "$out"; then
    fail "the machine install gained pacman text or cursor sequences:" "$out"
fi

printf 'dashboard-pty fixture: PASS (TTY box, human STATUS, machine purity, latent accounting, pacman handoff)\n'
