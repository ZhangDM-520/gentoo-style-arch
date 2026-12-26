#!/usr/bin/env bash
set -euo pipefail

# tests/gsa-install-v2.sh — Phase-3 install semantics of the NATIVE engine
# (`gsa`, docs/design/gsa-contract.md §D/§E/§G/§I/§K). Everything here is synthetic:
# $TMPDIR workspaces, fabricated pacman local databases, and stub
# `makepkg`/`sudo`/`pacman`/`pacman-conf` executables — no transaction ever
# reaches the host, no conf outside the fixture tree is read or written.
# Expectations are DERIVED from the staged archives, the fabricated DB entries
# and the run records the runs produced (rule 25(j) / contract §L.3) — never
# from pinned counts: expected versions are the versions this fixture staged,
# expected names come from the staged `.PKGINFO`s, expected order/parks come
# from the fixture's own build-order edges.
#
# Pinned here (( subshell ) sections, one per scenario; run one alone with
# GSA_INSTALL_V2_ONLY=<letter>, the letters being the `if want <letter>`
# blocks below):
#   a. decision rows (§E.2/§E.3) through `--install-decide checked|force`
#      (§D.1: rc 0 plan / 1 refusal / 2 bad usage, touches nothing): install,
#      skip (`already-current` — the same-version + install-date rule, plus
#      its doubt-installs half), refuse (`pgo-*`, `abi-soname`, `needed` —
#      gates force mode never bypasses); `noop empty-list` where §E.3 defines
#      it (`-Ua`, zero eligible archives); `parked` (§E.3/§E.5) — the
#      cone-stop park row of an `-S` install refusal, and the decision-row
#      park the state root's run-record rows report: a parked subject's
#      plan row is `parked <reason>`, its stale twin is never probed or
#      installed, a parked-only plan is rc 0 (§E.5), and the run itself is
#      §G.1's deferral-only class.
#   b. `gsa -S` installs each package BEFORE its consumers compile (rule 11):
#      per-edge ordering proven from the stub clocks (a provider's `pacman -U`
#      ends before its consumer's makepkg spawn), plan rows `build-install`,
#      record order topological over the fixture's own edges.
#   c. exactly ONE `pacman -U` at a time (§K.3): transaction windows from the
#      stub log never overlap, every argv is the §K.3 shape, and the
#      `-- <pacman args…>` passthrough (§B.1) lands before the archives.
#   d. force mode bypasses the same-version skip (§B.6 `-Uf` / `f`): checked
#      skips (zero transactions), force installs (exactly one), and the same
#      pair at the `--install-decide` seam.
#   e. install refusal = rc 3 and ZERO pacman calls (rule 25(h), fail-closed):
#      a `-U` refusal reaches neither pacman nor sudo nor the registration
#      (conf byte-identical), and an `-S` install refusal stops the run with
#      the consumer cone never compiling — a build that succeeded still
#      transacts nothing.
#   f. `db.lck` is never deleted (rule 23/§K.3): a stale lock is announced,
#      never touched, and the registration still lands beside it.
#   g. an interrupt mid-install (§I.3/§K.3) rolls the run's IgnorePkg
#      registration back (rule 9's complement: the interrupted transaction
#      installs nothing): the end state keeps none of the run's names — the
#      conf returns to its pre-run bytes, no temp residue, dated pre-image
#      kept — while the run exits 130 with the full record.
#   h. a failed wave rolls back exactly its own IgnorePkg registrations
#      (rule 9's complement, multi-wave partial success): the landed wave
#      keeps its names, the failed wave and the held leftover drop theirs,
#      and an already-current skip keeps its names (it IS installed).
#   i. archive discovery is scoped to the recipe's OWN names inside the
#      shared PKGDEST: a cached sibling archive (no `.SRCINFO` in the
#      running recipe) is never claimed, transacted or registered.
#
# House conventions: `( subshell )` sections (each an isolated scenario with
# its own workspace), inline oracle stubs (§D.2), `fail()` prefixes, and
# tests/lib/rr-v2.bash's `format: 2` parser + run_engine with
# GSA_TEST_ENGINE=gsa. `-U` run records are strict-`format: 2`-parseable
# since the cutover gap-(a) fix: integer budget scalars (a transaction run
# dispatches no lanes — `lanes: 0`) and one plan/outcome row per SUBJECT
# (multi-row candidates — several PGO hits, a split set — collapse in the
# record; the seam's per-candidate §E.2 rows are the first rendering and
# keep full granularity), so every record below parses through rr2_*. The
# helpers `record_scalar`/`record_section` are thin rr2_* wrappers.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-install-v2.XXXXXX")
# root-safe cleanup: engine state under $fixture is root-owned (W5 §B.10)
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# Section filter: GSA_INSTALL_V2_ONLY=<letter> runs exactly one section.
want() { [ -z "${GSA_INSTALL_V2_ONLY:-}" ] || [ "${GSA_INSTALL_V2_ONLY}" = "$1" ]; }

# ─── Stub-knob vocabulary (§D.2: declared here in the change that adds them) ─
rr2_stub_knob GSA_FAKE_PACMAN_SLEEP "gsa-install-v2 pacman stub: stall inside one transaction (interrupt and overlap probes)"
rr2_stub_knob GSA_FAKE_OWNERSHIP_DB "gsa-install-v2 pacman stub: write landed archive metadata to the fixture database"
rr2_stub_knob GSA_FAKE_PACMAN_FAIL_AT "gsa-install-v2 pacman stub: fail the Nth pacman -U transaction of the log (failed-wave rollback probes)"
rr2_stub_knob GSA_FAKE_ELF_PACKAGE "gsa-install-v2 makepkg stub: package id whose archive ships the DT_NEEDED probe ELF"
rr2_stub_knob GSA_FAKE_ELF_SRC "gsa-install-v2 makepkg stub: path of the probe ELF copied into the archive"
rr2_stub_knob GSA_FAKE_PGO_PACKAGE "gsa-install-v2 makepkg stub: package id whose archive ships a baked .gcda destination"
rr2_stub_knob GSA_FAKE_ENGINE_PID "gsa-install-v2 engine wrapper: pidfile of the engine process to signal"

# ─── The engine under test: the INSTALLED binary (contract §L.10 — smoke
# GSA_TEST_GSA_BIN, when already set to an executable, is that engine (the
# rr-v2.bash run_engine convention) and the installed default is skipped.
# The battery path tests the INSTALLED engine (contract §L.10). ─────────────────────────────────────────────────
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

# write_elf64_needed FILE SONAME — a minimal section-less ELF64 (ET_DYN)
# carrying exactly one DT_NEEDED, byte layout after the oracle in
# crates/gsa-recipe/src/elf.rs (ehdr | PT_LOAD | PT_DYNAMIC | dyn entries |
# dynstr). This is the file truth the NEEDED probe (rule 25(e)) reads.
write_elf64_needed() {
    local out=$1 soname=$2
    local dynstr_len=$((${#soname} + 2)) dynstr_off=240 total
    total=$((dynstr_off + dynstr_len))
    u16() { printf "$(printf '\\x%02x\\x%02x' $(($1 & 255)) $((($1 >> 8) & 255)))"; }
    u32() { printf "$(printf '\\x%02x\\x%02x\\x%02x\\x%02x' $(($1 & 255)) $((($1 >> 8) & 255)) $((($1 >> 16) & 255)) $((($1 >> 24) & 255)))"; }
    u64() {
        local v=$1 s='' i
        for i in $(seq 0 7); do s="$s$(printf '\\x%02x' $(((v >> (8 * i)) & 255)))"; done
        printf "$s"
    }
    {
        printf '\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00'
        u16 3; u16 62; u32 1; u64 0; u64 64; u64 0; u32 0
        u16 64; u16 56; u16 2; u16 64; u16 0; u16 0
        u32 1; u32 5; u64 0; u64 0; u64 0; u64 "$total"; u64 "$total"; u64 4096
        u32 2; u32 6; u64 176; u64 176; u64 176; u64 64; u64 64; u64 8
        u64 1; u64 1
        u64 5; u64 "$dynstr_off"
        u64 10; u64 "$dynstr_len"
        u64 0; u64 0
        printf '\x00%s\x00' "$soname"
    } >"$out"
}

# stage_pkginfo STAGE PKGBASE PKGNAME PKGVER EPOCH [PKGLINE…] — the staged
# `.PKGINFO` of one hand-built archive. The canonical version the engine
# derives is EPOCH:PKGVER; every expectation here computes the same string.
stage_pkginfo() {
    local stage=$1 base=$2 name=$3 ver=$4 epoch=$5
    shift 5
    mkdir -p "$stage"
    {
        printf 'pkgbase = %s\n' "$base"
        printf 'pkgname = %s\n' "$name"
        printf 'pkgver = %s\n' "$ver"
        printf 'epoch = %s\n' "$epoch"
        printf 'arch = any\n'
        if [ "$#" -gt 0 ]; then
            printf '%s\n' "$@"
        fi
    } >"$stage/.PKGINFO"
}

# make_archive OUT STAGE — one `.pkg.tar.zst` from a prepared stage dir (a
# single tar pass: a compressed archive can never be appended to). The stage
# is consumed.
make_archive() {
    local out=$1 stage=$2
    mkdir -p "$(dirname "$out")"
    if [ -d "$stage/usr" ]; then
        tar --zstd -cf "$out" -C "$stage" .PKGINFO usr
    else
        tar --zstd -cf "$out" -C "$stage" .PKGINFO
    fi
    rm -rf -- "$stage"
}

# db_install DBROOT NAME FULL-VERSION [PROVIDE…] — one fabricated pacman
# local-DB entry (`<db>/local/<name>-<ver>/{desc,files}`), like the fish-era
# fixtures' DBs (the maintainer's private warehouse: fixtures never read host
# state). The
# entry directory's mtime IS the install date (crates/gsa-install localdb.rs),
# so the caller touches it to place the date against the archive.
db_install() {
    local db=$1 name=$2 version=$3
    shift 3
    local dir="$db/local/$name-$version"
    mkdir -p "$dir"
    {
        printf '%%NAME%%\n%s\n\n' "$name"
        printf '%%VERSION%%\n%s\n\n' "$version"
        printf '%%BASE%%\n%s\n' "$name"
        if [ "$#" -gt 0 ]; then
            printf '\n%%PROVIDES%%\n'
            printf '%s\n' "$@"
        fi
    } >"$dir/desc"
    printf '%%FILES%%\n' >"$dir/files"
    printf '%s\n' "$dir"
}

# write_stub_makepkg DIR — the scenario makepkg: SPAWN/END lines (nanosecond
# timestamps) for dispatch/install-ordering observation, one real
# `.pkg.tar.zst` per build (staged `.PKGINFO`), plus the two payload knobs:
# the DT_NEEDED probe ELF (GSA_FAKE_ELF_PACKAGE/…_SRC) and a baked profiling
# destination (GSA_FAKE_PGO_PACKAGE) — the two refuse-gate witnesses that must
# reach the install decision from a REAL build.
write_stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -eu
id=$(basename "$PWD")
printf 'SPAWN %s %s\n' "$id" "$(date +%s%N)" >>"${GSA_FAKE_SPAWN_LOG:?}"
stage="$PWD/.stage-$id"
mkdir -p "$stage"
{
    printf 'pkgbase = %s\n' "$id"
    printf 'pkgname = %s\n' "$id"
    printf 'pkgver = 1.0.0-1\n'
    printf 'arch = any\n'
} >"$stage/.PKGINFO"
if [ "$id" = "${GSA_FAKE_ELF_PACKAGE:-}" ]; then
    mkdir -p "$stage/usr/lib"
    cp "${GSA_FAKE_ELF_SRC:?}" "$stage/usr/lib/libx.so"
fi
if [ "$id" = "${GSA_FAKE_PGO_PACKAGE:-}" ]; then
    mkdir -p "$stage/usr/lib"
    printf '# baked /home/u/build/train.gcda\n' >"$stage/usr/lib/libp.so"
fi
if [ -d "$stage/usr/lib" ]; then
    tar --zstd -cf "${PKGDEST:?}/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO usr
else
    tar --zstd -cf "${PKGDEST:?}/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
fi
rm -rf "$stage"
printf 'END %s %s\n' "$id" "$(date +%s%N)" >>"${GSA_FAKE_SPAWN_LOG:?}"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# write_stub_sudo DIR — the sudo passthrough stub with an argv log: the
# engine may only ever run `sudo -n <cmd>` (§K.3); the log is the fixture's
# evidence of what (never) escalated.
write_stub_sudo() {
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

# write_stub_pacman DIR — the transaction oracle: one TXN-START / argv /
# TXN-END triple per invocation (nanosecond timestamps: overlap and
# install-ordering asserts read these), a stall inside the transaction
# window (GSA_FAKE_PACMAN_SLEEP) so an interrupt can land mid-`pacman -U`,
# and a failing transaction on demand (GSA_FAKE_PACMAN_FAIL_AT counts this
# log's `pacman -U` transactions — one at a time, §K.3 — and fails the Nth
# after closing its window).
write_stub_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'TXN-START %s\n' "$(date +%s%N)" >>"${GSA_FAKE_PACMAN_LOG:?}"
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
nth=0
case ${1:-} in
-U) nth=$(grep -c '^pacman -U ' "${GSA_FAKE_PACMAN_LOG:?}") ;;
esac
sleep "${GSA_FAKE_PACMAN_SLEEP:-0}"
printf 'TXN-END %s\n' "$(date +%s%N)" >>"${GSA_FAKE_PACMAN_LOG:?}"
if [ "$nth" != 0 ] && [ "$nth" = "${GSA_FAKE_PACMAN_FAIL_AT:-}" ]; then
    exit 1
fi
if [ "$nth" != 0 ] && [ -n "${GSA_FAKE_OWNERSHIP_DB:-}" ]; then
    for archive in "$@"; do
        case $archive in
        *.pkg.tar.zst) ;;
        *) continue ;;
        esac
        info=$(tar --zstd -xOf "$archive" .PKGINFO) || exit 1
        name=$(sed -n 's/^pkgname = //p' <<<"$info")
        version=$(sed -n 's/^pkgver = //p' <<<"$info")
        epoch=$(sed -n 's/^epoch = //p' <<<"$info")
        case $version in
        *:*) ;;
        *) version="${epoch:-0}:$version" ;;
        esac
        entry="$GSA_FAKE_OWNERSHIP_DB/local/$name-$version"
        rm -rf "$entry"
        mkdir -p "$entry" || exit 1
        printf '%%NAME%%\n%s\n\n%%VERSION%%\n%s\n' "$name" "$version" >"$entry/desc"
        depends=$(sed -n 's/^depend = //p' <<<"$info")
        if [ -n "$depends" ]; then
            printf '\n%%DEPENDS%%\n%s\n' "$depends" >>"$entry/desc"
        fi
        if [ -n "${SUDO_UID:-}" ]; then
            chown -R "${SUDO_UID}:${SUDO_GID}" "$entry"
        fi
    done
