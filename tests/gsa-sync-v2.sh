#!/usr/bin/env bash
set -euo pipefail

# Explicit builds prepare disposable copies. Check the worker inputs, provider
# failures, archive claims and toolchain preflight. Updates operate on the
# ownership ledger and must never adopt an archive found in the workspace.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-sync-v2.XXXXXX")
# Root-safe cleanup: the engine writes its state tree as root (W5), so the
# plain rm would leave Permission denied noise even on a passing run.
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture" 2>/dev/null || true' EXIT

fail() {
    printf '%s\n' "$1" >&2
    if [ -n "${2:-}" ] && [ -f "$2" ]; then
        sed 's/^/    /' "$2" >&2
    fi
    exit 1
}

# ─── Stub-knob vocabulary (§D.2: declared here in the change that adds them) ─
rr2_stub_knob GSA_FAKE_SYNC_SI_MODE "gsa-sync-v2 pacman stub: pacman -Si scenario (found|outage|unknown)"
rr2_stub_knob GSA_FAKE_SYNC_SI_VERSION "gsa-sync-v2 pacman stub: Version string the found scenario answers"
rr2_stub_knob GSA_FAKE_SYNC_SI_LOG "gsa-sync-v2 pacman stub: provider-query (pacman -Si) log"
rr2_stub_knob GSA_FAKE_SYNC_PACMAN_LOG "gsa-sync-v2 pacman stub: full argv log"
rr2_stub_knob GSA_FAKE_SYNC_RUSTGIT "gsa-sync-v2 pacman stub: pacman -Q rust-git answer (installed|absent)"
rr2_stub_knob GSA_FAKE_SYNC_CURL_MODE "gsa-sync-v2 curl stub: provider metadata scenario (ok|outage)"
rr2_stub_knob GSA_FAKE_SYNC_SRCINFO "gsa-sync-v2 curl stub: canned official .SRCINFO to serve"
rr2_stub_knob GSA_FAKE_SYNC_PAYLOAD "gsa-sync-v2 updpkgsums stub: bytes staged as the fetched source"
rr2_stub_knob GSA_FAKE_SYNC_STAGED_NAME "gsa-sync-v2 updpkgsums stub: makepkg source name of the staged file"
rr2_stub_knob GSA_FAKE_SYNC_MAKEPKG_LOG "gsa-sync-v2 makepkg stub: invocation log"

# ─── The engine under test: the INSTALLED binary (contract §L.10) ───────────
# test what the user runs — never a nested target/ build). GSA_TEST_GSA_BIN
# is the explicit pre-install override (rr-v2.bash run_engine convention).
if [ -z "${GSA_TEST_GSA_BIN:-}" ]; then
    GSA_TEST_GSA_BIN=$(command -v gsa) || {
        printf 'contract §L.10: no installed gsa on PATH — install gsa-pm, or set GSA_TEST_GSA_BIN explicitly\n' >&2
        exit 1
    }
fi
[ -x "$GSA_TEST_GSA_BIN" ] || fail "the engine under test is not executable: $GSA_TEST_GSA_BIN"
export GSA_TEST_ENGINE=gsa
export GSA_TEST_GSA_BIN

# ─── Workspace/stub synthesis (oracle-shaped inline: §D.2 keeps the meaning
# in the fixture that asserts it) ────────────────────────────────────────────

# stable_recipe WS ID — one Arch-provider recipe PHYSICALLY under
# packages/stable (the placement gate sync_arch enforces), its source URL
# tracking $pkgver so a version move MOVES the expanded source and rule-18
# anchoring engages, plus its topology record. The physical path is
# fixture-owned: tests/lib/fixture-lib.bash's add_package/set_topology_record
# hard-code packages/<id>, which the Arch provider never syncs.
stable_recipe() {
    local ws=$1 id=$2
    local dir="$ws/packages/stable/$id"
    mkdir -p "$dir"
    {
        printf 'pkgname=%s\n' "$id"
        printf 'pkgver=1.0.0\n'
        printf 'pkgrel=1\n'
        printf 'arch=(any)\n'
        printf 'source=("%s-$pkgver.tar.gz::https://example.invalid/%s-$pkgver.tar.gz")\n' "$id" "$id"
        printf "sha256sums=('0000000000000000000000000000000000000000000000000000000000000000')\n"
    } >"$dir/PKGBUILD"
    set_topology_record "$ws" "$id" stable '' '' "packages/stable/$id"
}

# provider_srcinfo FILE ID PKGVER SUM — the canned official packaging-repo
# .SRCINFO the curl stub serves: srcinfo_sum_map keys its checksums by the
# makepkg source name, which is exactly ArchOfficial::anchor_key's binding.
provider_srcinfo() {
    local file=$1 id=$2 ver=$3 sum=$4
    {
        printf 'pkgbase = %s\n' "$id"
        printf '\tpkgver = %s\n' "$ver"
        printf '\tpkgrel = 2\n'
        printf '\tpkgdesc = fixture\n'
        printf '\tarch = any\n'
        printf 'source = %s-%s.tar.gz::https://example.invalid/%s-%s.tar.gz\n' "$id" "$ver" "$id" "$ver"
        printf 'sha256sums = %s\n' "$sum"
        printf 'pkgname = %s\n' "$id"
    } >"$file"
}

