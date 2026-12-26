#!/usr/bin/env bash
set -euo pipefail

# tests/gsa-abi-v2.sh — the ABI subsystem of the NATIVE engine (`gsa`,
# docs/design/gsa-contract.md §B.3/§E/§I/§J; docs/plans/plan-native-pm.md §4;
# docs/plans/plan-gentoo-qol.md M1+M2). Everything is synthetic: $TMPDIR workspaces,
# stub `makepkg`/`sudo`/`pacman`/`pacman-conf`, a fabricated pacman local
# DB whose `files` entries are this fixture's own paths, and a per-section
# state root — the real /var/lib/gsa and /var/lib/pacman are never read or
# written (asserted at fixture end).
#
# Expectations are DERIVED (rule 25(j) / contract §L.3): the wave a run must
# report is computed from this fixture's own topology edges and the
# subscription records it seeded, and every token compared is read from the
# engine's own `-Qa` surface — never hardcoded.
#
# Pinned here (nine ( subshell ) sections; run one alone with
# GSA_ABI_V2_ONLY=a…i):
#   a. token stability + the `abi-rev=` override (§J.4): the same archive
#      answers the same `-Qa` token twice; bumping `abi-rev=` moves the
#      effective token and LEAVES the derived hash unchanged (the override
#      wins over derivation's "unchanged"; derivation is never suppressed).
#   b. the computed wave (plan §4.2/§4.3): a provider whose registered
#      token moved against its consumers' recorded `:=` tokens drags exactly
#      the record-mismatch set plus its transitive consumers into the plan
#      (`abi-wave <provider> <member> <basis>` rows) — a consumer whose
#      record MATCHES stays out.
#   c. fail-toward-whole-closure (rule 25(c)): one direct consumer without
#      any record and the wave expands to the provider's FULL consumer
#      closure — a matching record cannot shrink the wave (never
#      under-expand).
#   d. under-coverage refusal (§E.3): a recorded subscriber the topology
#      cannot build refuses the run by name (`refuse abi-consumer-uncovered`),
#      rc 3, and the plan is pacman-free end to end (zero pacman lines).
#   e. the staged swap (plan §4.5): an `abi-rev=` bump moves the provider's
#      token with ZERO provide drift; the resulting wave lands in ONE
#      `pacman -U` carrying ALL of the wave's archives (provider first), the
#      member the user did not name riding along.
#   f. the `-Qa`/`-Qr` surfaces (§B.3): token/index-token/
#      subscription-in/subscription-out rows, and the revdep report naming
#      an unresolved `DT_NEEDED` by consumer, member and soname.
#   g. the multi-output false-move wall (2026-11-03): a split provider's
#      outputs share one registration instance and each carries its own
#      abi-token — a record is current when ANY shipped output still
#      carries it. Records matching the shipped token set are NO move: no
#      wave rows, and the `--leaf` plan stays exactly the named recipe
#      (the wave-flood class this wall retires).
#   h. the placeholder-record wall (2026-11-03) and the exact-selection
#      wall (2026-11-18, issue #4): a `-` subscription placeholder carries
#      NO token truth — record-less, never a token that could mismatch.
#      With matching records it gates nothing; under a REAL move it still
#      fails toward the whole closure (rule 25(c)) as an `unrecorded`
#      member — never under-expand — and `--leaf` keeps that wave
#      DIAGNOSTIC: the rows render, the plan stays exactly the named
#      recipe, and an unnamed member never refuses.
#   i. `-U --leaf` (2026-11-18, issue #4 second half): an install from
#      archives names exact archives, so the wave must not stage a consumer
#      whose archive the operator did not build; without `--leaf` the same
#      state still refuses the half-covered swap (§E.3).
#
# Red-first (contract §L.4): the fail-toward default is mutation-probed —
# breaking it makes section (c) fail naming the under-expansion; the probe
# restores the source byte-identical and `touch`es it.
#
# House conventions: `( subshell )` sections (each an isolated scenario with
# its own workspace and state root), inline oracle stubs (§D.2), `fail()`
# prefixes, and tests/lib/rr-v2.bash's run_engine with GSA_TEST_ENGINE=gsa.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-abi-v2.XXXXXX")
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

# Section filter: GSA_ABI_V2_ONLY=<a..i> runs exactly one section.
want() { [ -z "${GSA_ABI_V2_ONLY:-}" ] || [ "${GSA_ABI_V2_ONLY}" = "$1" ]; }

# ─── Stub-knob vocabulary (§D.2: declared here in the change that adds them) ─
rr2_stub_knob GSA_FAKE_STAGE_DIR "gsa-abi-v2 makepkg stub: pre-staged build tree per package id (.PKGINFO lines + optional usr/)"

# The real /var/lib/gsa must never move under this fixture (§J.3's rule that
# fixtures live behind an override): snapshot its listing now and compare at
# the end.
varlib_before=$( (find /var/lib/gsa -printf '%p %s %T@\n' 2>/dev/null || true) | sort | md5sum)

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