fi
if [ "$nth" != 0 ] && [ -n "${GSA_FAKE_OWNERSHIP_BLOCK_STATE:-}" ]; then
    mkdir "$GSA_FAKE_OWNERSHIP_BLOCK_STATE/ownership.tmp.$PPID" || exit 1
fi
exit 0
EOF
    chmod +x "$1/bin/pacman"
}

# write_stub_pacman_conf DIR DBROOT — `pacman-conf DBPath` answers the
# fixture's fabricated DB root, never the host's (§D.1 stays pacman-free).
write_stub_pacman_conf() {
    cat >"$1/bin/pacman-conf" <<EOF
#!/usr/bin/env bash
set -u
if [ "\${1:-}" = DBPath ]; then
    printf '%s\n' "$2"
    exit 0
fi
exit 1
EOF
    chmod +x "$1/bin/pacman-conf"
}

# install_ws DIR DBROOT — one workspace with all four stubs on PATH and the
# fixture's fabricated DB wired in. Every run in this fixture goes through it.
install_ws() {
    local ws=$1 db=$2
    write_stub_makepkg "$ws"
    write_stub_sudo "$ws"
    write_stub_pacman "$ws"
    write_stub_pacman_conf "$ws" "$db"
    export PATH="$ws/bin:$PATH"
}

# rows_only — the §E.2 decision rows of a capture, as printed by the seam or
# by a `--dry-run` plan (rows come before the prose/record span; the record's
# plan rows share the framing and are excluded with it).
rows_only() {
    awk '
        /^--- run record begin ---/ || /^Build run: / || /^INFO build-run / { exit }
        /^[A-Za-z0-9@._+-]+ (install|skip|refuse|noop|parked) / { print }
    '
}

# assert_row BLOB SUBJECT DECISION REASON-REGEX WHAT — one decision row
# (§E.2 grammar: `subject decision reason…`, the reason is the remainder).
assert_row() {
    local blob=$1 subject=$2 decision=$3 reason_re=$4 what=$5
    grep < <(printf '%s\n' "$blob" | awk -v s="$subject" -v d="$decision" '
        $1 == s && $2 == d { print; found = 1 }
        END { exit !found }') -Eq "^[^ ]+ $decision $reason_re$" \
        || fail "$what: want row '$subject $decision $reason_re …' (§E.2), got rows:
$blob"
}

# assert_no_row BLOB SUBJECT DECISION WHAT — the row must be absent.
assert_no_row() {
    local blob=$1 subject=$2 decision=$3 what=$4
    if printf '%s\n' "$blob" | awk -v s="$subject" -v d="$decision" '
        $1 == s && $2 == d { found = 1 }
        END { exit !found }'; then
        fail "$what: row '$subject $decision' must be absent (§E.3), got rows:
$blob"
    fi
}

# record_scalar KEY — one scalar of the machine block of a capture, through
# the STRICT `format: 2` parser (rr2_body fails loudly on any grammar break,
# which is exactly the §H.2 conformance check this fixture keeps).
record_scalar() {
    rr2_scalar "$1" <<<"$FIXTURE_OUTPUT"
}

# record_section plan|outcome — one section's rows of the machine block.
record_section() {
    case $1 in
    plan) rr2_plan_rows <<<"$FIXTURE_OUTPUT" ;;
    outcome) rr2_outcome_rows <<<"$FIXTURE_OUTPUT" ;;
    *) fail "record_section: unknown section $1" ;;
    esac
}

# txn_count / txn_argv / txn_intervals — the pacman stub log's facts.
# txn_count counts TRANSACTIONS (`pacman -U`), not invocations: the toolchain
# preflight's read-only `pacman -Q rust-git` probe runs on every build-family
# run (2026-10-14, the probe-gating decision) and is never a transaction.
txn_count() { grep -c '^pacman -U ' "$1" || true; }
txn_argv() { sed -n 's/^pacman //p' "$1"; }
txn_intervals() { awk '/^TXN-START /{print "s", $2} /^TXN-END /{print "e", $2}' "$1"; }

# assert_txn_serial LOG WHAT — no two transaction windows overlap (§K.3),
# and there is at least one window (never a vacuous pass).
assert_txn_serial() {
    local log=$1 what=$2
    txn_intervals "$log" | sort -k2,2n | awk -v what="$what" '
        $1 == "s" && open { printf("%s: transaction windows overlap at %s\n", what, $2) > "/dev/stderr"; bad = 1 }
        $1 == "s" { open = 1; n++ }
        $1 == "e" { open = 0 }
        END {
            if (n == 0) { printf("%s: no transaction recorded\n", what) > "/dev/stderr"; bad = 1 }
            exit bad
        }' || fail "$what: transactions are not serialized (one pacman -U at a time, §K.3):" "$log"
}

# spawn_ts ID LOG — the stub clock of one makepkg spawn; txn_end_for
# ARCHIVE-NAME LOG — the stub clock of the transaction installing it.
spawn_ts() { awk -v id="$1" '$1 == "SPAWN" && $2 == id { print $3; exit }' "$2"; }
txn_end_for() {
    awk -v name="$1" '
        /^pacman / { hit = index($0, name) > 0 }
        /^TXN-END / && hit { print $2; hit = 0 }
    ' "$2"
}