# write_stub_pacman DIR — the provider/payload/probe oracle: `pacman -Si`
# answers the version scenario and logs the QUERY (the --no-sync proof reads
# this log), `pacman -Q rust-git` gates the rustc probe, `pacman -Qp` blesses
# the payload gate, everything else (install transactions included) succeeds.
write_stub_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_SYNC_PACMAN_LOG:?}"
case "${1:-}" in
-Si)
    printf 'query %s\n' "${2:-}" >>"${GSA_FAKE_SYNC_SI_LOG:?}"
    case "${GSA_FAKE_SYNC_SI_MODE:-unknown}" in
    found)
        printf 'Repository      : core\n'
        printf 'Name            : %s\n' "${2:-}"
        printf 'Version         : %s\n' "${GSA_FAKE_SYNC_SI_VERSION:?}"
        exit 0
        ;;
    outage)
        printf 'error: failed retrieving file "core.db" (fixture outage)\n' >&2
        exit 1
        ;;
    *)
        # Real `pacman -Si NAME` on a name the repos do not carry: the
        # not-found answer on stderr plus exit 1 (never a silent rc-0 empty
        # answer). The engine folds exactly this spelling into
        # VersionAnswer::UnknownName (gsa-recipe sync.rs query_name keeps
        # "was not found" distinct from a query failure).
        printf "error: package '%s' was not found\n" "${2:-}" >&2
        exit 1
        ;;
    esac
    ;;
-Q)
    if [ "${2:-}" = rust-git ] && [ "${GSA_FAKE_SYNC_RUSTGIT:-absent}" = installed ]; then
        printf 'rust-git 1.0.0-1\n'
        exit 0
    fi
    exit 1
    ;;
esac
exit 0
EOF
    chmod +x "$1/bin/pacman"
}

# write_stub_curl DIR — the provider-metadata transport at the process
# boundary: serve the canned .SRCINFO with the trailing %{http_code}
# fetch_to_string splits off, or fail like a dead mirror.
write_stub_curl() {
    cat >"$1/bin/curl" <<'EOF'
#!/usr/bin/env bash
set -u
if [ "${GSA_FAKE_SYNC_CURL_MODE:-ok}" = outage ]; then
    printf 'curl: (7) Failed to connect to fixture.invalid port 443\n' >&2
    exit 7
fi
cat "${GSA_FAKE_SYNC_SRCINFO:?}" || exit 1
printf '200'
EOF
    chmod +x "$1/bin/curl"
}

# write_stub_updpkgsums DIR — makepkg's fetch+rewrite step at the process
# boundary (real updpkgsums is an in-place writer — the sync hands it a
# STAGED build file, mirroring the real tool's `[build file]` argument, so
# the committed PKGBUILD is never the in-place target): stage the "fetched"
# source beside the recipe (locate_fetched's recipe-dir root) and rewrite the
# ARGUED build file's sums to hash it. The PUBLISHED value the anchor grades
# against stays the curl stub's — a staged file can never become the anchor.
write_stub_updpkgsums() {
    cat >"$1/bin/updpkgsums" <<'EOF'
#!/usr/bin/env bash
set -u
# Real updpkgsums runs makepkg and REFUSES root: model it, so any engine
# that leaks root into this build-side command turns every section red
# (the drop contract — 2026-10-16 smoke, fzf anchoring-refused on root).
if [ "$(id -u)" = 0 ]; then
    echo "ERROR: Running makepkg as root is not allowed" >&2
    exit 1
fi
buildfile=${1:-PKGBUILD}
case "$buildfile" in
    */*) ;;
    *) buildfile=./$buildfile ;;
esac
cp "${GSA_FAKE_SYNC_PAYLOAD:?}" "$PWD/${GSA_FAKE_SYNC_STAGED_NAME:?}" || exit 1
sum=$(sha256sum "$PWD/${GSA_FAKE_SYNC_STAGED_NAME}") || exit 1
sum=${sum%% *}
sed -i "s/^sha256sums=.*/sha256sums=('$sum')/" "$buildfile" || exit 1
exit 0
EOF
    chmod +x "$1/bin/updpkgsums"
}

# write_stub_makepkg DIR — the build oracle: one argv log (the "was it built
# at all" proof), then one real .pkg.tar.zst shaped NAME-PV-PR-any from the
# recipe's own pkgver/pkgrel (discovery and the install decision read those).
write_stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'makepkg %s\n' "$*" >>"${GSA_FAKE_SYNC_MAKEPKG_LOG:?}"
id=$(basename "$PWD")
pv=$(sed -n 's/^pkgver=//p' PKGBUILD | head -n1)
pr=$(sed -n 's/^pkgrel=//p' PKGBUILD | head -n1)
stage="$PWD/.stage-$id"
mkdir -p "$stage"
{
    printf 'pkgbase = %s\n' "$id"
    printf 'pkgname = %s\n' "$id"
    printf 'pkgver = %s-%s\n' "$pv" "$pr"
    printf 'arch = any\n'
} >"$stage/.PKGINFO"
mkdir -p "${PKGDEST:?}"
tar --zstd -cf "$PKGDEST/$id-$pv-$pr-any.pkg.tar.zst" -C "$stage" .PKGINFO
rm -rf "$stage"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# write_stub_rustc DIR — the broken toolchain the preflight must refuse on.
write_stub_rustc() {
    cat >"$1/bin/rustc" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'rustc: error: fixture LLVM ABI skew\n' >&2
exit 1
EOF
    chmod +x "$1/bin/rustc"
}

# write_stub_pacman_conf DIR DBROOT — `pacman-conf DBPath` answers the
# fixture's fabricated DB root for the install decision, never the host's.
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