# write_elf64 FILE SONAME [NEEDED…] — one minimal ET_DYN (ehdr | PT_LOAD |
# PT_DYNAMIC | dyn entries | dynstr), the layout the ELF probe reads
# (crates/gsa-abi/src/test_support.rs::elf64). Two layout facts are
# load-bearing: e_phentsize is 56 (Elf64_Phdr) and PT_DYNAMIC's p_filesz
# counts EVERY dyn entry — DT_NULL, DT_STRTAB, DT_STRSZ included — or
# DT_STRSZ truncates and the probe reads empty needed/soname sets.
write_elf64() {
    local out=$1 soname=${2:-}
    shift 2
    local -a needed=("$@") tags=() vals=()
    local dynstr_len=1 dynstr_off total dyn_bytes n_entries cur s i
    n_entries=${#needed[@]}
    if [ -n "$soname" ]; then
        n_entries=$((n_entries + 1))
        dynstr_len=$((dynstr_len + ${#soname} + 1))
    fi
    for s in "${needed[@]}"; do
        dynstr_len=$((dynstr_len + ${#s} + 1))
    done
    n_entries=$((n_entries + 3)) # DT_STRTAB, DT_STRSZ, DT_NULL
    dynstr_off=$((64 + 56 + 56 + 16 * n_entries))
    total=$((dynstr_off + dynstr_len))
    dyn_bytes=$((16 * n_entries))
    cur=1
    if [ -n "$soname" ]; then
        tags+=(14)
        vals+=("$cur")
        cur=$((cur + ${#soname} + 1))
    fi
    for s in "${needed[@]}"; do
        tags+=(1)
        vals+=("$cur")
        cur=$((cur + ${#s} + 1))
    done
    tags+=(5)
    vals+=("$dynstr_off")
    tags+=(10)
    vals+=("$dynstr_len")
    tags+=(0)
    vals+=(0)
    u16() { printf "$(printf '\\x%02x\\x%02x' $(($1 & 255)) $((($1 >> 8) & 255)))"; }
    u32() {
        printf "$(printf '\\x%02x\\x%02x\\x%02x\\x%02x' $(($1 & 255)) $((($1 >> 8) & 255)) \
            $((($1 >> 16) & 255)) $((($1 >> 24) & 255)))"
    }
    u64() {
        local v=$1 out='' i
        for i in $(seq 0 7); do out="$out$(printf '\\x%02x' $(((v >> (8 * i)) & 255)))"; done
        printf "$out"
    }
    {
        printf '\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00'
        u16 3; u16 62; u32 1; u64 0; u64 64; u64 0; u32 0
        u16 64; u16 56; u16 2; u16 64; u16 0; u16 0
        u32 1; u32 5; u64 0; u64 0; u64 0; u64 "$total"; u64 "$total"; u64 4096
        u32 2; u32 6; u64 176; u64 176; u64 176; u64 "$dyn_bytes"; u64 "$dyn_bytes"; u64 8
        for i in "${!tags[@]}"; do
            u64 "${tags[$i]}"
            u64 "${vals[$i]}"
        done
        printf '\x00'
        if [ -n "$soname" ]; then printf '%s\x00' "$soname"; fi
        for s in "${needed[@]}"; do printf '%s\x00' "$s"; done
    } >"$out"
}

# stage_pkginfo STAGE PKGBASE PKGNAME PKGVER [PKGLINE…] — the staged
# `.PKGINFO` of one hand-built archive (the metadata truth rule 9 makes
# authoritative).
stage_pkginfo() {
    local stage=$1 base=$2 name=$3 ver=$4
    shift 4
    mkdir -p "$stage"
    {
        printf 'pkgbase = %s\n' "$base"
        printf 'pkgname = %s\n' "$name"
        printf 'pkgver = %s\n' "$ver"
        printf 'arch = any\n'
        if [ "$#" -gt 0 ]; then
            printf '%s\n' "$@"
        fi
    } >"$stage/.PKGINFO"
}

# make_archive OUT STAGE — one real `.pkg.tar.zst` from a prepared stage dir
# (a single tar pass: a compressed archive can never be appended to).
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

# db_entry DBROOT NAME FULL-VERSION [PROVIDE…] — one fabricated pacman
# local-DB entry (`<db>/local/<name>-<ver>/desc`), like the fish-era
# fixtures' DBs: the entry directory's mtime IS the install date
# (crates/gsa-install/src/localdb.rs), so the caller creates it AFTER the
# archives when the run must see the package as already current.
db_entry() {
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

# db_file ENTRY-DIR ABS-PATH… — append owned files to an entry. The entries
# are the fixture's own absolute paths MINUS the leading slash: the probe
# resolves them at the exact host path, so every byte read stays under
# $fixture (hermetic probing, plan §4.6).
db_file() {
    local dir=$1
    shift
    local p
    for p in "$@"; do
        printf '%s\n' "${p#/}" >>"$dir/files"
    done
}

# write_stub_makepkg DIR — the scenario makepkg: one real `.pkg.tar.zst`
# per build from the fixture's pre-staged tree ($GSA_FAKE_STAGE_DIR/<id>),
# the version fixed at 1.0.0-1 (token stability is the subject here, not
# version churn).
write_stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -eu
case " $* " in
*" --verifysource "*) exit 0 ;; # fetch children are advisory here
esac
id=$(basename "$PWD")
src="${GSA_FAKE_STAGE_DIR:?}/$id"
# Split-output build (§D.2 knob use): every pre-staged tree under
# $src/split/<pkgname>/ becomes its own archive — one build, one
# registration instance, one row per output (the multi-output walls g/h).
if [ -d "$src/split" ]; then
    for out in "$src/split"/*; do
        name=$(basename "$out")
        stage="$PWD/.stage-$name"
        cp -a "$out" "$stage"
        if [ -d "$stage/usr" ]; then
            tar --zstd -cf "$PKGDEST/$name-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO usr
        else
            tar --zstd -cf "$PKGDEST/$name-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
        fi
        rm -rf "$stage"
    done
    exit 0
fi
stage="$PWD/.stage-$id"
cp -a "$src" "$stage"
if [ -d "$stage/usr" ]; then
    tar --zstd -cf "$PKGDEST/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO usr
else
    tar --zstd -cf "$PKGDEST/$id-1.0.0-1-any.pkg.tar.zst" -C "$stage" .PKGINFO
fi
rm -rf "$stage"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# write_stub_sudo DIR — the sudo passthrough stub (the engine may only ever
# run `sudo -n <cmd>`, §K.3).
write_stub_sudo() {
    cat >"$1/bin/sudo" <<'EOF'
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
    chmod +x "$1/bin/sudo"
}

# write_stub_pacman DIR — the transaction oracle: one `pacman …` argv line
# per invocation (the staged-swap sections count these).
write_stub_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
exit 0
EOF
    chmod +x "$1/bin/pacman"
}

# write_stub_pacman_conf DIR DBROOT — `pacman-conf DBPath` answers the
# fixture's fabricated DB root, never the host's.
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

# abi_ws WS DB STAGE-DIR — one workspace with all four stubs on PATH and the
# fabricated DB wired in.
abi_ws() {
    local ws=$1 db=$2 stage=$3
    write_stub_makepkg "$ws"
    write_stub_sudo "$ws"
    write_stub_pacman "$ws"
    write_stub_pacman_conf "$ws" "$db"
    export PATH="$ws/bin:$PATH"
    export GSA_FAKE_STAGE_DIR="$stage"
    export GSA_FAKE_PACMAN_LOG="$fixture/pacman.log"
    : >"$GSA_FAKE_PACMAN_LOG"
}

# stage_tree STAGE-DIR ID VER [PKGLINE…] — the pre-staged build tree the
# makepkg stub packages (no payload: token truth comes from .PKGINFO
# provides here).
stage_tree() {
    local stage=$1 id=$2 ver=$3
    shift 3
    stage_pkginfo "$stage/$id" "$id" "$id" "$ver" "$@"
}

# qa_row OUTPUT ID KIND — one `-Qa` row (`<id> <kind> …`).
qa_row() {
    printf '%s\n' "$1" | awk -v id="$2" -v kind="$3" '$1 == id && $2 == kind { print; exit }'
}

# sub_token STATE CONSUMER PROVIDER — the recorded token, empty when the
# record is absent OR carries the `-` placeholder (a record without token
# truth is record-less for every wave decision — never a token that could
# match or mismatch, 2026-11-03).
sub_token() {
    local tok
    tok=$(awk -F'|' -v c="$2" -v p="$3" '$1 == c && $3 == p { print $4; exit }' \
        "$1/abi/subscriptions" 2>/dev/null || true)
    [ "$tok" = "-" ] && tok=""
    printf '%s\n' "$tok"
}

# assert_wave_rows BLOB WHAT — every `abi-wave` row carries the basis
# vocabulary.
assert_wave_rows() {
    local blob=$1 what=$2 bad
    bad=$(printf '%s\n' "$blob" | grep '^abi-wave ' | grep -Ev \
        '^abi-wave [^ ]+ [^ ]+ (recorded|unrecorded|content-truth|coupled-must|closure)$' || true)
    [ -z "$bad" ] || fail "$what: malformed abi-wave row(s): $bad"
}
# direct_consumers WS PROVIDER — ids whose edges name the provider (a
# build-order edge means "consumes": the consumer builds after it).
direct_consumers() {
    awk -F'|' -v p="$2" '{
        n = split($4, e, ",")
        for (i = 1; i <= n; i++) if (e[i] == p) print $1
    }' < <(cd "$1" && "${GSA_TEST_GSA_BIN:-gsa}" -Qt)
}

# closure_of WS SEEDS… — the seeds plus every transitive consumer, one per
# line, sorted.
closure_of() {
    local ws=$1
    shift
    local out=" $* " front=" $* " next c d
    while [ -n "${front// /}" ]; do
        next=""
        for c in $front; do
            for d in $(direct_consumers "$ws" "$c"); do
                case "$out" in
                *" $d "*) ;;
                *)
                    out="$out$d "
                    next="$next$d "
                    ;;
                esac
            done
        done
        front=$next
    done
    tr ' ' '\n' <<<"$out" | sed '/^$/d' | sort -u
}

# expected_wave_members WS STATE PROVIDER NEW-TOKEN — the wave the records
# and edges demand (rule 25(j)): the record-mismatch direct consumers plus
# their transitive consumers; when ANY direct consumer has no record at all,
# the fail-toward-whole-closure default engages and the provider's FULL
# consumer closure rebuilds (a matching record cannot shrink it).
expected_wave_members() {
    local ws=$1 state=$2 prov=$3 new=$4 fallback=0 seeds='' c tok
    for c in $(direct_consumers "$ws" "$prov"); do
        tok=$(sub_token "$state" "$c" "$prov")
        if [ -z "$tok" ]; then
            fallback=1
        fi
    done
    if [ "$fallback" = 1 ]; then
        closure_of "$ws" "$prov" | grep -v "^$prov$"
    else
        for c in $(direct_consumers "$ws" "$prov"); do
            tok=$(sub_token "$state" "$c" "$prov")
            if [ "$tok" != "$new" ]; then
                seeds="$seeds $c"
            fi
        done
        closure_of "$ws" $seeds
    fi
}

# wave_members OUTPUT PROVIDER — the `abi-wave` rows' member set for one
# provider (sorted).
wave_members() {
    printf '%s\n' "$1" | awk -v p="$2" '$1 == "abi-wave" && $2 == p { print $3 }' | sort
}

if want a; then
    # ─── 1. token stability + the abi-rev= override (§J.4) ─────────────────
    (
        set -euo pipefail
        ws="$fixture/a/ws"
        state="$fixture/a/state"
        db="$fixture/a/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/a/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" tok "$gsa_meta_any" git

        stage="$fixture/a/stage-tok"
        stage_pkginfo "$stage" tok tok "1.0.0-1" 'provides = libtok.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libtok.so" libtok.so.1
        make_archive "$ws/packages/tok/tok-1.0.0-1-any.pkg.tar.zst" "$stage"

        run_engine "$ws" -Qa --state-dir "$state" tok
        [ "$FIXTURE_RC" = 0 ] || fail "a: -Qa on a built archive is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        first=$(qa_row "$FIXTURE_OUTPUT" tok token)
        [ -n "$first" ] || fail "a: -Qa prints a token row for tok: $FIXTURE_OUTPUT"
        vgrep "$first" -Eq \
            '^tok token [^ ]+ source=archive derived=[0-9a-f]+ -$' \
            || fail "a: token row shape (§B.3), got: $first"

        run_engine "$ws" -Qa --state-dir "$state" tok
        [ "$FIXTURE_RC" = 0 ] || fail "a: second -Qa is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        second=$(qa_row "$FIXTURE_OUTPUT" tok token)
        [ "$first" = "$second" ] \
            || fail "a: the same archive answers the same token (stability): $first vs $second"

        # The declared override: same archive, `abi-rev=7` on the record.
        set_topology_record "$ws" tok git "" "abi-rev=7"
        run_engine "$ws" -Qa --state-dir "$state" tok
        [ "$FIXTURE_RC" = 0 ] || fail "a: -Qa after the override is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        third=$(qa_row "$FIXTURE_OUTPUT" tok token)
        vgrep "$third" -Eq \
            '^tok token rev7-[0-9a-f]+ source=archive derived=[0-9a-f]+ abi-rev=7$' \
            || fail "a: the override wins over derivation (rev7-… token, abi-rev=7), got: $third"

        # Derived (rule 25(j): every comparison is engine-derived): the
        # derived hash is unchanged, the effective token moved.
        old_derived=$(awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^derived=/) { sub(/^derived=/, "", $i); print $i } }' <<<"$first")
        new_derived=$(awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^derived=/) { sub(/^derived=/, "", $i); print $i } }' <<<"$third")
        old_effective=$(awk '{ print $3 }' <<<"$first")
        new_effective=$(awk '{ print $3 }' <<<"$third")
        [ "$old_derived" = "$new_derived" ] \
            || fail "a: the derived hash must not move under an override: $old_derived vs $new_derived"
        [ "$old_effective" != "$new_effective" ] \
            || fail "a: the effective token must move with abi-rev=: $old_effective"
        [ "$new_effective" = "rev7-$new_derived" ] \
            || fail "a: effective = rev<n>-<derived>: $new_effective (derived $new_derived)"

        # And stable again under the override.
        run_engine "$ws" -Qa --state-dir "$state" tok
        [ "$(qa_row "$FIXTURE_OUTPUT" tok token)" = "$third" ] \
            || fail "a: the overridden token is stable too: $third"
        echo "section a ok"
    )
fi

if want b; then
    # ─── 2. the wave is the record-mismatch consumer set (plan §4.2/§4.3) ──
    (
        set -euo pipefail
        ws="$fixture/b/ws"
        state="$fixture/b/state"
        db="$fixture/b/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/b/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" c1 "$gsa_meta_any" git
        add_package "$ws" c2 "$gsa_meta_any" git
        add_package "$ws" c3 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" c1 git "lib" ""
        set_topology_record "$ws" c2 git "lib" ""
        set_topology_record "$ws" c3 git "c1" ""

        # One stub build pass registers every token in the binpkg index.
        stage_tree "$fixture/b/stage" lib "1.0.0-1" 'provides = libx.so=1-64'
        stage_tree "$fixture/b/stage" c1 "1.0.0-1"
        stage_tree "$fixture/b/stage" c2 "1.0.0-1"
        stage_tree "$fixture/b/stage" c3 "1.0.0-1"
        run_engine "$ws" -B --no-prefetch --state-dir "$state" lib c1 c2 c3
        [ "$FIXTURE_RC" = 0 ] || fail "b: the stub build pass is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # Tokens come from the engine's own -Qa surface, never hardcoded.
        run_engine "$ws" -Qa --state-dir "$state" lib c1
        t_lib=$(qa_row "$FIXTURE_OUTPUT" lib token | awk '{ print $3 }')
        t_c1=$(qa_row "$FIXTURE_OUTPUT" c1 token | awk '{ print $3 }')
        [ -n "$t_lib" ] && [ -n "$t_c1" ] || fail "b: -Qa derived tokens for lib and c1: $FIXTURE_OUTPUT"

        # The records this fixture installs: c1 recorded a STALE token of
        # lib (mismatch → rebuild), c2 recorded lib's CURRENT token (match →
        # stays out), c3 recorded c1's current token (no c1 move at all).
        # Fixture-side writes into the engine-owned state tree (W5: state/ is
        # root-owned after the build pass above), so the seeded records land
        # through the real sudo — the record must exist regardless of owner.
        /usr/bin/sudo -n mkdir -p "$state/abi"
        {
            printf 'c1|0:1.0.0-1|lib|stale-token\n'
            printf 'c2|0:1.0.0-1|lib|%s\n' "$t_lib"
            printf 'c3|0:1.0.0-1|c1|%s\n' "$t_c1"
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        run_engine "$ws" -B --dry-run lib c1 c2 c3
        [ "$FIXTURE_RC" = 0 ] || fail "b: the plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        assert_wave_rows "$FIXTURE_OUTPUT" "b"
        expected=$(expected_wave_members "$ws" "$state" lib "$t_lib")
        got=$(wave_members "$FIXTURE_OUTPUT" lib)
        [ "$got" = "$expected" ] \
            || fail "b: wave must equal the record-mismatch set plus its closure (rule 25(j)): want [$expected], got [$got]:
$FIXTURE_OUTPUT"
        [ "$got" = "c1
c3" ] || fail "b: derived expectation must be the mismatch set + closure (c1, c3), got [$got]"
        # The matching record stays out — the wave never over-expands here.
        vgrep "$got" -qx c2 \
            && fail "b: c2's record MATCHES the provider token — it must stay out of the wave:"
        echo "section b ok"
    )
fi

if want c; then
    # ─── 3. fail-toward-whole-closure (rule 25(c): never under-expand) ─────
    (
        set -euo pipefail
        ws="$fixture/c/ws"
        state="$fixture/c/state"
        db="$fixture/c/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/c/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" c1 "$gsa_meta_any" git
        add_package "$ws" c2 "$gsa_meta_any" git
        add_package "$ws" c3 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" c1 git "lib" ""
        set_topology_record "$ws" c2 git "lib" ""
        set_topology_record "$ws" c3 git "lib" ""

        stage_tree "$fixture/c/stage" lib "1.0.0-1" 'provides = libx.so=1-64'
        stage_tree "$fixture/c/stage" c1 "1.0.0-1"
        stage_tree "$fixture/c/stage" c2 "1.0.0-1"
        stage_tree "$fixture/c/stage" c3 "1.0.0-1"
        run_engine "$ws" -B --no-prefetch --state-dir "$state" lib c1 c2 c3
        [ "$FIXTURE_RC" = 0 ] || fail "c: the stub build pass is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        run_engine "$ws" -Qa --state-dir "$state" lib
        t_lib=$(qa_row "$FIXTURE_OUTPUT" lib token | awk '{ print $3 }')
        [ -n "$t_lib" ] || fail "c: -Qa derived a token for lib: $FIXTURE_OUTPUT"

        # c1's record MATCHES (it would stay out of any exact wave), c2's
        # MISMATCHES (the move is observable), and c3 has NO record at all —
        # the missing record is what must fail toward the whole closure.
        # (W5: seeded through the real sudo — state/ is engine-owned.)
        /usr/bin/sudo -n mkdir -p "$state/abi"
        {
            printf 'c1|0:1.0.0-1|lib|%s\n' "$t_lib"
            printf 'c2|0:1.0.0-1|lib|stale-token\n'
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        run_engine "$ws" -B --dry-run lib c1 c2 c3
        [ "$FIXTURE_RC" = 0 ] || fail "c: the plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        assert_wave_rows "$FIXTURE_OUTPUT" "c"
        expected=$(expected_wave_members "$ws" "$state" lib "$t_lib")
        got=$(wave_members "$FIXTURE_OUTPUT" lib)
        [ "$got" = "$expected" ] \
            || fail "c: one missing record must fail toward the provider's FULL consumer closure (rule 25(c)): want [$expected], got [$got]:
$FIXTURE_OUTPUT"
        [ "$got" = "c1
c2
c3" ] || fail "c: derived expectation must be the full closure (c1, c2, c3), got [$got]"
        # A matching record cannot shrink the whole-closure rule, and the
        # missing record is NAMED `unrecorded` (the fail-toward markers).
        vgrep "$FIXTURE_OUTPUT" -q '^abi-wave lib c1 closure$' \
            || fail "c: c1 must join the wave despite its matching record (the fail-toward whole-closure sweep):
$FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -q '^abi-wave lib c3 unrecorded$' \
            || fail "c: the record-less consumer is named 'unrecorded' (the fail-toward default):
$FIXTURE_OUTPUT"
        echo "section c ok"
    )
fi

if want d; then
    # ─── 4. under-coverage refusal (§E.3: named, rc 3, pacman-free) ────────
    (
        set -euo pipefail
        ws="$fixture/d/ws"
        state="$fixture/d/state"
        db="$fixture/d/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/d/stage"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" c1 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" c1 git "lib" ""

        stage="$fixture/d/stage-lib"
        stage_pkginfo "$stage" lib lib "1.0.0-1" 'provides = libx.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libx.so" libx.so.1
        make_archive "$ws/packages/lib/lib-1.0.0-1-any.pkg.tar.zst" "$stage"
        db_entry "$db" lib "0:1.0.0-1" 'libx.so=1-64' >/dev/null

        # A recorded subscriber (`ghost`) the topology has no record for AND
        # the local DB still carries: it will break when the provides move
        # and this workspace can never rebuild it, so the swap is
        # under-covered. (A subscriber NEITHER in the topology NOR installed
        # is a dead record instead — skipped by name, d2 below.)
        # (W5: seeded through the real sudo — state/ may already be
        # engine-owned from an earlier section's runs.)
        db_entry "$db" ghost 1-1 >/dev/null
        /usr/bin/sudo -n mkdir -p "$state/abi"
        printf 'ghost|0:1.0.0-1|lib|stale-token\n' \
            | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        run_engine "$ws" -U --state-dir "$state" --config "$ws/pacman.conf" lib
        [ "$FIXTURE_RC" = 3 ] \
            || fail "d: under-coverage refuses with rc 3 (§G.1), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^ghost refused abi-consumer-uncovered lib$' \
            || fail "d: the refusal is named per member (§E.3), got:
$FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -q 'install-refused abi-consumer-uncovered lib' \
            || fail "d: the outcome names the refusal class, got:
$FIXTURE_OUTPUT"
        if grep -q '^pacman ' "$GSA_FAKE_PACMAN_LOG"; then
            fail "d: a refusing plan is pacman-free end to end (rule 25(h)):" "$GSA_FAKE_PACMAN_LOG"
        fi

        # d3: a PARTIAL local DB is UNKNOWN world state (rule 71), never an
        # empty one. `-U` names its archives directly, so it cannot refuse
        # here — but it must not read an unreadable entry as "not installed"
        # and drop a real consumer from the wave (round-4 review 2026-11-20).
        cp "$db/local/ghost-1-1/desc" "$fixture/d/ghost.desc"
        printf 'not-a-desc\n' >"$db/local/ghost-1-1/desc"
        run_engine "$ws" -U --state-dir "$state" --config "$ws/pacman.conf" lib
        cp "$fixture/d/ghost.desc" "$db/local/ghost-1-1/desc"
        [[ $FIXTURE_OUTPUT == *"skipping malformed local-DB entry"* ]] ||
            fail "d3: the corruption did not reach the reader: $FIXTURE_OUTPUT"
        [ "$FIXTURE_RC" = 3 ] \
            || fail "d3: a partial DB must refuse the swap, got rc $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT == *"installed world is unknown"* ]] ||
            fail "d3: the refusal does not name the unknown world: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT != *"ghost refused"* ]] ||
            fail "d3: a partial DB still produced a wave verdict: $FIXTURE_OUTPUT"

        # d2: the dead-record refinement (2026-10-30). `deadghost` is NEITHER
        # in the topology NOR installed — a retired/uninstalled build's
        # leftover record that can neither break nor be covered. It is
        # skipped by name (never silently), the live wave member (c1, stale
        # record, archive present) still lands, and the run is NOT refused.
        # c1 is a LIVE consumer: it must be in the installed world, or the
        # wave correctly treats its record as dead (§C.3/§E.3 amendments
        # 2026-11-20). Entry before the archive keeps its install date older,
        # so the decision is `install`, not `already-current`.
        db_entry "$db" c1 "0:1.0.0-1" >/dev/null
        stage="$fixture/d/stage-c1"
        stage_pkginfo "$stage" c1 c1 "1.0.0-1"
        make_archive "$ws/packages/c1/c1-1.0.0-1-any.pkg.tar.zst" "$stage"
        {
            printf 'c1|0:1.0.0-1|lib|stale-token\n'
            printf 'deadghost|0:1.0.0-1|lib|stale-token\n'
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null
        : >"$GSA_FAKE_PACMAN_LOG"
        run_engine "$ws" -U --state-dir "$state" --config "$ws/pacman.conf" lib
        [ "$FIXTURE_RC" = 0 ] \
            || fail "d2: a dead record must not refuse the swap (got $FIXTURE_RC): $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Fxq 'abi-stale-record lib deadghost dead-record' \
            || fail "d2: the skipped record is not reported by name, got:
$FIXTURE_OUTPUT"
        if grep -q 'abi-consumer-uncovered' <<<"$FIXTURE_OUTPUT"; then
            fail "d2: a dead record rendered a refusal row: $FIXTURE_OUTPUT"
        fi
        vgrep "$FIXTURE_OUTPUT" -Eq '^c1 install ok$' \
            || fail "d2: the live wave member must still land, got:
$FIXTURE_OUTPUT"
        txn_count=$(grep -c '^pacman ' "$GSA_FAKE_PACMAN_LOG" || true)
        [ "$txn_count" = 1 ] \
            || fail "d2: the wave lands in ONE pacman -U, got $txn_count:" "$GSA_FAKE_PACMAN_LOG"
        echo "section d ok"
    )
fi

if want e; then
    # ─── 5. the staged swap: ONE pacman -U per wave (plan §4.5) ────────────
    (
        set -euo pipefail
        ws="$fixture/e/ws"
        state="$fixture/e/state"
        db="$fixture/e/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/e/stage"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" app1 "$gsa_meta_any" git
        add_package "$ws" app2 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" app1 git "lib" ""
        set_topology_record "$ws" app2 git "app1" ""

        # Hand-built archives: lib ships the provide + soname, the apps link
        # it (the subscription recording's file truth).
        stage="$fixture/e/stage-lib"
        stage_pkginfo "$stage" lib lib "1.0.0-1" 'provides = libx.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libx.so" libx.so.1
        make_archive "$ws/packages/lib/lib-1.0.0-1-any.pkg.tar.zst" "$stage"
        stage="$fixture/e/stage-app1"
        stage_pkginfo "$stage" app1 app1 "1.0.0-1" 'provides = libapp1.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libapp1.so" libapp1.so.1 libx.so
        make_archive "$ws/packages/app1/app1-1.0.0-1-any.pkg.tar.zst" "$stage"
        stage="$fixture/e/stage-app2"
        stage_pkginfo "$stage" app2 app2 "1.0.0-1"
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libapp2.so" libapp2.so.2 libapp1.so
        make_archive "$ws/packages/app2/app2-1.0.0-1-any.pkg.tar.zst" "$stage"

        # The installed view (entry mtime IS the install date — created
        # AFTER the archives, so a checked run sees everything as already
        # current and only the wave's skip suppression lets it land).
        e_lib=$(db_entry "$db" lib "0:1.0.0-1" 'libx.so=1-64')
        e_app1=$(db_entry "$db" app1 "0:1.0.0-1" 'libapp1.so=1-64')
        e_app2=$(db_entry "$db" app2 "0:1.0.0-1")
        mkdir -p "$fixture/e/dbfiles/lib/usr/lib" "$fixture/e/dbfiles/app1/usr/lib" \
            "$fixture/e/dbfiles/app2/usr/lib"
        write_elf64 "$fixture/e/dbfiles/lib/usr/lib/libx.so" libx.so.1
        write_elf64 "$fixture/e/dbfiles/app1/usr/lib/libapp1.so" libapp1.so.1 libx.so
        write_elf64 "$fixture/e/dbfiles/app2/usr/lib/libapp2.so" libapp2.so.2 libapp1.so
        db_file "$e_lib" "$fixture/e/dbfiles/lib/usr/lib/libx.so"
        db_file "$e_app1" "$fixture/e/dbfiles/app1/usr/lib/libapp1.so"
        db_file "$e_app2" "$fixture/e/dbfiles/app2/usr/lib/libapp2.so"

        # Pass 1 (force): everything lands and records its `:=`
        # subscriptions against the recorded provider tokens.
        run_engine "$ws" -Uf --state-dir "$state" --config "$ws/pacman.conf" lib app1 app2
        [ "$FIXTURE_RC" = 0 ] || fail "e: pass 1 is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ -s "$state/abi/subscriptions" ] \
            || fail "e: pass 1 recorded the := subscriptions (plan §4.1)"
        grep -q '^app1|[^|]*|lib|' "$state/abi/subscriptions" \
            || fail "e: app1 recorded its subscription to lib:" "$state/abi/subscriptions"

        # The move: an `abi-rev=` bump changes lib's token with ZERO provide
        # drift (so no `abi-soname` refusal can fire).
        set_topology_record "$ws" lib git "" "abi-rev=1"
        : >"$GSA_FAKE_PACMAN_LOG"

        # Pass 2 (checked): `gsa -U lib app1` — app2 rides the wave as a
        # computed addition, and the wave lands in ONE transaction.
        run_engine "$ws" -U --state-dir "$state" --config "$ws/pacman.conf" lib app1
        [ "$FIXTURE_RC" = 0 ] || fail "e: pass 2 is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        txn_count=$(grep -c '^pacman ' "$GSA_FAKE_PACMAN_LOG" || true)
        [ "$txn_count" = 1 ] \
            || fail "e: the wave lands in ONE pacman -U (plan §4.5), got $txn_count:" "$GSA_FAKE_PACMAN_LOG"
        txn=$(grep '^pacman ' "$GSA_FAKE_PACMAN_LOG")
        for name in lib-1.0.0-1-any.pkg.tar.zst app1-1.0.0-1-any.pkg.tar.zst app2-1.0.0-1-any.pkg.tar.zst; do
            case "$txn" in
            *"$name"*) ;;
            *) fail "e: the one transaction carries ALL of the wave's archives ($name missing):" "$GSA_FAKE_PACMAN_LOG" ;;
            esac
        done
        # app2 was not named by the user — it joined as the wave's addition.
        vgrep "$FIXTURE_OUTPUT" -Eq '^app2 install ok$' \
            || fail "e: the wave's unnamed member is an install row (wave_heal), got:
$FIXTURE_OUTPUT"
        echo "section e ok"
    )
fi

if want f; then
    # ─── 6. the -Qa/-Qr surfaces (§B.3) ────────────────────────────────────
    (
        set -euo pipefail
        ws="$fixture/f/ws"
        state="$fixture/f/state"
        db="$fixture/f/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/f/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" ghostpkg "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" ghostpkg git "lib" ""

        stage_tree "$fixture/f/stage" lib "1.0.0-1" 'provides = libx.so=1-64'
        stage_tree "$fixture/f/stage" ghostpkg "1.0.0-1"
        run_engine "$ws" -B --no-prefetch --state-dir "$state" lib ghostpkg
        [ "$FIXTURE_RC" = 0 ] || fail "f: the stub build pass is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # (W5: seeded through the real sudo — state/ is engine-owned.)
        /usr/bin/sudo -n mkdir -p "$state/abi"
        {
            printf 'ghostpkg|0:1.0.0-1|lib|recorded-token\n'
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        # -Qa: the token fact, the index's recorded token, and the
        # subscription rows in/out — all derived from the state truth.
        run_engine "$ws" -Qa --state-dir "$state" lib
        [ "$FIXTURE_RC" = 0 ] || fail "f: -Qa is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$(qa_row "$FIXTURE_OUTPUT" lib token)" -Eq \
            '^lib token [^ ]+ source=archive derived=[0-9a-f]+ -$' \
            || fail "f: token row shape (§B.3), got: $FIXTURE_OUTPUT"
        vgrep "$(qa_row "$FIXTURE_OUTPUT" lib index-token)" -Eq \
            '^lib index-token [^ ]+$' \
            || fail "f: index-token row shape (§B.3), got: $FIXTURE_OUTPUT"
        vgrep "$(qa_row "$FIXTURE_OUTPUT" lib subscription-in)" -Eq \
            '^lib subscription-in ghostpkg 0:1\.0\.0-1 recorded-token$' \
            || fail "f: subscription-in row shape (§B.3), got: $FIXTURE_OUTPUT"
        # Nothing is installed in this fixture yet: the recipe's derived
        # token must not read as the installed one (blind-review finding,
        # 2026-11-11 — `-Qa` answered for packages pacman did not have).
        vgrep "$FIXTURE_OUTPUT" -Fxq 'lib installed=no' \
            || fail "f: -Qa must say the recipe is not installed, got: $FIXTURE_OUTPUT"
        run_engine "$ws" -Qa --state-dir "$state" ghostpkg
        vgrep "$(qa_row "$FIXTURE_OUTPUT" ghostpkg subscription-out)" -Eq \
            '^ghostpkg subscription-out lib recorded-token$' \
            || fail "f: subscription-out row shape (§B.3), got: $FIXTURE_OUTPUT"

        # -Qr: an installed member whose DT_NEEDED resolves to nothing names
        # consumer, member and soname.
        e_ghost=$(db_entry "$db" ghostpkg "0:1.0.0-1")
        mkdir -p "$fixture/f/dbfiles/ghostpkg/usr/lib"
        write_elf64 "$fixture/f/dbfiles/ghostpkg/usr/lib/libghost.so" libghost.so.1 libmissing.so.9
        db_file "$e_ghost" "$fixture/f/dbfiles/ghostpkg/usr/lib/libghost.so"
        run_engine "$ws" -Qr --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "f: -Qr is rc 0 (report-only), got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq \
            '^unresolved ghostpkg [^ ]*libghost\.so libmissing\.so\.9$' \
            || fail "f: -Qr names the unresolved need (consumer member soname), got:
$FIXTURE_OUTPUT"

        # An exact pin follows pacman's `=` semantics (`-T`), not string
        # equality: `lib=1.0.0` is SATISFIED by an installed `0:1.0.0-1`, so
        # it is no finding at all (2026-11-11 blind-review finding: every
        # satisfied pin was reported stale). A pin the provider does not
        # hold is still reported.
        db_entry "$db" lib "0:1.0.0-1" >/dev/null
        run_engine "$ws" -Qa --state-dir "$state" lib
        if vgrep "$FIXTURE_OUTPUT" -Fxq 'lib installed=no'; then
            fail "f: an installed recipe must not be reported installed=no: $FIXTURE_OUTPUT"
        fi
        e_pin=$(db_entry "$db" pinner "0:2.0.0-1")
        printf '\n%%DEPENDS%%\nlib=1.0.0\n' >>"$e_pin/desc"
        run_engine "$ws" -Qr --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "f: -Qr rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        if grep -q '^exact-pin pinner ' <<<"$FIXTURE_OUTPUT"; then
            fail "f: a satisfied exact pin must never be reported (pacman -T semantics), got:
$FIXTURE_OUTPUT"
        fi
        printf '\n%%DEPENDS%%\nlib=9.9.9\n' >>"$e_pin/desc"
        run_engine "$ws" -Qr --state-dir "$state"
        [ "$FIXTURE_RC" = 0 ] || fail "f: -Qr rc=$FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^exact-pin pinner lib=9\.9\.9 stale 0:1\.0\.0-1$' \
            || fail "f: an unsatisfied exact pin must be reported stale, got:
$FIXTURE_OUTPUT"
        echo "section f ok"
    )
fi

if want g; then
    # ─── 7. the multi-output false-move wall (2026-11-03) ─────────────────
    # A split provider's outputs share ONE registration instance and each
    # carries its own abi-token: a consumer record is CURRENT when ANY
    # shipped output still carries it. Comparing against one arbitrary
    # output row made every rebuild of a split recipe read as a token move
    # and drag the consumer world into the plan (the `--leaf` wave flood).
    # The wall: records matching the shipped token set → NO wave, and the
    # `--leaf` plan stays exactly the named recipe.
    (
        set -euo pipefail
        ws="$fixture/g/ws"
        state="$fixture/g/state"
        db="$fixture/g/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/g/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" c1 "$gsa_meta_any" git
        add_package "$ws" c2 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" c1 git "lib" ""
        set_topology_record "$ws" c2 git "lib" ""
        # The split recipe: one build, two outputs, two distinct tokens.
        printf 'pkgname=(lib libx-devel)\n' >"$ws/packages/lib/PKGBUILD"
        echo "pkgname = libx-devel" >>"$ws/packages/lib/.SRCINFO"
        stage_pkginfo "$fixture/g/stage/lib/split/lib" lib lib "1.0.0-1" \
            'provides = libx.so=1-64'
        stage_pkginfo "$fixture/g/stage/lib/split/libx-devel" lib libx-devel "1.0.0-1" \
            'provides = liby.so=1-64'
        stage_tree "$fixture/g/stage" c1 "1.0.0-1"
        stage_tree "$fixture/g/stage" c2 "1.0.0-1"
        run_engine "$ws" -B --no-prefetch --state-dir "$state" lib c1 c2
        [ "$FIXTURE_RC" = 0 ] || fail "g: the stub build pass is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # Registered token truth, one row per output, straight from the
        # engine's own index (the exact rows the wave check reads).
        index_token() {
            {
                grep "\"recipe_id\":\"$2\"" "$state/index/binpkg.jsonl" \
                    | grep "\"pkgnames\":\[\"$3\"\]" \
                    | sed -n 's/.*"abi_token":"\([^"]*\)".*/\1/p' \
                    | tail -1
            } || true
        }
        t_main=$(index_token "$state" lib lib)
        t_devel=$(index_token "$state" lib libx-devel)
        [ -n "$t_main" ] && [ -n "$t_devel" ] && [ "$t_main" != "$t_devel" ] \
            || fail "g: the two outputs must register distinct tokens (t_main=$t_main t_devel=$t_devel)"
        # c1 linked the main output's library, c2 the devel output's — each
        # recorded ITS provider output's token, both currently shipped.
        /usr/bin/sudo -n mkdir -p "$state/abi"
        {
            printf 'c1|0:1.0.0-1|lib|%s\n' "$t_main"
            printf 'c2|0:1.0.0-1|lib|%s\n' "$t_devel"
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        run_engine "$ws" -B --dry-run --leaf lib
        [ "$FIXTURE_RC" = 0 ] || fail "g: the wall plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -q '^abi-wave ' \
            && fail "g: records matching the shipped token set are NO move — a split rebuild must not drag a wave:
$FIXTURE_OUTPUT"
        [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = "lib" ] \
            || fail "g: --leaf plans exactly the named recipe (no wave additions): $FIXTURE_OUTPUT"
        echo "section g ok"
    )
fi

if want h; then
    # ─── 8. the placeholder-record wall (2026-11-03) ──────────────────────
    # A `-` subscription placeholder carries NO token truth — record-less,
    # never a token that could mismatch (the false-move class). Beside
    # matching records it gates nothing; under a REAL move it fails toward
    # the whole closure (rule 25(c)) as an `unrecorded` member — never
    # under-expand.
    (
        set -euo pipefail
        ws="$fixture/h/ws"
        state="$fixture/h/state"
        db="$fixture/h/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/h/stage"
        mkdir -p "$db"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib2 "$gsa_meta_any" git
        add_package "$ws" c4 "$gsa_meta_any" git
        add_package "$ws" c5 "$gsa_meta_any" git
        set_topology_record "$ws" lib2 git "" ""
        set_topology_record "$ws" c4 git "lib2" ""
        set_topology_record "$ws" c5 git "lib2" ""
        stage_tree "$fixture/h/stage" lib2 "1.0.0-1" 'provides = libz.so=1-64'
        stage_tree "$fixture/h/stage" c4 "1.0.0-1"
        stage_tree "$fixture/h/stage" c5 "1.0.0-1"
        # The non-leaf control below grows the plan by the wave; both
        # consumers are LIVE (installed) so the wave's own world filter keeps
        # them (§E.3 amendment 2026-11-20).
        db_entry "$db" c4 "0:1.0.0-1" >/dev/null
        db_entry "$db" c5 "0:1.0.0-1" >/dev/null
        run_engine "$ws" -B --no-prefetch --state-dir "$state" lib2 c4 c5
        [ "$FIXTURE_RC" = 0 ] || fail "h: the stub build pass is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"

        # Tokens come from the engine's own -Qa surface, never hardcoded.
        run_engine "$ws" -Qa --state-dir "$state" lib2
        t_lib2=$(qa_row "$FIXTURE_OUTPUT" lib2 token | awk '{ print $3 }')
        [ -n "$t_lib2" ] || fail "h: -Qa derived the lib2 token: $FIXTURE_OUTPUT"

        # c4's record is a `-` placeholder (no token truth); c5's matches.
        /usr/bin/sudo -n mkdir -p "$state/abi"
        {
            printf 'c4|0:1.0.0-1|lib2|-\n'
            printf 'c5|0:1.0.0-1|lib2|%s\n' "$t_lib2"
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null

        run_engine "$ws" -B --dry-run --leaf lib2
        [ "$FIXTURE_RC" = 0 ] || fail "h: the wall plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -q '^abi-wave ' \
            && fail "h: a placeholder is record-less, never a token move:
$FIXTURE_OUTPUT"
        [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = "lib2" ] \
            || fail "h: --leaf plans exactly the named recipe (no wave additions): $FIXTURE_OUTPUT"

        # Contrast (the exact-selection wall, 2026-11-18 — issue #4): a REAL
        # record mismatch computes the same derived wave, but `--leaf` keeps
        # the plan EXACT (contract §B.8/§C.3: "build exactly the named
        # recipes, no consumer expansion"). The `abi-wave` rows still render
        # — they are how an operator learns what to rebuild — and the
        # placeholder consumer is still named `unrecorded` (fail-toward,
        # never under-expand) in that diagnostic; it just joins no plan.
        {
            printf 'c4|0:1.0.0-1|lib2|-\n'
            printf 'c5|0:1.0.0-1|lib2|stale-token\n'
        } | /usr/bin/sudo -n tee "$state/abi/subscriptions" >/dev/null
        run_engine "$ws" -B --dry-run --leaf lib2
        [ "$FIXTURE_RC" = 0 ] || fail "h: the real-move plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        expected=$(expected_wave_members "$ws" "$state" lib2 "$t_lib2")
        got=$(wave_members "$FIXTURE_OUTPUT" lib2)
        [ "$got" = "$expected" ] \
            || fail "h: a real move still computes the derived wave (diagnostics): want [$expected], got [$got]:
$FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^abi-wave lib2 c4 unrecorded$' \
            || fail "h: the placeholder member is still named record-less (unrecorded):
$FIXTURE_OUTPUT"
        [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = "lib2" ] \
            || fail "h: --leaf plans EXACTLY the named recipe — the wave is diagnostic (issue #4): $FIXTURE_OUTPUT"
        [[ "$FIXTURE_OUTPUT" != *'refuse abi-consumer-uncovered'* ]] \
            || fail "h: --leaf rendered a refusal for a member the operator did not name:
$FIXTURE_OUTPUT"

        # The control: the SAME state without `--leaf` grows the plan by
        # exactly the computed wave — that delta is what `--leaf` suppresses.
        run_engine "$ws" -B --dry-run lib2
        [ "$FIXTURE_RC" = 0 ] || fail "h: the non-leaf plan is rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        nonleaf=$(rr2_scalar order <<<"$FIXTURE_OUTPUT" | tr ' ' '\n' | tail -n +2 | sort | paste -sd' ' -)
        expected_flat=$(printf '%s\n' "$expected" | sort | paste -sd' ' -)
        [ "$nonleaf" = "$expected_flat" ] \
            || fail "h: without --leaf the wave joins the plan (issue #4 control): want [$expected_flat], got [$nonleaf]:
$FIXTURE_OUTPUT"
        echo "section h ok"
    )
fi


if want i; then
    # ─── 9. `-U --leaf`: exact archives, diagnostic wave (issue #4) ────────
    # `-U` names exact archives (§B.6), so it can say the same thing about
    # the ABI wave that `-S --leaf` says: the wave's `abi-wave` rows render,
    # no member becomes a candidate and no member refuses. Without `--leaf`
    # the same state still refuses a half-covered swap (§E.3) — that is the
    # control this section turns on.
    (
        set -euo pipefail
        ws="$fixture/i/ws"; state="$fixture/i/state"; db="$fixture/i/db"
        make_workspace "$ws" 1 auto low
        abi_ws "$ws" "$db" "$fixture/i/stage"
        export GSA_STATE_DIR="$state"
        add_package "$ws" lib "$gsa_meta_any" git
        add_package "$ws" app1 "$gsa_meta_any" git
        add_package "$ws" app2 "$gsa_meta_any" git
        set_topology_record "$ws" lib git "" ""
        set_topology_record "$ws" app1 git "lib" ""
        set_topology_record "$ws" app2 git "app1" ""

        stage="$fixture/i/stage-lib"
        stage_pkginfo "$stage" lib lib "1.0.0-1" 'provides = libx.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libx.so" libx.so.1
        make_archive "$ws/packages/lib/lib-1.0.0-1-any.pkg.tar.zst" "$stage"
        stage="$fixture/i/stage-app1"
        stage_pkginfo "$stage" app1 app1 "1.0.0-1" 'provides = libapp1.so=1-64'
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libapp1.so" libapp1.so.1 libx.so
        make_archive "$ws/packages/app1/app1-1.0.0-1-any.pkg.tar.zst" "$stage"
        stage="$fixture/i/stage-app2"
        stage_pkginfo "$stage" app2 app2 "1.0.0-1"
        mkdir -p "$stage/usr/lib"
        write_elf64 "$stage/usr/lib/libapp2.so" libapp2.so.2 libapp1.so
        make_archive "$ws/packages/app2/app2-1.0.0-1-any.pkg.tar.zst" "$stage"

        i_lib=$(db_entry "$db" lib "0:1.0.0-1" 'libx.so=1-64')
        i_app1=$(db_entry "$db" app1 "0:1.0.0-1" 'libapp1.so=1-64')
        i_app2=$(db_entry "$db" app2 "0:1.0.0-1")
        mkdir -p "$fixture/i/dbfiles/lib/usr/lib" "$fixture/i/dbfiles/app1/usr/lib" \
            "$fixture/i/dbfiles/app2/usr/lib"
        write_elf64 "$fixture/i/dbfiles/lib/usr/lib/libx.so" libx.so.1
        write_elf64 "$fixture/i/dbfiles/app1/usr/lib/libapp1.so" libapp1.so.1 libx.so
        write_elf64 "$fixture/i/dbfiles/app2/usr/lib/libapp2.so" libapp2.so.2 libapp1.so
        db_file "$i_lib" "$fixture/i/dbfiles/lib/usr/lib/libx.so"
        db_file "$i_app1" "$fixture/i/dbfiles/app1/usr/lib/libapp1.so"
        db_file "$i_app2" "$fixture/i/dbfiles/app2/usr/lib/libapp2.so"

        # Pass 1: everything lands and records its `:=` subscriptions.
        run_engine "$ws" -Uf --state-dir "$state" --config "$ws/pacman.conf" lib app1 app2
        [ "$FIXTURE_RC" = 0 ] || fail "i: pass 1 rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        # The move: zero provide drift, so only the record term fires.
        set_topology_record "$ws" lib git "" "abi-rev=1"

        # `--leaf` is accepted on -U (2026-11-18) and keeps the plan exact.
        run_engine "$ws" -U --dry-run --leaf --state-dir "$state" --config "$ws/pacman.conf" lib
        [ "$FIXTURE_RC" = 0 ] || fail "i: -U --leaf plan rc 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
        [ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = "lib" ] \
            || fail "i: -U --leaf plans exactly the named archive: $FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^abi-wave lib app1 recorded$' \
            || fail "i: the wave's diagnostic row still renders under --leaf:
$FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^abi-wave lib app2 closure$' \
            || fail "i: the wave closure row still renders under --leaf:
$FIXTURE_OUTPUT"
        [[ "$FIXTURE_OUTPUT" != *'refuse abi-consumer-uncovered'* ]] \
            || fail "i: -U --leaf refused a member the operator did not name:
$FIXTURE_OUTPUT"

        # A complete readable set still refuses if a matching sibling is corrupt.
        corrupt="$ws/packages/app1/app1-2.0.0-1-any.pkg.tar.zst"
        printf 'truncated fixture archive\n' >"$corrupt"
        run_engine "$ws" -U --dry-run --state-dir "$state" --config "$ws/pacman.conf" lib
        [ "$FIXTURE_RC" = 3 ] && [[ "$FIXTURE_OUTPUT" == *"abi-consumer-uncovered lib"* ]] \
            || fail "i: automatic wave accepted an unreadable consumer sibling: $FIXTURE_OUTPUT"
        [[ "$FIXTURE_OUTPUT" == *"$corrupt"* ]] \
            || fail "i: automatic wave did not name the unreadable archive: $FIXTURE_OUTPUT"
        run_engine "$ws" -U --dry-run --leaf --state-dir "$state" --config "$ws/pacman.conf" app1
        [ "$FIXTURE_RC" = 3 ] && [[ "$FIXTURE_OUTPUT" == *"$corrupt"* ]] \
            || fail "i: explicit selection accepted an unreadable sibling: $FIXTURE_OUTPUT"
        rm -- "$corrupt"

        # Control: WITHOUT --leaf the wave is a candidate set, and its
        # archives are gone — the half-covered swap refuses by name, rc 3.
        rm -f "$ws/packages/app1/"*.pkg.tar.zst "$ws/packages/app2/"*.pkg.tar.zst
        run_engine "$ws" -U --dry-run --state-dir "$state" --config "$ws/pacman.conf" lib
        [ "$FIXTURE_RC" = 3 ] || fail "i: a half-covered swap must refuse without --leaf (§E.3), got $FIXTURE_RC:
$FIXTURE_OUTPUT"
        vgrep "$FIXTURE_OUTPUT" -Eq '^app1 refuse abi-consumer-uncovered lib$' \
            || fail "i: the refusal is not named per member:
$FIXTURE_OUTPUT"
        echo "section i ok"
    )
fi

# The real /var/lib/gsa never moved under this fixture (§J.3).
varlib_after=$( (find /var/lib/gsa -printf '%p %s %T@\n' 2>/dev/null || true) | sort | md5sum)
[ "$varlib_before" = "$varlib_after" ] \
    || fail "the real /var/lib/gsa moved under a fixture run (§J.3: state lives behind an override)"