if want a; then
    # ─── 1. decision rows: install / skip / refuse / noop / parked (§E) ─────
    (
        set -euo pipefail
        ws="$fixture/a/ws"
        db="$fixture/a/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        export GSA_FAKE_SPAWN_LOG="$fixture/a/spawn.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/a/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/a/sudo.log"

        ver="1.2.3-4"
        epoch=7
        canon="$epoch:$ver"

        # staged candidates (every archive carries its own .PKGINFO truth)
        for name in one samever doubt abipkg neededpkg pgopkg; do
            mkdir -p "$ws/packages/$name"
        done
        stage="$fixture/a/stage"
        stage_pkginfo "$stage" one one "$ver" "$epoch"
        make_archive "$ws/packages/one/one-$ver-any.pkg.tar.zst" "$stage"
        stage_pkginfo "$stage" samever samever "$ver" "$epoch"
        make_archive "$ws/packages/samever/samever-$ver-any.pkg.tar.zst" "$stage"
        stage_pkginfo "$stage" doubt doubt "$ver" "$epoch"
        make_archive "$ws/packages/doubt/doubt-$ver-any.pkg.tar.zst" "$stage"
        stage_pkginfo "$stage" abipkg abipkg "$ver" "$epoch" 'provides = libfoo.so=2-64'
        make_archive "$ws/packages/abipkg/abipkg-$ver-any.pkg.tar.zst" "$stage"
        write_elf64_needed "$fixture/a/probe.elf" libmissing.so.9
        stage_pkginfo "$stage" neededpkg neededpkg "$ver" "$epoch"
        mkdir -p "$stage/usr/lib"
        cp "$fixture/a/probe.elf" "$stage/usr/lib/libx.so"
        make_archive "$ws/packages/neededpkg/neededpkg-$ver-any.pkg.tar.zst" "$stage"
        stage_pkginfo "$stage" pgopkg pgopkg "$ver" "$epoch"
        mkdir -p "$stage/usr/lib"
        printf '# baked /home/u/build/train.gcda\n' >"$stage/usr/lib/libp.so"
        make_archive "$ws/packages/pgopkg/pgopkg-$ver-any.pkg.tar.zst" "$stage"
        # PGO witness: only an instrumented recipe can leak a payload (§E.3)
        printf 'pkgname=pgopkg\npkgver=1.2.3\npkgrel=4\narch=(any)\nCFLAGS+=" -fprofile-generate=/tmp/p"\n' \
            >"$ws/packages/pgopkg/PKGBUILD"

        # fabricated installed DB (install dates are entry-dir mtimes)
        samever_dir=$(db_install "$db" samever "$canon")
        doubt_dir=$(db_install "$db" doubt "$canon")
        abipkg_dir=$(db_install "$db" abipkg "$canon" 'libfoo.so=1-64')
        touch "$samever_dir" "$abipkg_dir"               # installed "now": not older than the archives
        touch -d '2001-01-01 00:00:00' "$doubt_dir"       # older than the archive: doubt installs

        one="$ws/packages/one/one-$ver-any.pkg.tar.zst"
        same="$ws/packages/samever/samever-$ver-any.pkg.tar.zst"
        doubt="$ws/packages/doubt/doubt-$ver-any.pkg.tar.zst"
        abi="$ws/packages/abipkg/abipkg-$ver-any.pkg.tar.zst"
        needed="$ws/packages/neededpkg/neededpkg-$ver-any.pkg.tar.zst"
        pgo="$ws/packages/pgopkg/pgopkg-$ver-any.pkg.tar.zst"

        # ── install: nothing installed for the name → install ok (both modes)
        run_engine "$ws" --install-decide checked "$one"
        [ "$FIXTURE_RC" = 0 ] || fail "a clean checked plan is rc 0 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" one install 'ok' "checked fresh install (§E.3)"
        run_engine "$ws" --install-decide force "$one"
        [ "$FIXTURE_RC" = 0 ] || fail "a clean force plan is rc 0 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" one install 'ok' "force fresh install (§E.3)"

        # ── skip: same canonical version + install date not older than the
        # archive → `skip already-current <version>` (the version is the one
        # this fixture staged and installed — derived, never pinned)
        run_engine "$ws" --install-decide checked "$same"
        [ "$FIXTURE_RC" = 0 ] || fail "a skip-only plan is rc 0 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" samever skip "already-current $canon" "checked same-version skip (rule 11)"
        assert_no_row "$rows" samever install "checked same-version skip (rule 11)"

        # ── the skip rule's other half: the same version but an OLDER
        # install date is doubt, and doubt installs (rule 11)
        run_engine "$ws" --install-decide checked "$doubt"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" doubt install 'ok' "doubt installs (install date older than the archive)"

        # ── refuse PGO payload (§E.3 pgo-*): one candidate, full rows
        run_engine "$ws" --install-decide checked "$pgo"
        [ "$FIXTURE_RC" = 1 ] || fail "a refusing plan is rc 1 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" pgopkg refuse "pgo-hit $pgo usr/lib/libp.so" "PGO payload refusal (rule 25(h))"
        assert_row "$rows" pgopkg refuse "pgo-instrumented $pgo" "PGO payload refusal (rule 25(h))"

        # ── the ABI provide gate is CONDITIONAL (F1, per the fish oracle's
        # abi_provide_refusals: a move with NOTHING stranded — no linked
        # consumer, no pinner — plans clean). abipkg is alone in this
        # workspace and installed at the same version, so the move stands
        # down and rule 11's same-version skip answers; the refusal row
        # shape stays covered by tests/abi-batch-policy.sh's stranded case.
        run_engine "$ws" --install-decide checked "$abi"
        [ "$FIXTURE_RC" = 0 ] || fail "an unstranded provide move plans clean (F1), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" abipkg skip "already-current $canon" "unstranded provide move stands down to the rule-11 skip (F1)"
        assert_no_row "$rows" abipkg refuse "nothing is stranded, so no abi-soname refusal (F1)"

        # ── refuse NEEDED miss (§E.3 needed): the archive's own ELF member
        # needs a soname nothing resolves (rule 25(b)/(e))
        run_engine "$ws" --install-decide checked "$needed"
        [ "$FIXTURE_RC" = 1 ] || fail "a NEEDED refusal is rc 1 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" neededpkg refuse "needed $needed usr/lib/libx.so libmissing.so.9" "NEEDED-probe refusal (rule 25(e))"

        # ── force bypasses the same-version skip, NEVER the safety gates
        run_engine "$ws" --install-decide force "$same"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" samever install 'ok' "force bypasses the same-version skip (§B.6)"
        for pair in "$pgo|PGO payload|pgopkg" "$needed|NEEDED miss|neededpkg"; do
            arch=${pair%%|*}
            rest=${pair#*|}
            what=${rest%%|*}
            subject=${rest##*|}
            run_engine "$ws" --install-decide force "$arch"
            [ "$FIXTURE_RC" = 1 ] || fail "force must not bypass the $what gate (rc 1, §E.3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
            rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
            printf '%s\n' "$rows" | awk -v s="$subject" '$1 == s && $2 == "refuse" { found = 1 } END { exit !found }' \
                || fail "force must not bypass the $what gate (a refuse row survives force):
$rows"
        done
        # The unstranded provide move is not a safety gate (F1): force skips
        # past rule 11 and installs it.
        run_engine "$ws" --install-decide force "$abi"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" abipkg install 'ok' "force installs an unstranded provide move (F1)"

        # ── noop (§E.3): `empty-list` under -Ua with zero eligible archives.
        # -Ua is force, so the empty plan is a noop, not a refusal (§B.6);
        # the row is printed through the same §E.2 framing.
        empty="$fixture/a/empty-ws"
        make_workspace "$empty" 1 auto low
        install_ws "$empty" "$db"
        mkdir -p "$empty/packages/idle"
        printf 'pkgname=idle\npkgver=1.0.0\npkgrel=1\narch=(any)\n' >"$empty/packages/idle/PKGBUILD"
        set_topology_record "$empty" idle git
        run_engine "$empty" -Ua --dry-run --state-dir "$fixture/a/state" --config "$empty/pacman.conf"
        [ "$FIXTURE_RC" = 0 ] || fail "an empty -Ua plan is a noop, not a failure (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" - noop 'empty-list' "noop empty-list under -Ua (§E.3)"        # An empty list plans ZERO packages: the `-` placeholder subject is
        # a row spelling, never a package, so `packages=` counts real
        # subjects and `order:` keeps the single empty spelling `-`
        # (2026-11-11 blind-review finding: `packages=1`).
        [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = "-" ] \
            || fail "an empty -Ua must record order '-' (§H.2), got '$(rr2_scalar order <<<"$FIXTURE_OUTPUT")'"
        grep -Eq '^INFO build-run packages=0 ' <<<"$FIXTURE_OUTPUT" \
            || fail "an empty -Ua must report packages=0: $FIXTURE_OUTPUT"
        # The `-` placeholder is not a package in the CONTINUATION either:
        # `remaining:` renders the row-derived empty set, and an empty plan
        # with no standalone paths has nothing to replay, so `command:` is
        # OMITTED (§H.2) — the `-` placeholder never becomes a subject a
        # paste exits 2 on ("unknown reference '-'"; blind-review
        # finding, 2026-11-11).
        [ -z "$(rr2_continuation remaining <<<"$FIXTURE_OUTPUT")" ] \
            || fail "an empty -Ua's remaining line must be empty, got: $(rr2_continuation remaining <<<"$FIXTURE_OUTPUT")"
        if grep -q '^command: ' < <(rr2_continuation <<<"$FIXTURE_OUTPUT"); then
            fail "an empty -Ua plan must omit the continuation command: $(rr2_continuation <<<"$FIXTURE_OUTPUT")"
        fi

        # H3 (argv-scoped §H.2): the run carried the one-shot `-Ua` — the
        # not-mirrored line lists exactly that spelling (the one a
        # continuation command would drop) and nothing else.
        [ "$(rr2_continuation not-mirrored <<<"$FIXTURE_OUTPUT")" = "-Ua" ] ||
            fail "a -Ua run's not-mirrored line must be exactly '-Ua', got: $(rr2_continuation not-mirrored <<<"$FIXTURE_OUTPUT")"

        # ── the seam touches nothing (§D.1): every stub log above is still
        # empty (the -S park run below uses its own log paths)
        [ ! -s "$fixture/a/pacman.log" ] || fail "--install-decide touched pacman (§D.1):" "$fixture/a/pacman.log"
        [ ! -s "$fixture/a/sudo.log" ] || fail "--install-decide escalated through sudo (§D.1):" "$fixture/a/sudo.log"
        [ ! -s "$fixture/a/spawn.log" ] || fail "--install-decide ran makepkg (§D.1):" "$fixture/a/spawn.log"

        # ── usage errors are rc 2 and name the argument (§D.1/§E.5)
        run_engine "$ws" --install-decide bogus "$one"
        [ "$FIXTURE_RC" = 2 ] || fail "an unknown mode is rc 2 (§E.5), got $FIXTURE_RC"
        vgrep "$FIXTURE_OUTPUT" -F "unknown mode 'bogus'" >/dev/null \
            || fail "the mode refusal must name the argument: $FIXTURE_OUTPUT"
        run_engine "$ws" --install-decide checked "$ws/packages/one/absent.pkg.tar.zst"
        [ "$FIXTURE_RC" = 2 ] || fail "a missing archive argument is rc 2 (§E.5), got $FIXTURE_RC"
        vgrep "$FIXTURE_OUTPUT" -F "archive not found" >/dev/null \
            || fail "the archive refusal must name the argument as missing (-Qp's vocabulary): $FIXTURE_OUTPUT"
        run_engine "$ws" --install-decide
        [ "$FIXTURE_RC" = 2 ] || fail "an empty argument list is rc 2 (§E.5), got $FIXTURE_RC"

        # ── parked (§E.3/§E.5): the run-record park row of an -S install
        # refusal. The park is also DECISION-row visible: the state root's
        # run-record rows — the build path's park/deferral state — feed
        # DecisionContext.parks, so an install plan reports `parked
        # <reason>` for the parked subject instead of probing or installing
        # its stale twin (the pins below).
        park_ws="$fixture/a/park-ws"
        park_db="$fixture/a/park-db"
        make_workspace "$park_ws" 2 auto low
        install_ws "$park_ws" "$park_db"
        mkdir -p "$park_db"
        add_package "$park_ws" provider "$gsa_meta_any" git
        add_package "$park_ws" consumer "$gsa_meta_any" git
        set_topology_record "$park_ws" consumer git provider
        printf 'CFLAGS+=" -fprofile-generate=/tmp/p"\n' >>"$park_ws/packages/provider/PKGBUILD"
        export GSA_FAKE_SPAWN_LOG="$fixture/a/park-spawn.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/a/park-pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/a/park-sudo.log"
        export GSA_FAKE_PGO_PACKAGE=provider
        : >"$GSA_FAKE_SPAWN_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$park_ws" -S --state-dir "$fixture/a/park-state" --config "$park_ws/pacman.conf" provider consumer
        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the -S park run emitted no complete run record: $FIXTURE_OUTPUT"
        [ "$(rr2_outcome consumer status <<<"$FIXTURE_OUTPUT")" = "parked" ] \
            || fail "the consumer of a refused install must park (§E.3): $FIXTURE_OUTPUT"
        [ "$(rr2_outcome consumer reason <<<"$FIXTURE_OUTPUT")" = "waits-on-failed" ] \
            || fail "the park row must carry waits-on-failed (§H.3): $FIXTURE_OUTPUT"
        if grep -q '^SPAWN consumer ' "$GSA_FAKE_SPAWN_LOG"; then
            fail "a parked consumer must never compile (install-before-dependents, rule 11):" "$GSA_FAKE_SPAWN_LOG"
        fi
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a parked plan transacts nothing (rule 25(h)):" "$GSA_FAKE_PACMAN_LOG"

        # ── the same park as a DECISION row (§E.3/§E.5): the parked
        # subject's stale twin — an instrumented recipe with a baked payload,
        # the exact archive the pgo gate refuses WHEN it is probed (the
        # control below) — must never install over a park.
        twin_stage="$fixture/a/park-twin-stage"
        stage_pkginfo "$twin_stage" consumer consumer "$ver" "$epoch"
        mkdir -p "$twin_stage/usr/lib"
        printf '# baked /home/u/build/train.gcda\n' >"$twin_stage/usr/lib/libc.so"
        twin="$park_ws/packages/consumer/consumer-$ver-any.pkg.tar.zst"
        make_archive "$twin" "$twin_stage"
        # PGO witness: only an instrumented recipe can leak a payload (§E.3)
        printf 'CFLAGS+=" -fprofile-generate=/tmp/p"\n' >>"$park_ws/packages/consumer/PKGBUILD"

        # control: with no park state the twin IS probed — and the pgo gate
        # refuses it (§E.3 pgo-*). This is the probe the park below pre-empts.
        export GSA_STATE_DIR="$fixture/a/no-parks"
        run_engine "$park_ws" --install-decide checked "$twin"
        [ "$FIXTURE_RC" = 1 ] || fail "the stale twin must refuse when probed (control, §E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" consumer refuse "pgo-hit $twin usr/lib/libc.so" "stale-twin control (the pgo gate fires when probed)"
        unset GSA_STATE_DIR

        # the park reports itself: `parked <reason>` (§E.3), never probed
        # (no pgo refusal survives the park), never installed (no install
        # row), and a parked-only plan is rc 0 (§E.5).
        export GSA_STATE_DIR="$fixture/a/park-state"
        run_engine "$park_ws" --install-decide checked "$twin"
        [ "$FIXTURE_RC" = 0 ] || fail "a parked-only plan is rc 0 (§E.5), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)
        assert_row "$rows" consumer parked 'waits-on-failed' "the parked decision row (§E.3/§E.5)"
        assert_no_row "$rows" consumer refuse "a parked subject is never probed (§E.3)"
        assert_no_row "$rows" consumer install "a parked subject is never installed (§E.3)"
        unset GSA_STATE_DIR

        # the production -U flow reports the same park in its record: the
        # plan row records the park (§E.3 "the row records the park"), the
        # stale twin transacts nothing (§E.3), and the run is §G.1's
        # deferral-only class (≥1 parked row, no failed row).
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$park_ws" -U --state-dir "$fixture/a/park-state" --config "$park_ws/pacman.conf" consumer
        [ "$FIXTURE_RC" = 5 ] || fail "a parked-only run is §G.1's deferral-only 5, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the parked -U record must parse strict format: 2 (§H.2): $FIXTURE_OUTPUT"
        [ "$(rr2_plan consumer plan <<<"$FIXTURE_OUTPUT")" = parked ] \
            || fail "the parked subject's plan row must be parked (§H.2): $FIXTURE_OUTPUT"
        [ "$(rr2_plan consumer reason <<<"$FIXTURE_OUTPUT")" = waits-on-failed ] \
            || fail "the park plan row must carry waits-on-failed: $FIXTURE_OUTPUT"
        [ "$(rr2_outcome consumer status <<<"$FIXTURE_OUTPUT")" = parked ] \
            || fail "the park outcome row must be parked (§H.3): $FIXTURE_OUTPUT"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a parked subject's stale twin must never transact (§E.3):" "$GSA_FAKE_PACMAN_LOG"

        # ── self-explaining refusal (§H.2 amendment (a), 2026-10-14): a
        # shrunken split set refuses through its OWN rows (partial-set) and
        # must never synthesize a phantom `empty-list` row — `empty-list`
        # belongs to a genuinely empty candidate plan (the `-Ua` noop above).
        # (Pinned at cutover after a mutation probe showed the fix was
        # uncovered: collapsing the phantom row is what keeps the strict
        # format: 2 grammar — the extra row's `-` subject is not in `order`.)
        shrink="$fixture/a/shrink-ws"
        make_workspace "$shrink" 1 auto low
        install_ws "$shrink" "$db"
        add_package "$shrink" split "$gsa_meta_any" git
        printf 'pkgbase = split\npkgver = 1.0.0\npkgrel = 1\npkgname = split\npkgname = split-libs\narch = any\n' \
            >"$shrink/packages/split/.SRCINFO"
        stage="$fixture/a/shrink-stage"
        stage_pkginfo "$stage" split split 1.0.0-1 0
        make_archive "$shrink/packages/split/split-1.0.0-1-any.pkg.tar.zst" "$stage"
        export GSA_FAKE_PACMAN_LOG="$fixture/a/shrink-pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/a/shrink-sudo.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"
        run_engine "$shrink" -U --state-dir "$fixture/a/shrink-state" --config "$shrink/pacman.conf" split
        [ "$FIXTURE_RC" = 3 ] || fail "a shrunken split set must refuse rc 3 (§G.1), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the self-explaining refusal record must parse strict format: 2 (§H.2): $FIXTURE_OUTPUT"
        grep < <(record_section plan) -Eq '^split refused partial-set ' \
            || fail "the plan must record the partial-set refusal (§H.2): $FIXTURE_OUTPUT"
        if grep -q 'empty-list' <<<"$FIXTURE_OUTPUT"; then
            fail "a self-explaining refusal must never synthesize an empty-list row (§H.2 amendment (a)): $FIXTURE_OUTPUT"
        fi
        [ "$(rr2_outcome split status <<<"$FIXTURE_OUTPUT")" = never-started ] \
            || fail "the refused subject is never-started (§H.3): $FIXTURE_OUTPUT"
        [ "$(rr2_continuation remaining <<<"$FIXTURE_OUTPUT")" = split ] \
            || fail "the refused subject stays in remaining: (§H.2): $FIXTURE_OUTPUT"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a self-explaining refusal transacts nothing (rule 25(h)):" "$GSA_FAKE_PACMAN_LOG"
    )
fi

if want b; then
    # ─── 2. -S installs before consumers compile (rule 11, §B.4) ───────────
    (
        set -euo pipefail
        ws="$fixture/b/ws"
        db="$fixture/b/db"
        make_workspace "$ws" 2 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        export GSA_FAKE_OWNERSHIP_DB="$db"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" app "$gsa_meta_any" git
        add_package "$ws" tool "$gsa_meta_any" git
        add_package "$ws" solo "$gsa_meta_any" git
        set_topology_record "$ws" app git lib
        set_topology_record "$ws" tool git app
        edges="$fixture/b/edges"
        printf 'app lib\ntool app\n' >"$edges"
        export GSA_FAKE_SPAWN_LOG="$fixture/b/spawn.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/b/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/b/sudo.log"
        : >"$GSA_FAKE_SPAWN_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"

        export GSA_CONF_DIR="$fixture/b/.rr2-conf"
        export GSA_BUILD_DIR="$fixture/b/.rr2-build"
        mkdir -p "$GSA_CONF_DIR"
        printf "PACKAGER='site override'\n" >"$GSA_CONF_DIR/gcc-makepkg.conf"
        run_engine "$ws" -S --state-dir "$fixture/b/state" --config "$ws/pacman.conf" lib app tool solo
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/b/output.txt"

        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the -S run emitted no complete run record:" "$fixture/b/output.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "-S install run rc=$FIXTURE_RC, want 0 (§G.1):" "$fixture/b/output.txt"
        build_capture=$FIXTURE_OUTPUT
        run_engine "$ws" -Qd --state-dir "$fixture/b/state" --config "$ws/pacman.conf"
        for name in lib app tool solo; do
            grep -F "ownership owner $name 0:1.0.0-1 current recipe=$name " <<<"$FIXTURE_OUTPUT" >/dev/null \
                || fail "b: missing ownership record for $name: $FIXTURE_OUTPUT"
        done
        # Use the lane's generated config with real makepkg for a tiny
        # split recipe. No dependencies or packages are installed.
        composite="$fixture/b/.rr2-build/lane-makepkg-gcc.conf"
        smoke="$fixture/b/packager-smoke"
        mkdir -p "$smoke"
        (
            cd "$smoke"
            cat >PKGBUILD <<'EOF'
pkgbase=gsa-packager-smoke
pkgname=(gsa-packager-smoke gsa-packager-smoke-docs)
pkgver=1
pkgrel=1
arch=(any)
package_gsa-packager-smoke() {
    install -Dm644 /dev/null "$pkgdir/usr/share/gsa-packager-smoke/data"
}
package_gsa-packager-smoke-docs() {
    install -Dm644 /dev/null "$pkgdir/usr/share/doc/gsa-packager-smoke/data"
}
EOF
            env -u PACKAGER PATH=/usr/bin HOME="$smoke" XDG_CONFIG_HOME="$smoke" \
                PKGDEST="$smoke" BUILDDIR="$smoke" \
                /usr/bin/makepkg --config "$composite" --nodeps --nosign >"$smoke/build.log" 2>&1
        ) || fail "b: real makepkg packager fixture failed:" "$smoke/build.log"
        for name in gsa-packager-smoke gsa-packager-smoke-docs; do
            tar --zstd -xOf "$smoke/$name-1-1-any.pkg.tar.zst" .PKGINFO \
                | grep -Fx 'packager = gsa' >/dev/null \
                || fail "b: archive $name lacks packager = gsa"
        done
        FIXTURE_OUTPUT=$build_capture

        [ "$FIXTURE_RC" = "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" ] \
            || fail "the record's rc scalar disagrees with the process exit code:" "$fixture/b/output.txt"
        [ "$(rr2_scalar outcome <<<"$FIXTURE_OUTPUT")" = "success" ] \
            || fail "a clean -S run must record outcome 'success':" "$fixture/b/output.txt"

        # every package planned as build-install and built+installed clean
        for pkg in lib app tool solo; do
            [ "$(rr2_plan "$pkg" plan <<<"$FIXTURE_OUTPUT")" = "build-install" ] \
                || fail "-S must plan $pkg as build-install (§B.4):" "$fixture/b/output.txt"
            [ "$(rr2_outcome "$pkg" status <<<"$FIXTURE_OUTPUT")" = "succeeded" ] \
                || fail "$pkg did not succeed in the -S run:" "$fixture/b/output.txt"
        done

        # the record's order is a topological order of the fixture's edges
        order=$(rr2_scalar order <<<"$FIXTURE_OUTPUT")
        awk -v order="$order" '
            BEGIN { n = split(order, ids, " "); for (i = 1; i <= n; i++) pos[ids[i]] = i }
            pos[$2] && pos[$1] && !(pos[$2] < pos[$1]) {
                printf("order %s is not topological: %s must precede %s\n", order, $2, $1) > "/dev/stderr"
                bad = 1
            }
            END { exit bad }' "$edges" \
            || fail "the run-record order violates the fixture topology:" "$fixture/b/output.txt"

        # install-before-dependents, proved from the stub clocks: for every
        # build-order edge (consumer prereq) the prereq's pacman -U ENDS
        # before the consumer's makepkg SPAWNs
        while read -r consumer prereq; do
            install_end=$(txn_end_for "$prereq-1.0.0-1-any.pkg.tar.zst" "$GSA_FAKE_PACMAN_LOG")
            consumer_spawn=$(spawn_ts "$consumer" "$GSA_FAKE_SPAWN_LOG")
            [ -n "$install_end" ] || fail "no transaction installed $prereq before $consumer compiled:" "$GSA_FAKE_PACMAN_LOG"
            [ -n "$consumer_spawn" ] || fail "consumer $consumer never compiled:" "$GSA_FAKE_SPAWN_LOG"
            [ "$install_end" -lt "$consumer_spawn" ] \
                || fail "$consumer compiled before $prereq's install landed (rule 11): install ended $install_end, spawn $consumer_spawn" "$GSA_FAKE_PACMAN_LOG"
        done <"$edges"

        # one transaction per installed package (derived from the record's
        # succeeded rows), each naming its package's archive
        expected=$(rr2_outcome_rows <<<"$FIXTURE_OUTPUT" | awk '$2 == "succeeded" { n++ } END { print n + 0 }')
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = "$expected" ] \
            || fail "want $expected pacman -U transactions (one per installed package), got $(txn_count "$GSA_FAKE_PACMAN_LOG"):" "$GSA_FAKE_PACMAN_LOG"
        for pkg in lib app tool solo; do
            txn_argv "$GSA_FAKE_PACMAN_LOG" | grep -F -- "/pkgs/$pkg-" >/dev/null \
                || fail "no transaction named $pkg's archive:" "$GSA_FAKE_PACMAN_LOG"
        done

        # R2-maya-7: the run ANNOUNCES every archive it transacted. An -S
        # run's record rows are BUILD rows (`build-install ok`), so before
        # this a `pacman -U` that rewrote /usr and a plan that stood down
        # reached the operator as the same silence. One `install` event per
        # archive, naming the decision, the package, its version and the
        # archive — derived from what this fixture staged, never a count.
        while read -r pkg; do
            grep < <(grep ' install ' <<<"$FIXTURE_OUTPUT") -Fq \
                "decision=install pkg=$pkg version=0:1.0.0-1 archive=$(realpath "$ws/../.rr2-build/pkgs")/$pkg-1.0.0-1-any.pkg.tar.zst" \
                || fail "b: $pkg's transaction must be announced with its archive (R2-maya-7):" "$fixture/b/output.txt"
        done < <(rr2_outcome_rows <<<"$FIXTURE_OUTPUT" | awk '$2 == "succeeded" { print $1 }')
        # …and the count matches the transactions this run actually ran, so an
        # announcement can never be a claim without a transaction behind it.
        [ "$(grep < <(grep ' install ' <<<"$FIXTURE_OUTPUT") -c 'decision=install')" = "$(txn_count "$GSA_FAKE_PACMAN_LOG")" ] \
            || fail "b: one install announcement per transaction (R2-maya-7):" "$fixture/b/output.txt"

        # …and a run that STANDS DOWN says so, in the same vocabulary. This is
        # the reported case: a re-run of the same selection used to be silent
        # whether it transacted or not. Each archived package now has an
        # installed entry whose install date is newer than the archive it
        # carries, so the checked skip fires and the second run must announce
        # `skip … already-current` per archive and transact nothing (§E.3).
        # `--skip` claims the build so no lane rewrites an archive (a fresh
        # archive mtime would correctly defeat the skip, rule 11).
        for pkg in lib app tool solo; do
            db_install "$db" "$pkg" "0:1.0.0-1" >/dev/null
            touch "$db/local/$pkg-0:1.0.0-1"
        done
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -S --skip --state-dir "$fixture/b/state" \
            --config "$ws/pacman.conf" lib app tool solo
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/b/stand-down.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "b: a stand-down run is rc 0, got $FIXTURE_RC:" "$fixture/b/stand-down.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "b: a stand-down run must not transact:" "$GSA_FAKE_PACMAN_LOG"
        for pkg in lib app tool solo; do
            grep < <(grep ' install ' <<<"$FIXTURE_OUTPUT") -Fq \
                "decision=skip pkg=$pkg version=0:1.0.0-1 archive=$(realpath "$ws/../.rr2-build/pkgs")/$pkg-1.0.0-1-any.pkg.tar.zst reason=already-current_0:1.0.0-1" \
                || fail "b: $pkg's stand-down must be announced as a skip naming its archive (R2-maya-7):" "$fixture/b/stand-down.txt"
        done
        # The two answers never collapse: an install and a stand-down must not
        # read the same anywhere in the run's output.
        if grep < <(grep ' install ' <<<"$FIXTURE_OUTPUT") -q 'decision=install'; then
            fail "b: a stand-down run must announce no install (R2-maya-7):" "$fixture/b/stand-down.txt"
        fi
    )
fi

if want c; then
    # ─── 3. exactly one pacman -U at a time (§K.3) ─────────────────────────
    (
        set -euo pipefail
        ws="$fixture/c/ws"
        db="$fixture/c/db"
        make_workspace "$ws" 2 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        for pkg in p1 p2 p3 p4; do
            add_package "$ws" "$pkg" "$gsa_meta_any" git
        done
        export GSA_FAKE_SPAWN_LOG="$fixture/c/spawn.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/c/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/c/sudo.log"
        # linger inside each transaction so two lanes COULD overlap were the
        # transactions not serialized
        export GSA_FAKE_PACMAN_SLEEP=0.4
        : >"$GSA_FAKE_SPAWN_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"

        run_engine "$ws" -S --state-dir "$fixture/c/state" --config "$ws/pacman.conf" p1 p2 p3 p4 -- --overwrite '*'
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/c/output.txt"

        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the -S run emitted no complete run record:" "$fixture/c/output.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "the serialization run rc=$FIXTURE_RC, want 0:" "$fixture/c/output.txt"

        # no two transaction windows overlap; there were transactions to
        # serialize (one per installed package — derived from the record)
        assert_txn_serial "$GSA_FAKE_PACMAN_LOG" "parallel lanes"
        expected=$(rr2_outcome_rows <<<"$FIXTURE_OUTPUT" | awk '$2 == "succeeded" { n++ } END { print n + 0 }')
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = "$expected" ] \
            || fail "want $expected transactions (one per installed package), got $(txn_count "$GSA_FAKE_PACMAN_LOG"):" "$GSA_FAKE_PACMAN_LOG"

        # every TRANSACTION argv is the §K.3 shape and carries the §B.1
        # `-- <pacman args…>` passthrough verbatim, BEFORE the archives. The
        # toolchain preflight's read-only `pacman -Q rust-git` probe runs on
        # every build-family run (2026-10-14, the probe-gating decision) and
        # is no transaction.
        while read -r argv; do
            case "$argv" in
            "-U --noconfirm --ask 4"*) ;;
            "-Q rust-git") continue ;;
            *) fail "transaction argv is not the §K.3 shape (-U --noconfirm --ask 4 …): $argv" "$GSA_FAKE_PACMAN_LOG" ;;
            esac
            vgrep "$argv" -q -- '--overwrite \* .*\.pkg\.tar\.zst' \
                || fail "the -- passthrough must land before the archives (§B.1): $argv" "$GSA_FAKE_PACMAN_LOG"
        done <<<"$(txn_argv "$GSA_FAKE_PACMAN_LOG")"
    )