# Capture preparation notes separately from the machine record.
run_sync_phase() {
    local ws=$1 state=$4
    local -a fwd=() env_args=()
    rr2_env_forward fwd
    local kv
    for kv in "${fwd[@]}"; do
        # the explicit GSA_STATE_DIR below must win over any ambient copy
        [[ $kv == GSA_STATE_DIR=* ]] && continue
        env_args+=("$kv")
    done
    capture_recipe_stage "$ws"
    env_args+=("GSA_STATE_DIR=$state")
    set +e
    ( cd "$ws" && /usr/bin/sudo -n env "${env_args[@]}" \
        "$GSA_TEST_GSA_BIN" -B demo --leaf --no-prefetch ) >"$2" 2>"$3"
    SY_RC=$?
    set -e
}

# 1. Explicit build preparation anchors the staged source.
(
    set -euo pipefail
    ws="$fixture/s1/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" demo
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s1/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s1/si.log"
    export GSA_FAKE_SYNC_SI_MODE=found
    export GSA_FAKE_SYNC_SI_VERSION=2.0.0-2
    export GSA_FAKE_SYNC_CURL_MODE=ok
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s1/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s1/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=demo-2.0.0.tar.gz
    printf 'demo payload for 2.0.0\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    digest=$(sha256sum "$GSA_FAKE_SYNC_PAYLOAD")
    digest=${digest%% *}
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s1/provider.SRCINFO"
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" demo 2.0.0 "$digest"

    recipe="$ws/packages/stable/demo"
    cp "$recipe/PKGBUILD" "$fixture/s1/PKGBUILD.pre"
    run_sync_phase "$ws" "$fixture/s1/out" "$fixture/s1/err" "$fixture/s1/state"

    [ "$SY_RC" = 0 ] \
        || fail "-B happy path rc=$SY_RC, want 0:" "$fixture/s1/err"

    # the anchoring log line (stderr): verified against the FETCHED bytes.
    # The authority wording of this PROSE line is not pinned (§L.3): the
    # engine renders it as "the provider demo" — classify_sync passes a
    # hardcoded owner label to AnchorOutcome::log_lines and drops the
    # report's own owner-labelled log (reported as an engine observation).
    grep -F 'checksums re-anchored to' "$fixture/s1/err" >/dev/null \
        || fail "the anchoring note is missing:" "$fixture/s1/err"
    grep -F 'checksums, and verified against the fetched sources' \
        "$fixture/s1/err" >/dev/null \
        || fail "the anchoring verification note is missing:" "$fixture/s1/err"
    if ! grep -F -- '--- run record begin ---' "$fixture/s1/out" >/dev/null; then
        fail "-B must emit a run record:" "$fixture/s1/out"
    fi
    cmp "$fixture/s1/PKGBUILD.pre" "$recipe/PKGBUILD" || fail "input recipe mutated"
    recipe="$ws/prepared/stable/demo"
    # the rewrite: pkgver/pkgrel moved and the sums carry the PUBLISHED
    # digest (the staged source hashes to it — a real anchor, not a fetch hash
    # echo: the pre-image placeholder differs)
    grep -Fx 'pkgver=2.0.0' "$recipe/PKGBUILD" >/dev/null \
        || fail "pkgver was not rewritten to 2.0.0:" "$recipe/PKGBUILD"
    grep -Fx 'pkgrel=2' "$recipe/PKGBUILD" >/dev/null \
        || fail "pkgrel was not rewritten to the provider's release:" "$recipe/PKGBUILD"
    grep -F "sha256sums=('$digest')" "$recipe/PKGBUILD" >/dev/null \
        || fail "the checksums were not re-anchored to the published digest:" "$recipe/PKGBUILD"
    [ -f "$recipe/demo-2.0.0.tar.gz" ] \
        || fail "the MOVED source was never staged for anchoring"
    # left UNCOMMITTED: the working tree carries the rewrite as a diff
    # against the pre-image copy; a run never commits
    if cmp -s "$fixture/s1/PKGBUILD.pre" "$recipe/PKGBUILD"; then
        fail "the recipe equals its pre-image — the rewrite is missing"
    fi
)