fi

if want d; then
    # ─── 4. force bypasses the same-version skip (§B.6 f / §E) ─────────────
    (
        set -euo pipefail
        ws="$fixture/d/ws"
        db="$fixture/d/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        export GSA_FAKE_OWNERSHIP_DB="$db"
        ver="1.2.3-4"
        canon="7:$ver"
        add_package "$ws" pkg "$gsa_meta_any" git
        stage="$fixture/d/stage"
        stage_pkginfo "$stage" pkg pkg "$ver" 7
        make_archive "$ws/packages/pkg/pkg-$ver-any.pkg.tar.zst" "$stage"
        pkgdir=$(db_install "$db" pkg "$canon")
        touch "$pkgdir" # install date now: not older than the archive → already-current
        export GSA_FAKE_PACMAN_LOG="$fixture/d/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/d/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/d/spawn.log"
        archive="$ws/packages/pkg/pkg-$ver-any.pkg.tar.zst"

        # seam pair (§D.1/§E.5)
        run_engine "$ws" --install-decide checked "$archive"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" pkg skip "already-current $canon" "checked skip at the seam"
        run_engine "$ws" --install-decide force "$archive"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" pkg install 'ok' "force install at the seam (§B.6 f)"

        # run pair: checked skips and transacts NOTHING; force installs with
        # exactly one transaction
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -U --state-dir "$fixture/d/state" --config "$ws/pacman.conf" "$archive"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/d/checked.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "a skip-only -U run is rc 0 (§G.1), got $FIXTURE_RC:" "$fixture/d/checked.txt"
        record_section plan | awk -v want="pkg skip already-current $canon" '
            $0 == want { found = 1 } END { exit !found }' \
            || fail "the -U record must plan the same-version skip (§E.3):" "$fixture/d/checked.txt"
        # §H.3: the OUTCOME row says the transaction did not run — one reason
        # key over the evidence, so "did pacman run?" needs no vocabulary.
        grep < <(record_section outcome) -Eq "^pkg succeeded 0 - skipped-current already-current " \
            || fail "the outcome row must name the checked skip (skipped-current):" "$fixture/d/checked.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a skipped package must not transact:" "$GSA_FAKE_PACMAN_LOG"

        [ ! -e "$fixture/d/state/ownership.json" ] || fail "d: a checked skip must not claim ownership"

        run_engine "$ws" -Uf --no-register-ignorepkg --state-dir "$fixture/d/state" --config "$ws/pacman.conf" "$archive"
        [ "$FIXTURE_RC" = 0 ] || fail "d: registration opt-out failed: $FIXTURE_OUTPUT"
        run_engine "$ws" -Qd --state-dir "$fixture/d/state" --config "$ws/pacman.conf"
        grep -Fx "ownership empty no tracked installations" <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "d: registration opt-out claimed ownership: $FIXTURE_OUTPUT"

        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -Uf --state-dir "$fixture/d/state" --config "$ws/pacman.conf" "$archive"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/d/force.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "a forced -U run is rc 0 (§G.1), got $FIXTURE_RC:" "$fixture/d/force.txt"
        record_section plan | awk '$0 == "pkg install ok" { found = 1 } END { exit !found }' \
            || fail "the -Uf record must plan the install (§E.3):" "$fixture/d/force.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 1 ] \
            || fail "force must run exactly one pacman -U, got $(txn_count "$GSA_FAKE_PACMAN_LOG"):" "$GSA_FAKE_PACMAN_LOG"
        txn_argv "$GSA_FAKE_PACMAN_LOG" | grep -F -- "$archive" >/dev/null \
            || fail "the forced transaction must name the archive:" "$GSA_FAKE_PACMAN_LOG"
        # Two outputs from one recipe share the transaction but get separate
        # ownership rows. The dependency path crosses an unowned package.
        stock=$(db_install "$db" stock 0:1-1)
        printf '\n%%DEPENDS%%\nvirtual@abi>=2\nmissing>=5\n' >>"$stock/desc"
        provider=$(db_install "$db" provider 0:1-1 'virtual@abi=2')
        printf '\n%%DEPENDS%%\nstock\n' >>"$provider/desc"
        alternative=$(db_install "$db" alternative 0:1-1 'virtual@abi=3')
        db_install "$db" too-old 0:1-1 'virtual@abi=1' >/dev/null
        stage_pkginfo "$stage" pkg pkg "$ver" 7 'depend = stock'
        make_archive "$archive" "$stage"
        stage_pkginfo "$stage" pkg pkg-docs "$ver" 7 'depend = pkg'
        docs="$ws/packages/pkg/pkg-docs-$ver-any.pkg.tar.zst"
        make_archive "$docs" "$stage"
        printf 'pkgbase = pkg\npkgver = 1.0.0\npkgrel = 1\npkgname = pkg\npkgname = pkg-docs\n' >"$ws/packages/pkg/.SRCINFO"
        run_engine "$ws" -Uf --state-dir "$fixture/d/state" --config "$ws/pacman.conf" "$archive" "$docs"
        [ "$FIXTURE_RC" = 0 ] || fail "d: split transaction failed: $FIXTURE_OUTPUT"
        state="$fixture/d/state"
        snapshot=$(sha256sum "$state/ownership.json")
        db_before=$(find "$db/local" -name desc -exec sha256sum {} + | sort)
        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf" pkg-docs provider
        for expected in \
            "ownership owner pkg-docs $canon current" \
            'ownership live depends pkg-docs pkg pkg' \
            'ownership live depends pkg stock stock' \
            'ownership live depends stock virtual@abi>=2 provider' \
            'ownership live depends stock virtual@abi>=2 alternative' \
            'ownership live depends stock missing>=5 unresolved' \
            'ownership live required-by provider stock virtual@abi>=2'; do
            grep -F "$expected" <<<"$FIXTURE_OUTPUT" >/dev/null || fail "d: missing $expected: $FIXTURE_OUTPUT"
        done
        if grep -F 'too-old' <<<"$FIXTURE_OUTPUT"; then fail "d: old virtual provider passed constraint"; fi
        [ "$(sha256sum "$state/ownership.json")" = "$snapshot" ] || fail "d: query wrote state"
        [ "$(find "$db/local" -name desc -exec sha256sum {} + | sort)" = "$db_before" ] || fail "d: query wrote pacman DB"

        rm -r "$alternative"
        mkdir "$db/local/unreadable"
        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf" pkg-docs
        grep -F 'ownership live unknown' <<<"$FIXTURE_OUTPUT" >/dev/null || fail "d: partial DB must be unknown"
        grep -F 'ownership stored depends stock virtual@abi>=2 alternative' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "d: partial DB lost stored chain"
        run_engine "$ws" -Md --refresh-ownership --state-dir "$state" --config "$ws/pacman.conf"
        [ "$FIXTURE_RC" = 3 ] || fail "d: partial DB must refuse refresh: $FIXTURE_OUTPUT"
        [ "$(sha256sum "$state/ownership.json")" = "$snapshot" ] || fail "d: partial refresh replaced snapshot"
        rmdir "$db/local/unreadable"

        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf" pkg-docs
        grep -Fx 'ownership removed stock virtual@abi>=2 alternative' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "d: provider drift missing: $FIXTURE_OUTPUT"
        db_before=$(find "$db/local" -name desc -exec sha256sum {} + | sort)
        run_engine_user "$ws" -Md --refresh-ownership --dry-run --state-dir "$state" --config "$ws/pacman.conf"
        [ "$FIXTURE_RC" = 0 ] || fail "d: refresh dry-run failed: $FIXTURE_OUTPUT"
        [ "$(sha256sum "$state/ownership.json")" = "$snapshot" ] || fail "d: dry-run wrote ownership state"
        run_engine_user "$ws" -Md --refresh-ownership --state-dir "$state" --config "$ws/pacman.conf"
        [ "$FIXTURE_RC" = 3 ] || fail "d: unprivileged refresh must refuse: $FIXTURE_OUTPUT"
        run_engine "$ws" -Md --refresh-ownership --state-dir "$state" --config "$ws/pacman.conf"
        [ "$FIXTURE_RC" = 0 ] || fail "d: provider refresh failed: $FIXTURE_OUTPUT"
        [ "$(find "$db/local" -name desc -exec sha256sum {} + | sort)" = "$db_before" ] || fail "d: refresh wrote pacman DB"
        snapshot=$(sha256sum "$state/ownership.json")

        # Block the transaction executor's snapshot write without touching the existing snapshot.
        GSA_FAKE_OWNERSHIP_BLOCK_STATE="$state" run_engine "$ws" -Uf --state-dir "$state" \
            --config "$ws/pacman.conf" "$archive" "$docs"
        [ "$FIXTURE_RC" = 0 ] || fail "d: state write failure changed the transaction result: $FIXTURE_OUTPUT"
        grep -F 'install landed; ownership bookkeeping incomplete' <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "d: state write failure was silent: $FIXTURE_OUTPUT"
        [ "$(sha256sum "$state/ownership.json")" = "$snapshot" ] || fail "d: failed write replaced snapshot"
        run_engine "$ws" -Uf --state-dir "$state" --config "$ws/pacman.conf" "$archive" "$docs"
        [ "$FIXTURE_RC" = 0 ] || fail "d: reinstall after state write failure failed: $FIXTURE_OUTPUT"

        rm -r "$pkgdir"
        db_install "$db" pkg "$canon" >/dev/null
        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf" pkg
        grep -F "ownership owner pkg $canon replaced" <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "d: same-version replacement was missed: $FIXTURE_OUTPUT"
        run_engine "$ws" -Md --refresh-ownership --state-dir "$state" --config "$ws/pacman.conf"
        [ "$FIXTURE_RC" = 0 ] || fail "d: refresh failed: $FIXTURE_OUTPUT"
        grep -F 'retire pkg replaced' <<<"$FIXTURE_OUTPUT" >/dev/null || fail "d: refresh did not retire replaced owner"
        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf"
        owners=$(awk '$1 == "ownership" && $2 == "owner" {print $3}' <<<"$FIXTURE_OUTPUT")
        [ "$owners" = pkg-docs ] || fail "d: refresh adopted an untracked package: $FIXTURE_OUTPUT"

    )
fi

if want e; then
    # ─── 5. install refusal = rc 3, pacman-free end to end (rule 25(h)) ────
    (
        set -euo pipefail
        ver="1.2.3-4"

        # ── (i) -U: the refusing plan reaches neither pacman nor sudo nor
        # the registration — the conf is byte-identical afterwards
        ws="$fixture/e/ws"
        db="$fixture/e/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        mkdir -p "$ws/packages/pgopkg"
        stage="$fixture/e/stage"
        stage_pkginfo "$stage" pgopkg pgopkg "$ver" 7
        mkdir -p "$stage/usr/lib"
        printf '# baked /home/u/build/train.gcda\n' >"$stage/usr/lib/libp.so"
        printf '# baked /home/u/build/train2.gcda\n' >"$stage/usr/lib/libq.so"
        make_archive "$ws/packages/pgopkg/pgopkg-$ver-any.pkg.tar.zst" "$stage"
        printf 'pkgname=pgopkg\npkgver=1.2.3\npkgrel=4\narch=(any)\nCFLAGS+=" -fprofile-generate=/tmp/p"\n' \
            >"$ws/packages/pgopkg/PKGBUILD"
        export GSA_FAKE_PACMAN_LOG="$fixture/e/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/e/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/e/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"
        cp "$ws/pacman.conf" "$fixture/e/conf.pre"

        run_engine "$ws" -U --state-dir "$fixture/e/state" --config "$ws/pacman.conf" \
            "$ws/packages/pgopkg/pgopkg-$ver-any.pkg.tar.zst"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/e/output.txt"
        [ "$FIXTURE_RC" = 3 ] || fail "an install refusal is rc 3 (§G.1), got $FIXTURE_RC:" "$fixture/e/output.txt"
        [ "$(record_scalar rc)" = 3 ] || fail "the record's rc scalar must be 3 for a refusal:" "$fixture/e/output.txt"
        [ "$(record_scalar outcome)" = "refused" ] || fail "the record must record outcome 'refused':" "$fixture/e/output.txt"
        grep < <(record_section outcome) -q ' install-refused pgo-' \
            || fail "the refusal rows must carry install-refused reasons (§H.3):" "$fixture/e/output.txt"
        # Two PGO hits = two §E.2 decision rows but ONE record row per
        # SUBJECT (§H.2; the collapse the strict parser above enforces):
        # both hit members survive in the joined reason.
        [ "$(record_section plan | wc -l)" = 1 ] \
            || fail "a multi-row candidate must collapse to one plan row (§H.2): $(record_section plan)" "$fixture/e/output.txt"
        [ "$(record_section outcome | wc -l)" = 1 ] \
            || fail "a multi-row candidate must collapse to one outcome row (§H.2): $(record_section outcome)" "$fixture/e/output.txt"
        plan_row=$(record_section plan)
        case $plan_row in
        *libp.so*libq.so*) ;;
        *) fail "the collapsed plan row must keep both PGO hit reasons: $plan_row" "$fixture/e/output.txt" ;;
        esac
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a refusing plan is pacman-free end to end (rule 25(h)):" "$GSA_FAKE_PACMAN_LOG"
        [ ! -s "$GSA_FAKE_SUDO_LOG" ] \
            || fail "a refusing plan must not even probe sudo (refusal precedes preflight):" "$GSA_FAKE_SUDO_LOG"
        cmp -s "$ws/pacman.conf" "$fixture/e/conf.pre" \
            || fail "a refusing plan must never rewrite the IgnorePkg closure:" "$ws/pacman.conf"

        # ── (ii) -S: a build that SUCCEEDED still transacts nothing when its
        # install refuses (NEEDED gate), the run exits 3 (§G.1 refusal class),
        # and the consumer cone never compiles
        ws2="$fixture/e/ws2"
        db2="$fixture/e/db2"
        make_workspace "$ws2" 2 auto low
        install_ws "$ws2" "$db2"
        mkdir -p "$db2"
        add_package "$ws2" provider "$gsa_meta_any" git
        add_package "$ws2" consumer "$gsa_meta_any" git
        set_topology_record "$ws2" consumer git provider
        write_elf64_needed "$fixture/e/probe.elf" libmissing.so.9
        export GSA_FAKE_SPAWN_LOG="$fixture/e/spawn2.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/e/pacman2.log"
        export GSA_FAKE_SUDO_LOG="$fixture/e/sudo2.log"
        export GSA_FAKE_ELF_PACKAGE=provider
        export GSA_FAKE_ELF_SRC="$fixture/e/probe.elf"
        : >"$GSA_FAKE_SPAWN_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"

        run_engine "$ws2" -S --state-dir "$fixture/e/state2" --config "$ws2/pacman.conf" provider consumer
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/e/output2.txt"
        rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
            || fail "the refusing -S run emitted no complete run record:" "$fixture/e/output2.txt"
        [ "$FIXTURE_RC" = 3 ] || fail "an -S install refusal is rc 3 (§G.1), got $FIXTURE_RC:" "$fixture/e/output2.txt"
        [ "$FIXTURE_RC" = "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" ] \
            || fail "the record's rc scalar disagrees with the process exit code:" "$fixture/e/output2.txt"
        grep < <(rr2_outcome provider reason <<<"$FIXTURE_OUTPUT") -q '^install-refused needed ' \
            || fail "the refusing row must name the NEEDED gate (§H.3):" "$fixture/e/output2.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "a refusing -S plan is pacman-free (rule 25(h)):" "$GSA_FAKE_PACMAN_LOG"
        if grep -q '^SPAWN consumer ' "$GSA_FAKE_SPAWN_LOG"; then
            fail "a consumer of a refused install must never compile (rule 25(h)):" "$GSA_FAKE_SPAWN_LOG"
        fi
    )