# ─── 2. provider outage defers and restores — never invents a version ──────
(
    set -euo pipefail
    # 2a — the QUERY is down: nothing is ever written (the query precedes the
    # transaction), the committed version's freshness stays unverified.
    ws="$fixture/s2a/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" demo
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s2a/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s2a/si.log"
    export GSA_FAKE_SYNC_SI_MODE=outage
    export GSA_FAKE_SYNC_CURL_MODE=ok
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s2a/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s2a/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=demo-2.0.0.tar.gz
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s2a/provider.SRCINFO"
    printf 'demo payload\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    digest=$(sha256sum "$GSA_FAKE_SYNC_PAYLOAD")
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" demo 2.0.0 "${digest%% *}"

    recipe="$ws/packages/stable/demo"
    cp "$recipe/PKGBUILD" "$fixture/s2a/PKGBUILD.pre"
    # A stale output gives the deferred recipe a build row.
    : >"$recipe/demo-0.1-1-any.pkg.tar.zst"
    run_sync_phase "$ws" "$fixture/s2a/out" "$fixture/s2a/err" "$fixture/s2a/state"

    [ "$SY_RC" = 5 ] \
        || fail "a query-outage deferral exits 5 (§G.1), got $SY_RC:" "$fixture/s2a/err"
    # the deferral OWES the record (I1-ivy-3): rc 5 used to leave nothing on
    # disk at all — no record, no history row, no log.
    [ "$(rr2_scalar order <"$fixture/s2a/out")" = "demo" ] \
        || fail "the deferred -B record's order is not the selection:" "$fixture/s2a/out"
    [ "$(rr2_outcome demo status <"$fixture/s2a/out")" = "deferred" ] \
        || fail "the deferred -B record's outcome row is not deferred:" "$fixture/s2a/out"
    [ "$(rr2_outcome demo rc <"$fixture/s2a/out")" = "99" ] \
        || fail "a deferral owes lane rc 99 in the record:" "$fixture/s2a/out"
    [ "$(rr2_outcome demo reason <"$fixture/s2a/out")" = "upstream-unverified" ] \
        || fail "the deferred row does not name upstream-unverified:" "$fixture/s2a/out"
    [ -s "$fixture/s2a/state/runs/history.jsonl" ] \
        || fail "a deferred -B left no run-history row:" "$fixture/s2a/state/runs"
    cmp -s "$fixture/s2a/PKGBUILD.pre" "$ws/prepared/stable/demo/PKGBUILD" \
        || fail "a query outage mutated the recipe:" "$recipe/PKGBUILD"

    # 2b — the query works and the REWRITE lands, but the checksum metadata
    # fetch dies at anchoring time: the recipe is RESTORED byte-identically
    # (the interesting restore — dirty had already gone true).
    ws="$fixture/s2b/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" demo
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s2b/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s2b/si.log"
    export GSA_FAKE_SYNC_SI_MODE=found
    export GSA_FAKE_SYNC_SI_VERSION=2.0.0-2
    export GSA_FAKE_SYNC_CURL_MODE=outage
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s2b/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s2b/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=demo-2.0.0.tar.gz
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s2b/provider.SRCINFO"
    printf 'demo payload\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    digest=$(sha256sum "$GSA_FAKE_SYNC_PAYLOAD")
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" demo 2.0.0 "${digest%% *}"

    recipe="$ws/packages/stable/demo"
    cp "$recipe/PKGBUILD" "$fixture/s2b/PKGBUILD.pre"
    # A stale output gives the deferred recipe a build row.
    : >"$recipe/demo-0.1-1-any.pkg.tar.zst"
    run_sync_phase "$ws" "$fixture/s2b/out" "$fixture/s2b/err" "$fixture/s2b/state"

    [ "$SY_RC" = 5 ] \
        || fail "an anchoring-time outage defers (rc 5), got $SY_RC:" "$fixture/s2b/err"
    [[ $(rr2_outcome demo reason <"$fixture/s2b/out") == anchoring-refused ]] || fail "wrong deferral reason" "$fixture/s2b/out"
    grep -F 'provider checksum metadata is unavailable' "$fixture/s2b/err" >/dev/null \
        || fail "the anchoring refusal does not name the outage:" "$fixture/s2b/err"
    cmp -s "$fixture/s2b/PKGBUILD.pre" "$ws/prepared/stable/demo/PKGBUILD" \
        || fail "the failed anchor did not restore the recipe byte-identically:" "$ws/prepared/stable/demo/PKGBUILD"
    grep -Fx 'pkgver=1.0.0' "$ws/prepared/stable/demo/PKGBUILD" >/dev/null \
        || fail "the restore left the rewritten pkgver behind:" "$recipe/PKGBUILD"
)

# ─── 3. published checksum mismatch: integrity stop, restored, rc 3 ────────
(
    set -euo pipefail
    ws="$fixture/s3/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" demo
    printf 'id="demo"\ngroups=["stable"]\nupdate_mode="stable"\n' \
        >"$ws/packages/stable/demo/gsa.toml"
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s3/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s3/si.log"
    export GSA_FAKE_SYNC_SI_MODE=found
    export GSA_FAKE_SYNC_SI_VERSION=2.0.0-2
    export GSA_FAKE_SYNC_CURL_MODE=ok
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s3/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s3/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=demo-2.0.0.tar.gz
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s3/provider.SRCINFO"
    printf 'demo payload whose bytes the provider did NOT publish\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    # the published digest is 64 zeroes: a DIFFERENT source, not a stale sum
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" demo 2.0.0 \
        0000000000000000000000000000000000000000000000000000000000000000

    recipe="$ws/packages/stable/demo"
    cp "$recipe/PKGBUILD" "$fixture/s3/PKGBUILD.pre"
    run_sync_phase "$ws" "$fixture/s3/out" "$fixture/s3/err" "$fixture/s3/state"

    [ "$SY_RC" = 3 ] \
        || fail "an integrity stop exits 3 (§G.1), got $SY_RC:" "$fixture/s3/err"
    [[ $(rr2_outcome demo reason <"$fixture/s3/out") == integrity-stop ]] || fail "missing integrity-stop" "$fixture/s3/out"
    grep -F "the recipe was restored" "$fixture/s3/err" >/dev/null \
        || fail "the refusal must state the restore:" "$fixture/s3/err"
    grep -F 'refusing to build — a source does not match' "$fixture/s3/err" >/dev/null \
        || fail "the anchored mismatch is not reported:" "$fixture/s3/err"
    grep -F 'published value is 0000000000000000000000000000000000000000000000000000000000000000' \
        "$fixture/s3/err" >/dev/null \
        || fail "the mismatch report does not carry the published value:" "$fixture/s3/err"
    cmp -s "$fixture/s3/PKGBUILD.pre" "$ws/prepared/stable/demo/PKGBUILD" \
        || fail "the integrity stop did not restore the recipe byte-identically:" "$recipe/PKGBUILD"
    [ ! -s "$GSA_FAKE_SYNC_MAKEPKG_LOG" ] \
        || fail "the integrity stop built something:" "$GSA_FAKE_SYNC_MAKEPKG_LOG"
)

# 4. An archive without ownership never triggers a rebuild.
(
    set -euo pipefail
    ws="$fixture/s4/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" demo
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    stub_sudo "$ws"
    db="$fixture/s4/db"
    mkdir -p "$db"
    write_stub_pacman_conf "$ws" "$db"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s4/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s4/si.log"
    export GSA_FAKE_SYNC_SI_MODE=found
    export GSA_FAKE_SYNC_SI_VERSION=2.0.0-2
    export GSA_FAKE_SYNC_CURL_MODE=ok
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s4/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s4/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=demo-2.0.0.tar.gz
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s4/provider.SRCINFO"
    printf 'demo payload for 2.0.0\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    digest=$(sha256sum "$GSA_FAKE_SYNC_PAYLOAD")
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" demo 2.0.0 "${digest%% *}"

    recipe="$ws/packages/stable/demo"
    state="$fixture/s4/state"
    # the built instance the stale set is measured against: 1.0.0-1 while the
    # provider will move the recipe to 2.0.0-2
    : >"$recipe/demo-1.0.0-1-any.pkg.tar.zst"
    cp "$recipe/PKGBUILD" "$fixture/s4/input"
    for verb in -Sy -Su -Syu -Qu -Suf -Suc -Syuf -Syuc; do
        : >"$GSA_FAKE_SYNC_PACMAN_LOG"
        run_engine "$ws" "$verb" --state-dir "$state"
        [[ $FIXTURE_RC == 0 ]] || fail "$verb failed without owners" "$FIXTURE_OUTPUT"
        case "$verb" in
            -Sy) grep -Fxq 'pacman -Sy --noconfirm' "$GSA_FAKE_SYNC_PACMAN_LOG" || fail "missing pacman -Sy" ;;
            -Syu*) grep -Fxq 'pacman -Syu --noconfirm' "$GSA_FAKE_SYNC_PACMAN_LOG" || fail "missing stock upgrade" ;;
            *) if grep -q 'pacman -S' "$GSA_FAKE_SYNC_PACMAN_LOG"; then fail "unexpected sync for $verb"; fi ;;
        esac
        cmp "$fixture/s4/input" "$recipe/PKGBUILD" || fail "$verb rewrote a development recipe"
        [[ ! -s $GSA_FAKE_SYNC_SI_LOG && ! -s $GSA_FAKE_SYNC_MAKEPKG_LOG ]] || fail "$verb adopted a cached archive"
    done
    : >"$GSA_FAKE_SYNC_PACMAN_LOG"
    run_engine "$ws" -Syu --dry-run --state-dir "$state"
    [[ $FIXTURE_RC == 0 ]] || fail "update preview failed"
    if grep -q 'pacman -Syu --noconfirm' "$GSA_FAKE_SYNC_PACMAN_LOG"; then fail "preview upgraded stock"; fi
)
# ─── 5. skip claims (--skip / --skip-built) and the --no-sync no-query proof ─
(
    set -euo pipefail
    ws="$fixture/s5/ws"
    make_workspace "$ws" 1 1 low
    add_package "$ws" skipdemo "$gsa_meta_any" git
    stable_recipe "$ws" qdemo # the stable recipe for the --no-sync proof
    stable_recipe "$ws" ndemo # never built: the --skip-built empty-set pin (run E)
    write_stub_pacman "$ws"
    write_stub_curl "$ws"
    write_stub_updpkgsums "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s5/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s5/si.log"
    # `unknown` models real `pacman -Si` on a name the repos do not carry
    # (stderr "was not found" + rc 1). The engine folds that spelling into
    # VersionAnswer::UnknownName — nothing to sync to — so every expectation
    # below pins the engine's real not-found contract, not a stub fiction.
    export GSA_FAKE_SYNC_SI_MODE=unknown
    export GSA_FAKE_SYNC_CURL_MODE=ok
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s5/makepkg.log"
    export GSA_FAKE_SYNC_PAYLOAD="$fixture/s5/payload"
    export GSA_FAKE_SYNC_STAGED_NAME=qdemo-1.0.0.tar.gz
    export GSA_FAKE_SYNC_SRCINFO="$fixture/s5/provider.SRCINFO"
    printf 'qdemo payload\n' >"$GSA_FAKE_SYNC_PAYLOAD"
    digest=$(sha256sum "$GSA_FAKE_SYNC_PAYLOAD")
    provider_srcinfo "$GSA_FAKE_SYNC_SRCINFO" qdemo 1.0.0 "${digest%% *}"
    state="$fixture/s5/state"
    export GSA_BUILD_DIR="$fixture/s5/build"
    # Pre-create the stub logs fixture-side (W5): the engine runs the pacman
    # stubs as root, so a root-created log would block the plain `: >` reset
    # before the --no-sync proof below with Permission denied.
    : >"$GSA_FAKE_SYNC_SI_LOG"
    : >"$GSA_FAKE_SYNC_PACMAN_LOG"
    : >"$GSA_FAKE_SYNC_MAKEPKG_LOG"

    # run A: a REAL build — it stages the claim's evidence (the archive) and
    # the toolchain marker the drift gate reads on the claim runs
    run_engine "$ws" -B --state-dir "$state" --no-prefetch skipdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s5/runA.txt"
    [ "$FIXTURE_RC" = 0 ] || fail "the staging build rc=$FIXTURE_RC, want 0:" "$fixture/s5/runA.txt"
    [ -f "$GSA_BUILD_DIR/pkgs/skipdemo-1.0.0-1-any.pkg.tar.zst" ] \
        || fail "the staging build produced no archive"
    mk_built=$(wc -l <"$GSA_FAKE_SYNC_MAKEPKG_LOG")

    # run B: --skip claims the fresh set — no lane, no makepkg
    run_engine "$ws" -B --skip --state-dir "$state" --no-prefetch skipdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s5/runB.txt"
    [ "$FIXTURE_RC" = 0 ] || fail "--skip claim rc=$FIXTURE_RC, want 0:" "$fixture/s5/runB.txt"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "--skip emitted no complete run record:" "$fixture/s5/runB.txt"
    [ "$(rr2_plan skipdemo plan <<<"$FIXTURE_OUTPUT")" = "skip" ] \
        || fail "a --skip claim must plan 'skip':" "$fixture/s5/runB.txt"
    [ "$(rr2_plan skipdemo reason <<<"$FIXTURE_OUTPUT")" = "ok" ] \
        || fail "a fresh --skip claim's reason must be ok (§H.3):" "$fixture/s5/runB.txt"
    [ "$(rr2_outcome skipdemo status <<<"$FIXTURE_OUTPUT")" = "succeeded" ] \
        || fail "a claim settles as succeeded:" "$fixture/s5/runB.txt"
    [ "$(rr2_outcome skipdemo rc <<<"$FIXTURE_OUTPUT")" = "-" ] \
        || fail "a claim row has no lane rc:" "$fixture/s5/runB.txt"
    [ "$(rr2_outcome skipdemo reason <<<"$FIXTURE_OUTPUT")" = "ok" ] \
        || fail "a claim row keeps its claim reason, never a bare build reason:" "$fixture/s5/runB.txt"
    [ "$(wc -l <"$GSA_FAKE_SYNC_MAKEPKG_LOG")" = "$mk_built" ] \
        || fail "--skip dispatched makepkg although it claimed the set:" "$GSA_FAKE_SYNC_MAKEPKG_LOG"

    # run C: --skip-built — the freshness-blind claim, its own reason key
    run_engine "$ws" -B --skip-built --state-dir "$state" --no-prefetch skipdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s5/runC.txt"
    [ "$FIXTURE_RC" = 0 ] || fail "--skip-built claim rc=$FIXTURE_RC, want 0:" "$fixture/s5/runC.txt"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "--skip-built emitted no complete run record:" "$fixture/s5/runC.txt"
    [ "$(rr2_plan skipdemo plan <<<"$FIXTURE_OUTPUT")" = "skip" ] \
        || fail "a --skip-built claim must plan 'skip':" "$fixture/s5/runC.txt"
    [ "$(rr2_plan skipdemo reason <<<"$FIXTURE_OUTPUT")" = "skip-built" ] \
        || fail "a --skip-built claim's reason must be skip-built (§H.3):" "$fixture/s5/runC.txt"
    [ "$(rr2_outcome skipdemo reason <<<"$FIXTURE_OUTPUT")" = "skip-built" ] \
        || fail "a --skip-built row keeps its own claim reason:" "$fixture/s5/runC.txt"
    [ "$(wc -l <"$GSA_FAKE_SYNC_MAKEPKG_LOG")" = "$mk_built" ] \
        || fail "--skip-built dispatched makepkg although it claimed the set:" "$GSA_FAKE_SYNC_MAKEPKG_LOG"

    # run D: --no-sync on the stable recipe — NO provider query at all
    : >"$GSA_FAKE_SYNC_SI_LOG"
    run_engine "$ws" -B --no-sync --state-dir "$state" --no-prefetch qdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s5/runD.txt"
    [ "$FIXTURE_RC" = 0 ] || fail "--no-sync build rc=$FIXTURE_RC, want 0:" "$fixture/s5/runD.txt"
    [ ! -s "$GSA_FAKE_SYNC_SI_LOG" ] \
        || fail "--no-sync still queried the provider:" "$GSA_FAKE_SYNC_SI_LOG"
    [ "$(rr2_outcome qdemo status <<<"$FIXTURE_OUTPUT")" = "succeeded" ] \
        || fail "--no-sync must still build the committed version:" "$fixture/s5/runD.txt"
    grep -F 'makepkg ' "$GSA_FAKE_SYNC_MAKEPKG_LOG" >/dev/null \
        || fail "the --no-sync run built nothing (the proof would be vacuous)"

    # control: the SAME run without --no-sync queries — an empty query log
    # above is only meaningful because this run fills it
    run_engine "$ws" -B --state-dir "$state" --no-prefetch qdemo
    [ "$FIXTURE_RC" = 0 ] || fail "the control build rc=$FIXTURE_RC, want 0"
    [ -s "$GSA_FAKE_SYNC_SI_LOG" ] \
        || fail "the provider-query log is dead — the --no-sync proof proves nothing"

    # run E: --skip-built against a NEVER-BUILT recipe must BUILD. An empty
    # archive set is `nothing-built`, never a vacuous complete claim — the
    # 2026-10-18 rsync shape: `already built ()` skipped the build and the
    # install gate then halted the whole run on `install-refused partial-set`.
    run_engine "$ws" -B --skip-built --state-dir "$state" --no-prefetch ndemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s5/runE.txt"
    [ "$FIXTURE_RC" = 0 ] \
        || fail "--skip-built on a never-built recipe rc=$FIXTURE_RC, want 0:" "$fixture/s5/runE.txt"
    [ "$(rr2_plan ndemo plan <<<"$FIXTURE_OUTPUT")" = "build" ] \
        || fail "--skip-built on a never-built recipe must plan 'build':" "$fixture/s5/runE.txt"
    [ "$(rr2_plan ndemo reason <<<"$FIXTURE_OUTPUT")" = "ok" ] \
        || fail "a build plan row's reason must be ok (§H.3 rows carry the named keys):" "$fixture/s5/runE.txt"
    grep -F "ndemo: nothing-built" <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "the never-built diagnosis (nothing-built) must reach the log:" "$fixture/s5/runE.txt"
    [ "$(rr2_outcome ndemo status <<<"$FIXTURE_OUTPUT")" = "succeeded" ] \
        || fail "--skip-built on a never-built recipe must actually build (outcome row):" "$fixture/s5/runE.txt"
    [ "$(rr2_outcome ndemo rc <<<"$FIXTURE_OUTPUT")" = "0" ] \
        || fail "a real build settles with a lane rc, not a claim's '-':" "$fixture/s5/runE.txt"
)