fi

if want f; then
    # ─── 6. db.lck is never deleted (rule 23, §K.3) ────────────────────────
    (
        set -euo pipefail
        ws="$fixture/f/ws"
        db="$fixture/f/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        export GSA_FAKE_PACMAN_LOG="$fixture/f/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/f/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/f/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"

        # a STALE lock (present, no live holder): the registration announces
        # it, proceeds, and never touches the file
        printf 'fixture lock marker\n' >"$db/db.lck"
        cp "$db/db.lck" "$fixture/f/db.lck.pre"
        run_engine "$ws" --install-register "$ws/pacman.conf" fixture alpha beta
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/f/output.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "the registration seam is rc 0 (§D.1), got $FIXTURE_RC:" "$fixture/f/output.txt"
        vgrep "$FIXTURE_OUTPUT" -F 'without touching it' >/dev/null \
            || fail "a stale db.lck must be announced as never touched (rule 23):" "$fixture/f/output.txt"
        cmp -s "$db/db.lck" "$fixture/f/db.lck.pre" \
            || fail "the registration deleted or rewrote db.lck (it must never be deleted):" "$db/db.lck"
        grep -q '^IgnorePkg = alpha beta$' "$ws/pacman.conf" \
            || fail "the registration must still land beside the untouched lock:" "$ws/pacman.conf"
    )
fi

if want g; then
    # ─── 7. interrupt mid-install: no half-registered IgnorePkg (§I.3/§K.3) ─
    (
        set -euo pipefail
        ws="$fixture/g/ws"
        db="$fixture/g/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        ver="1.2.3-4"
        # two archives whose names do not collapse (pkgbase ≠ pkgname): the
        # registration must land ALL FOUR names or none (atomic rewrite,
        # never a subset)
        mkdir -p "$ws/packages/alpha" "$ws/packages/beta"
        stage="$fixture/g/stage"
        stage_pkginfo "$stage" alpha alpha-out "$ver" 7
        make_archive "$ws/packages/alpha/alpha-$ver-any.pkg.tar.zst" "$stage"
        stage_pkginfo "$stage" beta beta-out "$ver" 7
        make_archive "$ws/packages/beta/beta-$ver-any.pkg.tar.zst" "$stage"
        expected_names="$fixture/g/expected-names"
        printf 'alpha\nalpha-out\nbeta\nbeta-out\n' | sort >"$expected_names"
        export GSA_FAKE_PACMAN_LOG="$fixture/g/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/g/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/g/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        # linger inside the transaction so the signal lands mid-`pacman -U`
        export GSA_FAKE_PACMAN_SLEEP=20
        cp "$ws/pacman.conf" "$fixture/g/conf.pre"

        # the engine needs one SIGINT mid-transaction; run_engine performs the
        # invocation while a wrapper records the engine pid (exec keeps it)
        pidfile="$fixture/g/engine.pid"
        wrap="$fixture/g/gsa-wrap"
        cat >"$wrap" <<EOF
#!/usr/bin/env bash
printf '%s\n' "\$\$" > "\${GSA_FAKE_ENGINE_PID:?}"
exec "$GSA_TEST_GSA_BIN" "\$@"
EOF
        chmod +x "$wrap"
        (
            for _ in $(seq 1 400); do [ -s "$pidfile" ] && break; sleep 0.025; done
            [ -s "$pidfile" ] || exit 0
            for _ in $(seq 1 800); do
                grep -q '^TXN-START ' "$GSA_FAKE_PACMAN_LOG" 2>/dev/null && break
                sleep 0.025
            done
            # the engine is root under W5 (run_engine's sudo) — signal it
            # through the host's REAL sudo, never the PATH stub
            /usr/bin/sudo -n kill -INT "$(cat "$pidfile")" 2>/dev/null || true
        ) &
        watcher=$!
        GSA_TEST_GSA_BIN="$wrap" GSA_FAKE_ENGINE_PID="$pidfile" run_engine "$ws" -Uf \
            --state-dir "$fixture/g/state" --config "$ws/pacman.conf" \
            "$ws/packages/alpha/alpha-$ver-any.pkg.tar.zst" "$ws/packages/beta/beta-$ver-any.pkg.tar.zst"
        kill "$watcher" 2>/dev/null || true
        wait "$watcher" 2>/dev/null || true
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/g/output.txt"

        # the signal landed mid-transaction (the stub had opened one)
        grep -q '^TXN-START ' "$GSA_FAKE_PACMAN_LOG" \
            || fail "the interrupt did not land mid-install (no transaction started):" "$GSA_FAKE_PACMAN_LOG"

        # §I.3: rc 130 with the FULL record emitted first (inline fields: a
        # -U record renders `lanes: -`, which rr2_* rejects)
        [ "$FIXTURE_RC" = 130 ] || fail "an interrupted run exits 130 (§G.1), got $FIXTURE_RC:" "$fixture/g/output.txt"
        [ "$(record_scalar rc)" = 130 ] || fail "the record's rc scalar must be 130:" "$fixture/g/output.txt"
        [ "$(record_scalar outcome)" = "interrupted" ] || fail "the record must record outcome 'interrupted':" "$fixture/g/output.txt"
        grep -q '^--- run record begin ---$' "$fixture/g/output.txt" \
            && grep -q '^--- run record end ---$' "$fixture/g/output.txt" \
            || fail "the interrupted run must emit the full record (§I.3):" "$fixture/g/output.txt"
        grep < <(record_section outcome) -q '^alpha interrupted 130 ' \
            || fail "the interrupted install rows must carry a signal lane code (§F.1):" "$fixture/g/output.txt"

        # rule 9's complement: the interrupted transaction installed
        # NOTHING, so the whole registration write set rolls back — the
        # closure keeps none of the run's names (derived from the staged
        # .PKGINFOs), the conf is back to its pre-run bytes, and no temp
        # name survives the atomic rewrite
        closure="$fixture/g/closure"
        sed -n 's/^IgnorePkg = //p' "$ws/pacman.conf" | tr ' ' '\n' | sed '/^$/d' | sort >"$closure"
        leaked=$(comm -12 "$expected_names" "$closure" | tr '\n' ' ' | sed 's/ $//')
        [ -z "$leaked" ] \
            || fail "an interrupted transaction installs nothing — its IgnorePkg registrations must roll back (still registered: $leaked):" "$ws/pacman.conf"
        cmp -s "$ws/pacman.conf" "$fixture/g/conf.pre" \
            || fail "the rollback must return the conf to its pre-run bytes:" "$ws/pacman.conf"
        grep -q '^\[options\]$' "$ws/pacman.conf" \
            || fail "the rewritten conf lost its [options] section:" "$ws/pacman.conf"
        if grep < <(find "$ws" -maxdepth 1 -name '.gsa-ignorepkg.tmp.*' -print -quit) -q .; then
            fail "the atomic registration left a temp name beside the conf:" "$ws"
        fi
        if ! ls "$ws"/pacman.conf.bak-* >/dev/null 2>&1; then
            fail "the registration must leave its dated pre-image backup:" "$ws"
        fi
    )
fi

if want h; then
    # ─── 8. a failed wave rolls back exactly its own IgnorePkg
    # registrations (rule 9's complement, multi-wave partial success) ────
    (
        set -euo pipefail
        ws="$fixture/h/ws"
        db="$fixture/h/db"
        state="$fixture/h/state"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        export GSA_FAKE_OWNERSHIP_DB="$db"
        ver="1.0.0-1"

        # Two disjoint swap waves (lib1←app1, lib2←app2 — the stale `:=`
        # records below move both providers' tokens) plus a leftover install
        # and an already-current skip: three staged groups, the SECOND
        # transaction (the lib2 wave) fails, so the leftover group is held
        # and never starts (§H.3).
        for id in lib1 app1 lib2 app2 solo skipper; do
            add_package "$ws" "$id" "$gsa_meta_any" git
            stage="$fixture/h/stage-$id"
            stage_pkginfo "$stage" "$id" "$id" "$ver" 0
            make_archive "$ws/packages/$id/$id-$ver-any.pkg.tar.zst" "$stage"
        done
        set_topology_record "$ws" app1 git lib1
        set_topology_record "$ws" app2 git lib2

        # skipper is already current: same canonical version (0:pkgver),
        # installed "now" — not older than its archive
        skipper_dir=$(db_install "$db" skipper "0:$ver")
        touch "$skipper_dir"

        # Stale `:=` records — the providers' archives carry derived tokens,
        # so both providers move and stage one swap wave each (plan §4.3).
        # (W5: seeded through the real sudo — state/ is engine-owned.)
        /usr/bin/sudo -n mkdir -p "$state/abi"
        printf 'app1|0:%s|lib1|stale1\napp2|0:%s|lib2|stale2\n' "$ver" "$ver" \
            | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        export GSA_FAKE_PACMAN_LOG="$fixture/h/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/h/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/h/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"
        export GSA_FAKE_PACMAN_FAIL_AT=2

        run_engine "$ws" -U --state-dir "$state" --config "$ws/pacman.conf" \
            "$ws/packages/lib1/lib1-$ver-any.pkg.tar.zst" \
            "$ws/packages/app1/app1-$ver-any.pkg.tar.zst" \
            "$ws/packages/lib2/lib2-$ver-any.pkg.tar.zst" \
            "$ws/packages/app2/app2-$ver-any.pkg.tar.zst" \
            "$ws/packages/solo/solo-$ver-any.pkg.tar.zst" \
            "$ws/packages/skipper/skipper-$ver-any.pkg.tar.zst"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/h/output.txt"
        [ "$FIXTURE_RC" = 4 ] || fail "h: a run with a failed transaction is rc 4 (§G.1), got $FIXTURE_RC:" "$fixture/h/output.txt"
        [ "$(record_scalar rc)" = 4 ] || fail "h: the record's rc scalar must be 4:" "$fixture/h/output.txt"
        [ "$(record_scalar outcome)" = "failed" ] || fail "h: the record must record outcome 'failed':" "$fixture/h/output.txt"

        # the wave shape derives from this scenario's own topology and
        # records: two swap waves stage two transactions (the second is the
        # failing one) and the leftover group is HELD — never started
        # (§H.3), so it transacts nothing
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 2 ] \
            || fail "h: the run must stage one transaction per swap wave (2 pacman -U calls):" "$GSA_FAKE_PACMAN_LOG"
        [ "$(rr2_outcome lib1 reason <<<"$FIXTURE_OUTPUT")" = "ok" ] \
            || fail "h: the first wave landed (lib1 ok):" "$fixture/h/output.txt"
        case $(rr2_outcome lib2 reason <<<"$FIXTURE_OUTPUT") in
        install-failed*) ;;
        *) fail "h: the second wave's transaction failed (lib2 install-failed …):" "$fixture/h/output.txt" ;;
        esac
        [ "$(rr2_outcome solo reason <<<"$FIXTURE_OUTPUT")" = "held-after-install-failed" ] \
            || fail "h: the leftover group must be held after the failed wave (never started):" "$fixture/h/output.txt"

        # Multi-wave partial success (rule 9's complement): the landed wave
        # and the already-current skip stay registered (they ARE installed);
        # the failed wave and the held leftover roll back. Every set is
        # DERIVED from the staged .PKGINFOs and this scenario's roles.
        closure="$fixture/h/closure"
        sed -n 's/^IgnorePkg = //p' "$ws/pacman.conf" | tr ' ' '\n' | sed '/^$/d' | sort >"$closure"
        printf 'app1\nlib1\nskipper\n' | sort >"$fixture/h/kept"
        printf 'app2\nlib2\nsolo\n' | sort >"$fixture/h/gone"
        missing=$(comm -23 "$fixture/h/kept" "$closure" | tr '\n' ' ' | sed 's/ $//')
        [ -z "$missing" ] \
            || fail "h: the landed wave's and the skip's names must stay registered (missing: $missing):" "$ws/pacman.conf"
        leaked=$(comm -12 "$fixture/h/gone" "$closure" | tr '\n' ' ' | sed 's/ $//')
        [ -z "$leaked" ] \
            || fail "h: the failed wave and the held leftover must roll their IgnorePkg registrations back (leaked: $leaked):" "$ws/pacman.conf"
        run_engine "$ws" -Qd --state-dir "$state" --config "$ws/pacman.conf"
        owners=$(awk '$1 == "ownership" && $2 == "owner" {print $3}' <<<"$FIXTURE_OUTPUT")
        [ "$owners" = $'app1\nlib1' ] || fail "h: only the landed wave may own packages: $FIXTURE_OUTPUT"

    )
fi