# ─── 6. toolchain preflight: broken rustc refuses, --allow-broken-rustc goes ─
(
    set -euo pipefail
    ws="$fixture/s6/ws"
    make_workspace "$ws" 1 1 low
    add_package "$ws" rustdemo "$gsa_meta_any" git
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    write_stub_rustc "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/s6/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/s6/si.log"
    # Same honest not-found model as section 5: stderr "was not found" +
    # rc 1 folds to VersionAnswer::UnknownName, so the preflight refusal
    # below is asserted against the engine's real not-found contract.
    export GSA_FAKE_SYNC_SI_MODE=unknown
    export GSA_FAKE_SYNC_RUSTGIT=installed # the probe's engagement gate
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/s6/makepkg.log"
    state="$fixture/s6/state"

    run_engine "$ws" -B --state-dir "$state" --no-prefetch rustdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s6/refused.txt"
    [ "$FIXTURE_RC" = 3 ] \
        || fail "a broken rustc must refuse the run (rc 3), got $FIXTURE_RC:" "$fixture/s6/refused.txt"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "the preflight refusal emitted no complete run record:" "$fixture/s6/refused.txt"
    [ "$(rr2_scalar rc <<<"$FIXTURE_OUTPUT")" = "3" ] \
        || fail "the refusal record's rc scalar is not 3:" "$fixture/s6/refused.txt"
    while read -r pkg status rc dur reason; do
        [ "$status" = "never-started" ] \
            || fail "preflight refusal: $pkg is $status, want never-started:" "$fixture/s6/refused.txt"
        [ "$rc" = "-" ] && [ "$dur" = "-" ] \
            || fail "preflight refusal: $pkg row must carry - - for rc/dur:" "$fixture/s6/refused.txt"
        [ "$reason" = "preflight-refused" ] \
            || fail "preflight refusal: $pkg reason is $reason, want preflight-refused:" "$fixture/s6/refused.txt"
    done < <(rr2_outcome_rows <<<"$FIXTURE_OUTPUT")
    [ "$(rr2_plan rustdemo plan <<<"$FIXTURE_OUTPUT")" = "build" ] \
        || fail "the refused run keeps its planned action:" "$fixture/s6/refused.txt"
    grep -F 'rustc is BROKEN' "$fixture/s6/refused.txt" >/dev/null \
        || fail "the refusal does not name the broken toolchain:" "$fixture/s6/refused.txt"
    grep -F 'Bypass anyway: --allow-broken-rustc' "$fixture/s6/refused.txt" >/dev/null \
        || fail "the refusal must name the escape hatch:" "$fixture/s6/refused.txt"
    [ ! -s "$GSA_FAKE_SYNC_MAKEPKG_LOG" ] \
        || fail "the refused run dispatched a build:" "$GSA_FAKE_SYNC_MAKEPKG_LOG"

    # the escape hatch: the probe is skipped entirely and the run proceeds
    run_engine "$ws" -B --allow-broken-rustc --state-dir "$state" --no-prefetch rustdemo
    {
        echo "$FIXTURE_OUTPUT"
    } >"$fixture/s6/bypass.txt"
    [ "$FIXTURE_RC" = 0 ] \
        || fail "--allow-broken-rustc must proceed to build, rc=$FIXTURE_RC:" "$fixture/s6/bypass.txt"
    rr2_body <<<"$FIXTURE_OUTPUT" >/dev/null \
        || fail "the bypass run emitted no complete run record:" "$fixture/s6/bypass.txt"
    [ "$(rr2_outcome rustdemo status <<<"$FIXTURE_OUTPUT")" = "succeeded" ] \
        || fail "the bypass run did not build rustdemo:" "$fixture/s6/bypass.txt"
    [ "$(rr2_outcome rustdemo rc <<<"$FIXTURE_OUTPUT")" = "0" ] \
        || fail "the bypass build row's rc is not 0:" "$fixture/s6/bypass.txt"
    grep -F 'makepkg ' "$GSA_FAKE_SYNC_MAKEPKG_LOG" >/dev/null \
        || fail "the bypass run never invoked makepkg:" "$GSA_FAKE_SYNC_MAKEPKG_LOG"
)