if want i; then
    # ─── 9. discovery is scoped to the recipe's OWN names (shared PKGDEST) ──
    # W4 moved every archive into ONE build-user PKGDEST shared by all
    # recipes. With no committed `.SRCINFO`, discovery once had no name
    # expectation and therefore claimed EVERY readable archive in that
    # shared cache: a sibling recipe's archive became this run's set, so a
    # healthy recipe refused `mixed-versions`/`partial-set` and the binpkg
    # index grew a duplicate row for an archive it never built (2026-11-11
    # blind-review findings). The expectation is the PKGBUILD's own
    # `pkgname` (scalar or split array), else the recipe directory's name.
    (
        set -euo pipefail
        ws="$fixture/i/ws"
        db="$fixture/i/db"
        make_workspace "$ws" 1 1 low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        add_package "$ws" mine "$gsa_meta_any" git
        add_package "$ws" other "$gsa_meta_any" git
        export GSA_FAKE_SPAWN_LOG="$fixture/i/spawn.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/i/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/i/sudo.log"
        : >"$GSA_FAKE_SPAWN_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"

        # The lane's archive lands in the SHARED PKGDEST the composite
        # config sets (`GSA_LANE_PKGDEST`), never in the recipe dir.
        cat >"$ws/bin/makepkg" <<'PKG'
#!/usr/bin/env bash
set -eu
id=$(basename "$PWD")
printf 'SPAWN %s\n' "$id" >>"${GSA_FAKE_SPAWN_LOG:?}"
stage="$PWD/.stage-$id"
mkdir -p "$stage" "${GSA_LANE_PKGDEST:?}"
printf 'pkgbase = %s\npkgname = %s\npkgver = 1.0-1\narch = any\n' "$id" "$id" >"$stage/.PKGINFO"
tar --zstd -cf "$GSA_LANE_PKGDEST/$id-1.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
rm -rf "$stage"
exit 0
PKG
        chmod +x "$ws/bin/makepkg"

        # A sibling recipe's archive is already cached, at a HIGHER version
        # than anything this run builds (never this recipe's output).
        pkgs="$ws/../.rr2-build/pkgs"
        mkdir -p "$pkgs"
        mkdir -p "$fixture/i/foreign"
        printf 'pkgbase = other\npkgname = other\npkgver = 9.0-1\narch = any\n' \
            >"$fixture/i/foreign/.PKGINFO"
        tar --zstd -cf "$pkgs/other-9.0-1-any.pkg.tar.zst" -C "$fixture/i/foreign" .PKGINFO

        run_engine "$ws" -S --state-dir "$fixture/i/state" --config "$ws/pacman.conf" mine
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/i/output.txt"
        [ "$FIXTURE_RC" = 0 ] \
            || fail "i: a healthy recipe must not inherit a cached sibling's archive (rc 0 wanted):" "$fixture/i/output.txt"
        [ "$(rr2_plan mine plan <<<"$FIXTURE_OUTPUT")" = "build-install" ] \
            || fail "i: mine must plan build-install:" "$fixture/i/output.txt"

        # Exactly one transaction, carrying this recipe's archive only.
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 1 ] \
            || fail "i: exactly one pacman -U transaction expected:" "$GSA_FAKE_PACMAN_LOG"
        mine_archive=$(printf 'mine-1.0-1-any.pkg.tar.zst')
        grep '^pacman -U ' "$GSA_FAKE_PACMAN_LOG" | grep -F "$mine_archive" >/dev/null \
            || fail "i: the transaction must install this recipe's own archive:" "$GSA_FAKE_PACMAN_LOG"
        if grep '^pacman -U ' "$GSA_FAKE_PACMAN_LOG" | grep -F 'other-9.0-1-any.pkg.tar.zst' >/dev/null; then
            fail "i: a cached sibling archive must never be transacted:" "$GSA_FAKE_PACMAN_LOG"
        fi

        # One side-car row per recipe: the sibling archive is not this
        # recipe's instance (a duplicate row made retention and -Q double).
        GSA_CONF="$ws/../.rr2-conf/gsa.conf" GSA_STATE_DIR="$fixture/i/state" \
            run_engine_user "$ws" -Qb
        [ "$FIXTURE_RC" = 0 ] || fail "i: -Qb rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        rows=$(grep -c '^mine|' <<<"$FIXTURE_OUTPUT" || true)
        [ "$rows" = 1 ] \
            || fail "i: the index must hold exactly one row for mine (got $rows): $FIXTURE_OUTPUT"
        if grep -q '^other|' <<<"$FIXTURE_OUTPUT"; then
            fail "i: a cached sibling's archive must not be registered to this recipe: $FIXTURE_OUTPUT"
        fi

        rows=$(grep -c '^mine|' <<<"$FIXTURE_OUTPUT" || true)
        [ "$rows" = 1 ] \
            || fail "i: the index must hold exactly one row for mine (got $rows): $FIXTURE_OUTPUT"
        if grep -q '^other|' <<<"$FIXTURE_OUTPUT"; then
            fail "i: a cached sibling's archive must not be registered to this recipe: $FIXTURE_OUTPUT"
        fi

        # A STALE HIGHER-VERSION archive lying in the recipe dir must never
        # hijack the install: the lane just wrote 1.0-1, and the newest file
        # is that build (2026-11-11 blind-review finding: a build of 1.3
        # installed 9.9 from the recipe directory).
        mkdir -p "$fixture/i/stale"
        printf 'pkgbase = mine\npkgname = mine\npkgver = 9.9-1\narch = any\n' \
            >"$fixture/i/stale/.PKGINFO"
        tar --zstd -cf "$ws/packages/mine/mine-9.9-1-any.pkg.tar.zst" \
            -C "$fixture/i/stale" .PKGINFO
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -Sf --leaf --state-dir "$fixture/i/state2" \
            --config "$ws/pacman.conf" mine
        [ "$FIXTURE_RC" -eq 0 ] \
            || fail "i: a stale higher-version neighbour must not fail the run: $FIXTURE_OUTPUT"
        grep '^pacman -U ' "$GSA_FAKE_PACMAN_LOG" | grep -F 'mine-1.0-1-any.pkg.tar.zst' >/dev/null \
            || fail "i: the archive the lane just built must be the one installed:" "$GSA_FAKE_PACMAN_LOG"
        if grep '^pacman -U ' "$GSA_FAKE_PACMAN_LOG" | grep -F 'mine-9.9-1-any.pkg.tar.zst' >/dev/null; then
            fail "i: a stale higher-version archive in the recipe dir was installed:" "$GSA_FAKE_PACMAN_LOG"
        fi
    )
fi

if want j; then
    # ─── 10. an unreadable archive is not an absent one (rule 71) ─────────
    # A truncated archive used to vanish from discovery, so `-Uf <ref>`
    # planned an empty list, Force turned it into `noop`, and the run exited
    # 0 having installed nothing (blind-review finding, 2026-11-11).
    (
        set -euo pipefail
        ws="$fixture/j/ws"
        db="$fixture/j/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        ver="1.0-1"
        add_package "$ws" solo "$gsa_meta_any" git
        archive="$ws/packages/solo/solo-$ver-any.pkg.tar.zst"
        stage_pkginfo "$fixture/j/stage" solo solo "$ver" 7
        make_archive "$archive" "$fixture/j/stage"
        truncate -s 40 "$archive"
        export GSA_FAKE_PACMAN_LOG="$fixture/j/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/j/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/j/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"

        run_engine "$ws" -Uf --state-dir "$fixture/j/state" --config "$ws/pacman.conf" solo
        [ "$FIXTURE_RC" = 3 ] \
            || fail "j: an unreadable archive must refuse rc 3, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep < <(record_section plan) -Fq "solo refused unreadable $archive" \
            || fail "j: the refusal must name the unreadable archive: $(record_section plan)"
        [ ! -s "$GSA_FAKE_PACMAN_LOG" ] \
            || fail "j: a refused plan must stay pacman-free: $(cat "$GSA_FAKE_PACMAN_LOG")"
        [ ! -s "$GSA_FAKE_SUDO_LOG" ] \
            || fail "j: a refused plan must stay sudo-free: $(cat "$GSA_FAKE_SUDO_LOG")"
    )
fi

if want k; then
    # ─── 11. a silent transaction failure is not a lost credential ────────
    # sudo runs with `-n`, so a credential problem always speaks; a pacman
    # that exits 1 with no output used to be reported as "sudo credential
    # expired", halting dispatch for a hiccup (blind-review 2026-11-11).
    (
        set -euo pipefail
        ws="$fixture/k/ws"
        db="$fixture/k/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        add_package "$ws" quiet "$gsa_meta_any" git
        archive="$ws/packages/quiet/quiet-1.0-1-any.pkg.tar.zst"
        stage_pkginfo "$fixture/k/stage" quiet quiet "1.0-1" 0
        make_archive "$archive" "$fixture/k/stage"

        # The fixture's own pacman stub answers every query; only the
        # transaction dies silently.
        mkdir -p "$fixture/k/bin"
        cat >"$fixture/k/bin/pacman" <<STUB
#!/usr/bin/env bash
for arg in "\$@"; do
    [ "\$arg" = "-U" ] && exit 1
done
exec "$ws/bin/pacman" "\$@"
STUB
        chmod +x "$fixture/k/bin/pacman"
        export PATH="$fixture/k/bin:$PATH"
        export GSA_FAKE_SUDO_LOG="$fixture/k/sudo.log"
        export GSA_FAKE_PACMAN_LOG="$fixture/k/pacman.log"
        : >"$GSA_FAKE_SUDO_LOG"
        : >"$GSA_FAKE_PACMAN_LOG"

        run_engine "$ws" -Uf --state-dir "$fixture/k/state" --config "$ws/pacman.conf" "$archive"
        [ "$FIXTURE_RC" = 4 ] \
            || fail "k: a failed transaction is rc 4, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep < <(record_section outcome) -Fq 'install-failed pacman -U exited 1 with no output' \
            || fail "k: the failure must name the silent exit, got: $(record_section outcome)"
        if grep -qF 'sudo credential' <<<"$FIXTURE_OUTPUT"; then
            fail "k: a silent pacman failure must not be blamed on sudo credentials: $FIXTURE_OUTPUT"
        fi
    )
fi

if want l; then
    # ─── 12. a live database lock is waited for, never deleted ────────────
    # `-U` with the name already registered used to fire the transaction into
    # a live `db.lck` and report pacman's "you can remove …" line as the
    # reason — an invitation to delete a LIVE lock (blind-review 2026-11-11).
    (
        set -euo pipefail
        ws="$fixture/l/ws"
        db="$fixture/l/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        add_package "$ws" locky "$gsa_meta_any" git
        archive="$ws/packages/locky/locky-1.0-1-any.pkg.tar.zst"
        stage_pkginfo "$fixture/l/stage" locky locky "1.0-1" 0
        make_archive "$archive" "$fixture/l/stage"

        # A pacman that always answers the lock error (with the misleading
        # tail pacman itself prints).
        mkdir -p "$fixture/l/bin"
        cat >"$fixture/l/bin/pacman" <<STUB
#!/usr/bin/env bash
for arg in "\$@"; do
    if [ "\$arg" = "-U" ]; then
        echo "error: failed to init transaction (unable to lock database)" >&2
        echo "  if you're sure a package manager is not already running, you can remove /var/lib/pacman/db.lck." >&2
        exit 1
    fi
done
exec "$ws/bin/pacman" "\$@"
STUB
        chmod +x "$fixture/l/bin/pacman"
        export PATH="$fixture/l/bin:$PATH"
        export GSA_FAKE_PACMAN_LOG="$fixture/l/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/l/sudo.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"

        run_engine "$ws" -Uf --state-dir "$fixture/l/state" --config "$ws/pacman.conf" "$archive"
        [ "$FIXTURE_RC" = 4 ] \
            || fail "l: a lock failure is rc 4, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        grep < <(record_section outcome) -Fq 'another package manager holds the database lock' \
            || fail "l: the failure must name the live lock, got: $(record_section outcome)"
        grep < <(record_section outcome) -Fq 'never delete' \
            || fail "l: the failure must say not to delete the lock, got: $(record_section outcome)"
        if grep -qF 'you can remove' <<<"$FIXTURE_OUTPUT"; then
            fail "l: pacman's 'you can remove db.lck' line must never be forwarded: $FIXTURE_OUTPUT"
        fi
    )
fi