# A stable custom output needs an explicit version authority.
catalog_live_inputs() (
    ws="$fixture/live/ws"
    make_workspace "$ws" 1 1 low
    stable_recipe "$ws" custom
    recipe="$ws/packages/stable/custom"
    printf 'id="custom"\ngroups=["stable"]\nupdate_mode="stable"\n' >"$recipe/gsa.toml"
    write_stub_pacman "$ws"
    write_stub_makepkg "$ws"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_SYNC_PACMAN_LOG="$fixture/live/pacman.log"
    export GSA_FAKE_SYNC_SI_LOG="$fixture/live/si.log"
    export GSA_FAKE_SYNC_MAKEPKG_LOG="$fixture/live/makepkg.log"
    export GSA_FAKE_SYNC_SI_MODE=unknown
    run_engine "$ws" -B --no-prefetch --state-dir "$fixture/live/state" custom
    printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/live/out"
    [ "$FIXTURE_RC" = 5 ] \
        || fail "missing stock authority must defer:" "$fixture/live/out"
    [ "$(rr2_outcome custom reason <<<"$FIXTURE_OUTPUT")" = upstream-unverified ] \
        || fail "wrong deferral reason:" "$fixture/live/out"
    [ ! -s "$GSA_FAKE_SYNC_MAKEPKG_LOG" ] || fail "missing authority dispatched makepkg"
    [[ "$FIXTURE_OUTPUT" == *"no explicit stock mapping"* ]] \
        || fail "missing mapping diagnosis:" "$fixture/live/out"

    export GSA_FAKE_SYNC_SI_LOG="$fixture/live/no-sync.log"
    run_engine "$ws" -B --no-sync --no-prefetch --state-dir "$fixture/live/state" custom
    [ "$FIXTURE_RC" = 0 ] && [ ! -s "$GSA_FAKE_SYNC_SI_LOG" ] \
        || fail "--no-sync must build without querying a provider"

    printf '\n[stock]\ncustom="stock-custom"\n' >>"$recipe/gsa.toml"
    export GSA_FAKE_SYNC_SI_MODE=found GSA_FAKE_SYNC_SI_VERSION=1.0.0-1
    run_engine "$ws" -B --no-prefetch --state-dir "$fixture/live/state" custom
    [ "$FIXTURE_RC" = 0 ] && grep -qx 'query stock-custom' "$GSA_FAKE_SYNC_SI_LOG" \
        || fail "mapped equal version must reach the build"

    export GSA_FAKE_SYNC_SI_MODE=outage
    run_engine "$ws" -B --no-prefetch --state-dir "$fixture/live/state" custom
    [ "$FIXTURE_RC" = 5 ] && [[ "$FIXTURE_OUTPUT" == *"stock-custom"* ]] \
        || fail "query failure must defer and name the attempted provider"


    local -a selection=(independent custom)
    for n in {1..10}; do
        consumer="consumer$n"
        stable_recipe "$ws" "$consumer"
        set_topology_record "$ws" "$consumer" stable custom '' "packages/stable/$consumer"
        printf 'update_mode="stable"\n' >>"$ws/packages/stable/$consumer/gsa.toml"
        selection+=("$consumer")
    done
    add_package "$ws" independent "$gsa_meta_any" git
    local -a argv=()
    rr2_engine_argv sudo "$ws" argv -B --no-prefetch --state-dir "$fixture/live/state" "${selection[@]}"
    rc=0
    (cd "$ws" && "${argv[@]}") >"$fixture/live/overlap.out" 2>"$fixture/live/overlap.err" || rc=$?
    [ "$rc" = 5 ] \
        || fail "overlapping pre-deferrals must settle once:" "$fixture/live/overlap.err"
    [ "$(rr2_outcome_rows <"$fixture/live/overlap.out" | grep -c 'waits-on-deferred$')" = 10 ] \
        || fail "all ten consumers must retain parked provenance:" "$fixture/live/overlap.out"
    [ "$(rr2_outcome independent status <"$fixture/live/overlap.out")" = succeeded ] \
        || fail "independent build did not complete:" "$fixture/live/overlap.out"

    diagnosis='The selected version provider could not verify freshness'
    [ "$(grep -Fc "$diagnosis" "$fixture/live/overlap.err")" = 1 ] \
        && ! grep -Fq "$diagnosis" "$fixture/live/overlap.out" \
        || fail "only the root should be diagnosed, on stderr:" "$fixture/live/overlap.err"

    runner="$fixture/live/pty-runner"
    {
        printf 'cd %q || exit 127\n' "$ws"
        printf 'exec'
        printf ' %q' "${argv[@]}"
        printf '\n'
    } >"$runner"
    rc=0
    timeout 60 env TERM=dumb script -qec "/bin/bash $(printf %q "$runner")" /dev/null \
        </dev/null >"$fixture/live/pty" 2>&1 || rc=$?
    [ "$rc" = 5 ] && [ "$(grep -Fc "$diagnosis" "$fixture/live/pty")" = 1 ] \
        || fail "the root cause should survive the terminal summary:" "$fixture/live/pty"
    # Four authority probes and the captured run precede this terminal run.
    "$GSA_TEST_GSA_BIN" -Mh --show 6 --state-dir "$fixture/live/state" >"$fixture/live/pty-record"
    diff -u <(rr2_plan_rows <"$fixture/live/overlap.out") <(rr2_plan_rows <"$fixture/live/pty-record") \
        && diff -u \
            <(rr2_outcome_rows <"$fixture/live/overlap.out" | awk '{$4="-"; print}') \
            <(rr2_outcome_rows <"$fixture/live/pty-record" | awk '{$4="-"; print}') \
        || fail "the terminal and pipe records disagree on decisions:" "$fixture/live/pty"

    sed -i '/^pkgver=/d' "$recipe/PKGBUILD"
    run_engine "$ws" -B --no-prefetch --state-dir "$fixture/live/state" custom
    [ "$FIXTURE_RC" = 3 ] && [ "$(rr2_outcome custom reason <<<"$FIXTURE_OUTPUT")" = sync-refused ] \
        || fail "stable declaration without literal pkgver must refuse"

)
catalog_live_inputs

printf 'gsa sync v2 fixture: PASS\n'