if want m; then
    # ─── 13. a STALE db.lck is refused by name, before the build ──────────
    # A stale lock (present, no live holder) was announced, then pacman -U
    # failed on the FILE and the record blamed a LIVE package manager with
    # "wait for it to finish and retry" — advice that can never terminate,
    # after a whole run's builds were wasted (blind-review 2026-11-11,
    # ci-fleet-operator).
    (
        set -euo pipefail
        ws="$fixture/m/ws"
        db="$fixture/m/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        add_package "$ws" staley "$gsa_meta_any" git
        archive="$ws/packages/staley/staley-1.0-1-any.pkg.tar.zst"
        stage_pkginfo "$fixture/m/stage" staley staley "1.0-1" 0
        make_archive "$archive" "$fixture/m/stage"
        export GSA_FAKE_PACMAN_LOG="$fixture/m/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/m/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/m/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SPAWN_LOG"

        # (i) the lock is stale BEFORE the run: refused at the install
        # preflight, so nothing compiles and nothing transacts.
        printf 'fixture lock marker\n' >"$db/db.lck"
        cp "$db/db.lck" "$fixture/m/db.lck.pre"
        run_engine "$ws" -S --state-dir "$fixture/m/state" --config "$ws/pacman.conf" staley
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/m/output.txt"
        [ "$FIXTURE_RC" = 3 ] \
            || fail "m: a stale db.lck refuses before the build (rc 3), got $FIXTURE_RC:" "$fixture/m/output.txt"
        grep -Fq 'stale db.lck' "$fixture/m/output.txt" \
            || fail "m: the refusal must name the lock as stale:" "$fixture/m/output.txt"
        grep -Fq 'no live process holds it' "$fixture/m/output.txt" \
            || fail "m: the refusal must say the holder is dead:" "$fixture/m/output.txt"
        grep < <(record_section outcome) -Eq '^staley never-started - - preflight-refused$' \
            || fail "m: the preflight refusal rows must say preflight-refused:" "$fixture/m/output.txt"
        if grep -q '^SPAWN staley ' "$GSA_FAKE_SPAWN_LOG"; then
            fail "m: a stale lock must be refused BEFORE the build:" "$GSA_FAKE_SPAWN_LOG"
        fi
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "m: a stale-lock refusal is pacman-free:" "$GSA_FAKE_PACMAN_LOG"
        cmp -s "$db/db.lck" "$fixture/m/db.lck.pre" \
            || fail "m: the engine must never delete or rewrite db.lck (rule 23):" "$db/db.lck"
        command rm -f "$db/db.lck"

        # (ii) the lock's holder dies MID-RUN (a killed pacman): the
        # transaction names staleness instead of spawning pacman and
        # blaming a live holder. Event-driven — the makepkg wrapper holds
        # the build open until the fixture kills the holder and releases it.
        mv "$ws/bin/makepkg" "$ws/bin/makepkg-real"
        cat >"$ws/bin/makepkg" <<STUB
#!/usr/bin/env bash
printf 'SPAWN %s\n' "\$(basename "\$PWD")" >>"\${GSA_FAKE_SPAWN_LOG:?}"
while [ ! -e "$fixture/m/release" ]; do sleep 0.05; done
exec "$ws/bin/makepkg-real" "\$@"
STUB
        chmod +x "$ws/bin/makepkg"
        : >"$GSA_FAKE_SPAWN_LOG"
        printf 'fixture lock marker\n' >"$db/db.lck"
        cp "$db/db.lck" "$fixture/m/db.lck.pre2"
        sleep 300 300<"$db/db.lck" &
        holder=$!
        (run_engine "$ws" -S --state-dir "$fixture/m/state2" --config "$ws/pacman.conf" staley
         printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/m/output2.txt"
         printf '%s\n' "$FIXTURE_RC" >"$fixture/m/rc2") &
        runner=$!
        n=0
        until grep -q '^SPAWN staley' "$GSA_FAKE_SPAWN_LOG" 2>/dev/null; do
            n=$((n + 1))
            [ "$n" -le 600 ] || fail "m: the build never started under a live lock"
            sleep 0.05
        done
        kill "$holder" 2>/dev/null || true
        wait "$holder" 2>/dev/null || true
        : >"$fixture/m/release"
        wait "$runner" || true
        FIXTURE_OUTPUT=$(cat "$fixture/m/output2.txt")
        [ "$(cat "$fixture/m/rc2")" = 4 ] \
            || fail "m: a lock that dies mid-run is a transaction failure (rc 4), got $(cat "$fixture/m/rc2"):" "$fixture/m/output2.txt"
        grep < <(record_section outcome) -Fq 'stale db.lck' \
            || fail "m: the transaction failure must name staleness, not a live holder:" "$fixture/m/output2.txt"
        if grep < <(record_section outcome) -Fq 'wait for it to finish'; then
            fail "m: a stale lock must not carry live-holder retry advice:" "$fixture/m/output2.txt"
        fi
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "m: a stale lock must not reach pacman:" "$GSA_FAKE_PACMAN_LOG"
        cmp -s "$db/db.lck" "$fixture/m/db.lck.pre2" \
            || fail "m: the engine must never delete or rewrite db.lck (rule 23):" "$db/db.lck"
    )
fi

if want n; then
    # ─── 14. `-Ua` never drops a damaged archive silently (rule 71) ───────
    # The `-Ua` sweep skipped an unreadable archive and installed the rest:
    # `outcome: success rc 0`, the damaged recipe absent from `order:` and
    # from every row, while `-U <ref>` refused it correctly (blind-review
    # 2026-11-11, skeptic). A walker that silently shrinks its set is a
    # fail-open gate.
    (
        set -euo pipefail
        ws="$fixture/n/ws"
        db="$fixture/n/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        ver="1.0-1"
        for id in q1 q2 q3; do
            add_package "$ws" "$id" "$gsa_meta_any" git
            stage_pkginfo "$fixture/n/stage-$id" "$id" "$id" "$ver" 7
            make_archive "$ws/packages/$id/$id-$ver-any.pkg.tar.zst" "$fixture/n/stage-$id"
        done
        truncate -s 40 "$ws/packages/q2/q2-$ver-any.pkg.tar.zst"
        export GSA_FAKE_PACMAN_LOG="$fixture/n/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/n/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/n/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"

        run_engine "$ws" -Ua --state-dir "$fixture/n/state" --config "$ws/pacman.conf"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/n/output.txt"
        [ "$FIXTURE_RC" = 3 ] \
            || fail "n: -Ua with an unreadable archive must refuse rc 3, got $FIXTURE_RC:" "$fixture/n/output.txt"
        plan_rows=$(record_section plan)
        grep -Fq "q2 refused unreadable $ws/packages/q2/q2-$ver-any.pkg.tar.zst" <<<"$plan_rows" \
            || fail "n: the refusal must name q2 and its archive, got:
$plan_rows" "$fixture/n/output.txt"
        grep -Fq 'q1 install' <<<"$plan_rows" \
            || fail "n: the readable members keep their plan rows, got:
$plan_rows" "$fixture/n/output.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "n: a refused -Ua plan is pacman-free:" "$GSA_FAKE_PACMAN_LOG"
        [ ! -s "$GSA_FAKE_SUDO_LOG" ] \
            || fail "n: a refused -Ua plan must not probe sudo:" "$GSA_FAKE_SUDO_LOG"
    )
fi

if want o; then
    # ─── 15. a checked install never downgrades; force does (task: §E.3) ───
    # `-U` of an older archive downgraded the live package and reported
    # success; `-S` after a reverted pkgrel did the same. Checked mode is
    # "skip identical-or-not-newer", so the row is a skip naming the
    # installed version, and only `-Uf` transacts (blind-review 2026-11-11,
    # distro-maintainer).
    (
        set -euo pipefail
        ws="$fixture/o/ws"
        db="$fixture/o/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        # A hermetic `vercmp`: the ordering must not depend on the host
        # having pacman-contrib, and a plain numeric compare is enough for
        # the two versions this section uses.
        cat >"$ws/bin/vercmp" <<'STUB'
#!/usr/bin/env bash
# 1.0-4 vs 1.0-3: compare the numeric pkgrel tail.
a=${1##*-}
b=${2##*-}
if [ "$a" -gt "$b" ]; then echo 1; elif [ "$a" -lt "$b" ]; then echo -1; else echo 0; fi
STUB
        chmod +x "$ws/bin/vercmp"
        add_package "$ws" regress "$gsa_meta_any" git
        ver="1.0-3"
        stage_pkginfo "$fixture/o/stage" regress regress "$ver" 0
        make_archive "$ws/packages/regress/regress-$ver-any.pkg.tar.zst" "$fixture/o/stage"
        archive="$ws/packages/regress/regress-$ver-any.pkg.tar.zst"
        # The live package is NEWER than the archive.
        pkgdir=$(db_install "$db" regress "1.0-4")
        touch -d '2030-01-01 00:00:00' "$pkgdir" 2>/dev/null || true
        export GSA_FAKE_PACMAN_LOG="$fixture/o/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/o/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/o/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"
        : >"$GSA_FAKE_SUDO_LOG"

        # seam
        run_engine "$ws" --install-decide checked "$archive"
        assert_row "$(printf '%s\n' "$FIXTURE_OUTPUT" | rows_only)" regress skip \
            'not-newer (0:)?1\.0-4' "a checked install of an older archive is a skip (§E.3)"

        # run: rc 0, zero transactions, the record names the skip
        run_engine "$ws" -U --state-dir "$fixture/o/state" --config "$ws/pacman.conf" "$archive"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/o/checked.txt"
        [ "$FIXTURE_RC" = 0 ] \
            || fail "o: a skip-only -U is rc 0, got $FIXTURE_RC:" "$fixture/o/checked.txt"
        grep < <(record_section plan) -Eq '^regress skip not-newer (0:)?1\.0-4$' \
            || fail "o: the plan row must name the not-newer skip: $(record_section plan)" "$fixture/o/checked.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "o: a checked downgrade must not transact:" "$GSA_FAKE_PACMAN_LOG"

        # force still installs it (the documented escape hatch)
        run_engine "$ws" -Uf --state-dir "$fixture/o/state" --config "$ws/pacman.conf" "$archive"
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/o/force.txt"
        [ "$FIXTURE_RC" = 0 ] || fail "o: a forced -U is rc 0, got $FIXTURE_RC:" "$fixture/o/force.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 1 ] \
            || fail "o: -Uf must run exactly one transaction:" "$GSA_FAKE_PACMAN_LOG"
    )
fi

if want p; then
    # ─── 16. `-U` reads the build layout a `-B --build-dir` pinned ─────────
    # `gsa -B --build-dir X` then `gsa -U <ref>` answered rc 2 ("deferred")
    # for the flag and, without `GSA_BUILD_DIR`, refused `empty-list` — a
    # message that reads as "everything is current" while the archive sat in
    # `X/pkgs` (blind-review 2026-11-11, distro-maintainer).
    (
        set -euo pipefail
        ws="$fixture/p/ws"
        db="$fixture/p/db"
        make_workspace "$ws" 1 auto low
        install_ws "$ws" "$db"
        mkdir -p "$db"
        add_package "$ws" moved "$gsa_meta_any" git
        build_root="$fixture/p/build"
        mkdir -p "$build_root/pkgs"
        ver="1.0-1"
        stage_pkginfo "$fixture/p/stage" moved moved "$ver" 0
        make_archive "$build_root/pkgs/moved-$ver-any.pkg.tar.zst" "$fixture/p/stage"
        export GSA_FAKE_PACMAN_LOG="$fixture/p/pacman.log"
        export GSA_FAKE_SUDO_LOG="$fixture/p/sudo.log"
        export GSA_FAKE_SPAWN_LOG="$fixture/p/spawn.log"
        : >"$GSA_FAKE_PACMAN_LOG"

        # The continuation restates the root so a paste finds it again. A
        # dry run leaves everything remaining, so its continuation CARRIES
        # the command; the real run below succeeds completely and omits it
        # (§H.2: an empty `remaining:` has nothing to replay).
        run_engine "$ws" -U --dry-run --build-dir "$build_root" \
            --state-dir "$fixture/p/state" --config "$ws/pacman.conf" moved
        [ "$FIXTURE_RC" = 0 ] \
            || fail "p: the -U --build-dir plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "p: the -U --build-dir plan must not transact:" "$GSA_FAKE_PACMAN_LOG"
        grep < <(rr2_continuation command <<<"$FIXTURE_OUTPUT") -F -- "--build-dir $build_root" >/dev/null \
            || fail "p: the plan's continuation must mirror --build-dir:" "$FIXTURE_OUTPUT"
        grep -q '^command: ' < <(rr2_continuation <<<"$FIXTURE_OUTPUT") \
            || fail "p: a dry-run continuation must carry its command: $FIXTURE_OUTPUT"

        # The flag alone finds it: one transaction naming the archive.
        run_engine "$ws" -U --build-dir "$build_root" --state-dir "$fixture/p/state" \
            --config "$ws/pacman.conf" moved
        {
            echo "$FIXTURE_OUTPUT"
        } >"$fixture/p/run.txt"
        [ "$FIXTURE_RC" = 0 ] \
            || fail "p: -U --build-dir is rc 0, got $FIXTURE_RC:" "$fixture/p/run.txt"
        grep < <(record_section plan) -Fq 'moved install ok' \
            || fail "p: the plan must install the archive under --build-dir: $(record_section plan)" "$fixture/p/run.txt"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 1 ] \
            || fail "p: exactly one transaction, got $(txn_count "$GSA_FAKE_PACMAN_LOG"):" "$GSA_FAKE_PACMAN_LOG"
        txn_argv "$GSA_FAKE_PACMAN_LOG" | grep -F -- "$build_root/pkgs/moved-$ver-any.pkg.tar.zst" >/dev/null \
            || fail "p: the transaction must name the archive under the pinned root:" "$GSA_FAKE_PACMAN_LOG"
        if grep -q '^command: ' < <(rr2_continuation <<<"$FIXTURE_OUTPUT"); then
            fail "p: a fully successful -U has nothing to replay and omits the command: $(rr2_continuation <<<"$FIXTURE_OUTPUT")"
        fi

        # Without the flag the same discovery is empty — the documented
        # refusal, never a silent success.
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -U --state-dir "$fixture/p/state2" --config "$ws/pacman.conf" moved
        [ "$FIXTURE_RC" = 3 ] \
            || fail "p: no archive under the default root is a refusal (rc 3), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ "$(txn_count "$GSA_FAKE_PACMAN_LOG")" = 0 ] \
            || fail "p: an empty-list refusal is pacman-free:" "$GSA_FAKE_PACMAN_LOG"
    )
fi

printf 'gsa-install-v2 fixture: PASS\n'
