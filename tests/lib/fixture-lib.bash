#!/usr/bin/env bash
# tests/lib/fixture-lib.bash — fixture SYNTHESIS/INTERFACE helper. SOURCED, never
# executed as a fixture. Two conventions keep it out of the battery, and both are
# load-bearing (see tests/run-all.sh):
#   * the extension is .bash, not .sh — run-all.sh discovers fixtures with
#     `find . -name '*.sh'`, so this file can never be picked up as one;
#   * run-all.sh additionally excludes ./lib/* — defence in depth, so a future
#     tests/lib/anything.sh cannot become a phantom fixture either.
#
# Source it from a fixture (works both under `bash tests/<fixture>` via
# run-all.sh and under direct invocation, because the repo root is resolved
# from THIS file's BASH_SOURCE, not from run-all's exported root/work):
#
#   source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
#
# SCOPE: synthesis and interface only. This file knows how to build the
# workspace skeleton every scheduler/install/cleanup fixture needs and how to
# write the trivial byte-identical stubs. Everything ORACLE-shaped stays
# inline in the fixture that gives it meaning: dashboard's TERM-immune ticking
# makepkg, sudo-keepalive's fake date and sudo modes, signal-abort-lock's
# signal loggers and flock/pgrep shims, scheduler-intensity's job-flag print
# and durations, scheduler-core-solo's interval recorder, abi-batch's
# marker-flipping pacman, install-archive-guard's -Qp/-Qi pacman oracle,
# pgo-payload-guard's staged archives. Assertions, fail() prefixes and the
# `( subshell )` section structure of multi-subject fixtures also stay inline.
#
# ─── Stub-variable vocabulary (fixture-side only; the builder must NOT change) ─
# Every knob a stub script reads is named GSA_FAKE_*. The builder's own
# inputs (the §B.8 roster: GSA_STATE_DIR, GSA_LANES, GSA_JOBS, GSA_INTENSITY,
# GSA_CPU_THREADS, GSA_MEMORY_GIB, GSA_TARGET_CPU, GSA_VCS_SKIP_TOLERANCE)
# and its output GSA_BUILD_JOBS keep their names and are NOT part of this
# vocabulary. ONE table owns the vocabulary since the Phase 5 cutover:
# tests/lib/rr-v2.bash's declared knob set (`rr2_stub_knob` / `rr2_stub_knobs`
# print it) — one fact, one home; a new knob is declared in the change that
# introduces it (docs/design/gsa-contract.md §D.2).

# Direct fixtures also keep synthetic measurements out of the user's history.
export GSA_BUILD_HISTORY=off

# Repo root from this file's own location: tests/lib/fixture-lib.bash → repo.
_gsa_lib_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
gsa_repo_root=$(cd "$_gsa_lib_dir/../.." && pwd)

# ─── The recipe tree: an operator input since the split ──────────────────────
# The recipe half of the project lives in its own repository (contract §B.8
# `GSA_RECIPE_CHECKOUT`), so a fixture section that reads the committed
# `config/` + `packages/` takes that path from the operator. `$gsa_repo_root`
# is only a fallback while both halves still coexist — never an assumption.

# gsa_recipe_root — print the recipe checkout, or nothing when there is none.
# `GSA_RECIPE_CHECKOUT` wins whenever it holds a non-blank value (a blank or
# whitespace-only value is unset — the shared `GSA_*` path-input rule), else
# this repository's own tree while both halves still coexist. Always exits 0:
# fixtures assign with `root=$(gsa_recipe_root)` under `set -e`, so an
# unresolved tree must be require_recipe_tree's decision, not a failed command
# substitution.
gsa_recipe_root() {
    local value=${GSA_RECIPE_CHECKOUT:-}
    if [[ -n ${value//[[:space:]]/} ]]; then
        printf '%s\n' "$value"
    elif [[ -f $gsa_repo_root/config/recipe-store.toml ]]; then
        printf '%s\n' "$gsa_repo_root"
    fi
    return 0
}

# require_recipe_tree FIXTURE — SKIP the fixture (rc 0, one stdout line) when
# no recipe tree resolves. run-all.sh counts rc 0 as a pass, so the line is the
# only trace that the real-tree sections never ran: never a silent pass.
require_recipe_tree() {
    local root
    root=$(gsa_recipe_root)
    if [[ -n $root ]]; then
        return 0
    fi
    printf '%s: skipped — GSA_RECIPE_CHECKOUT is unset and no recipe tree is present at %s\n' \
        "$1" "$gsa_repo_root"
    exit 0
}

# The pkgver/pkgrel/arch triple most synthetic PKGBUILDs carry, for add_package's
# extra-pkglines. The trivial stubs' archive names assume exactly this shape
# ($id-1.0.0-1-any); a fixture whose stubs assume something else passes its own
# lines instead.
gsa_meta_any=$'pkgver=1.0.0\npkgrel=1\narch=(any)'

# make_install_conf PATH — the synthetic pacman.conf an INSTALL-path fixture
# passes to the builder as `_IGNOREPKG_CONF=<path>`. The dynamic IgnorePkg
# registration (2026-10-05) rewrites the target's [options] closure before
# pacman -U runs; without this seam the target is the HOST's /etc/pacman.conf,
# which no fixture may ever write. Point it at a per-FIXTURE (in practice
# per-run, since a fixture may stage several cases) file: the battery runs
# fixtures in parallel and registration is a read-modify-write with a dated
# pre-image backup, so one shared target would race and refuse on the backup.
# The file needs a real [options] section or the registration refuses — a
# fixture whose install must SUCCEED wants this skeleton, not a hand-rolled one.
make_install_conf() {
    cat >"$1" <<'EOF'
# synthetic pacman.conf — this fixture's dynamic IgnorePkg registration target
# (_IGNOREPKG_CONF), never the host's /etc/pacman.conf
[options]
HoldPkg = pacman glibc
EOF
}

# make_workspace DIR [lanes [jobs [intensity]]]
# Minimal but fully valid workspace skeleton: the loader validates every
# topology record and a full topological sort on EVERY invocation (--list,
# --audit, --help), so a fixture workspace must be complete or every run fails
# in the loader. Creates config/build-defaults.conf (lanes/jobs/intensity
# parameterised; the memory numbers are the fixtures' shared constants), an
# empty flat recipe store and an empty config/abi-exclusions.conf (a valid
# empty ABI-guard exception registry; the loader tolerates its ABSENCE but a
# fixture that wants to EXERCISE the registry writes entries here), plus
# packages/ and bin/ for the fixture to fill.
# Fixture-specific records and anything after that belong to the fixture.
#
# The workspace also gets its OWN dynamic IgnorePkg registration target
# ($_IGNOREPKG_CONF, exported — see make_install_conf) since 2026-10-09:
# registration runs at archive-ACCEPTANCE time for every built package, not
# only on installs, so a build-only fixture without this seam would escalate
# through the host's passwordless sudo and mutate the real /etc/pacman.conf —
# measured, not hypothetical (the scheduler-core-solo incident that same day).
# A fixture with several workspaces gets the LAST one exported; runs that
# must target a specific conf pass _IGNOREPKG_CONF in their own run env
# (env(1) applies assignments left to right, so the per-run value wins).
make_workspace() {
    local dir=$1 lanes=${2:-auto} jobs=${3:-auto} intensity=${4:-xhigh}
    mkdir -p "$dir/config" "$dir/packages" "$dir/bin"
    # No engine is installed: since the Phase 5 cutover the engine of record
    # is the native `gsa`, which locates the workspace from its working
    # directory (docs/design/gsa-contract.md §B.8) — a synthetic workspace needs
    # only config/ + packages/. A fixture's fish-only deviation section
    # installs the FROZEN ORACLE explicitly with install_fish_oracle below.
    make_install_conf "$dir/pacman.conf"
    export _IGNOREPKG_CONF="$dir/pacman.conf"
    cat >"$dir/config/build-defaults.conf" <<EOF
lanes=$lanes
jobs=$jobs
intensity=$intensity
memory_per_job_gib=3
core_memory_per_job_gib=4
reserved_memory_gib=2
EOF
    printf 'version = 1\n' >"$dir/config/recipe-store.toml"
    cat >"$dir/config/abi-exclusions.conf" <<'EOF'
# ABI-guard exception registry: id|reason|review-by (format doc in
# config/abi-exclusions.conf of the real repo; empty registry here)
EOF
    # Engine configuration beside the workspace (§B.11): an empty gsa.conf and
    # no compiler bodies, so the engine uses its built-in defaults and the
    # HOST's /etc/gsa never decides a fixture's flags.
    mkdir -p "$dir/../.rr2-conf"
    : >"$dir/../.rr2-conf/gsa.conf"
}

# install_fish_oracle DIR — install the FROZEN fish oracle beside a scratch
# workspace for a fish-only deviation section (docs/gsa-fixture-migration.md;
# the deviations are named in each fixture's header). The oracle under
# tests/assets/ is a frozen REFERENCE (the retired engine, kept byte-identical
# for differential comparison), never an engine of record. It resolves its
# workspace from its own location (build-all.fish SCRIPT_DIR/config), so a
# section runs it from a COPY beside the workspace it exercises — the copy
# source is always tests/assets/, explicitly, so the retired root
# build-all.fish (the migration shim) can never be picked up by accident.
install_fish_oracle() {
    touch "$1/config/topology.conf"
    cp "$gsa_repo_root/tests/assets/build-all.fish" "$1/build-all.fish"
    mkdir -p "$1/lib"
    cp "$gsa_repo_root/tests/assets/lib/sources.fish" "$gsa_repo_root/tests/assets/lib/audit.fish" "$1/lib/"
}

# add_package DIR ID [extra-pkglines [group]]
# One synthetic package: a one-line PKGBUILD (`pkgname=ID`) — the shape most
# stub-driven fixtures need — plus its topology record (default group: git).
# extra-pkglines are appended to the PKGBUILD verbatim, so a fixture reproduces
# whatever metadata its own stubs key on (pkgver/pkgrel/arch for archive names,
# build() bodies, ...) without the helper guessing. A package in several groups
# or with edges/tags: rewrite the record with set_topology_record (appending
# group lists no longer exists — one record, one row).
add_package() {
    local dir=$1 id=$2 extra=${3:-} group=${4:-git}
    mkdir -p "$dir/packages/$id"
    {
        printf 'pkgname=%s\n' "$id"
        if [[ -n $extra ]]; then
            printf '%s\n' "$extra"
        fi
    } >"$dir/packages/$id/PKGBUILD"
    set_topology_record "$dir" "$id" "$group"
}

# Synthetic declarations use comma lists for groups, dependencies and tags.
set_topology_record() {
    local dir=$1 id=$2 groups=$3 edges=${4:-} tags=${5:-}
    local path=${6:-packages/$id}
    local recipe=$dir/$path
    # Only the frozen fish oracle consumes central records.
    if [[ -f $dir/build-all.fish ]]; then
        local file=$dir/config/topology.conf
        awk -v id="$id" 'index($0,id "|") != 1' "$file" >"$file.tmp"
        printf '%s|%s|%s|%s%s\n' "$id" "$path" "$groups" "$edges" "${tags:+|$tags}" >>"$file.tmp"
        mv "$file.tmp" "$file"
    fi
    mkdir -p "$recipe"
    {
        printf 'id = "%s"\n' "$id"
        if [[ -z $groups ]]; then
            echo 'groups = []'
        else
            printf 'groups = ["%s"]\n' "${groups//,/\",\"}"
        fi
        if [[ -n $edges ]]; then printf 'depends = ["%s"]\n' "${edges//,/\",\"}"; fi
        if [[ -n $tags ]]; then printf 'tags = ["%s"]\n' "${tags//,/\",\"}"; fi
    } >"$recipe/gsa.toml"
    if [[ ! -e $recipe/.SRCINFO ]]; then
        # Read only literal assignments generated by these synthetic fixtures.
        # No PKGBUILD is evaluated.
        local line key values value version=1 release=1
        local -a items
        {
            printf 'pkgbase = %s\n' "$id"
            if [[ -f $recipe/PKGBUILD ]]; then
                while IFS= read -r line; do
                    case $line in
                    pkgver=*) version=${line#*=} ;;
                    pkgrel=*) release=${line#*=} ;;
                    source=\(*\)|sha256sums=\(*\)|validpgpkeys=\(*\)|depends=\(*\)|provides=\(*\))
                        key=${line%%=*}
                        values=${line#*(}
                        values=${values%)}
                        values=${values//\'/}
                        values=${values//\"/}
                        read -ra items <<<"$values"
                        for value in "${items[@]}"; do
                            printf '%s = %s\n' "$key" "$value"
                        done
                        ;;
                    esac
                done <"$recipe/PKGBUILD"
            fi
            printf 'pkgver = %s\npkgrel = %s\narch = any\npkgname = %s\n' "$version" "$release" "$id"
        } >"$recipe/.SRCINFO"
    fi
}

# stub_sudo DIR — the sudo passthrough stub: strips the builder's
# non-interactive flags (-n/-v/--) and execs the rest, so
# `sudo -n pacman -U ...` reaches the fixture's pacman stub. --preserve-env is
# stripped too: some hosts wrap `sudo` in a fish function that re-execs it as
# `command sudo --preserve-env ...`, and real sudo accepts that flag — a stub
# that chokes on it makes every -i fixture fail in the preflight probe.
stub_sudo() {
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

# stub_pacman DIR — the pacman log stub: appends every argv to
# $GSA_FAKE_PACMAN_LOG and exits 0. Oracle-shaped pacman stubs (-Qp/-Qi
# answers, -Si repo data, marker flipping) stay inline in their fixtures.
stub_pacman() {
    cat >"$1/bin/pacman" <<'EOF'
#!/usr/bin/env bash
set -u
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
exit 0
EOF
    chmod +x "$1/bin/pacman"
}

# stub_makepkg DIR — the trivial makepkg stub: fails the package named by
# $GSA_FAKE_FAIL_PACKAGE, otherwise touches a 1.0.0-1-any archive and echoes
# its startdir. The archive name assumes add_package extras of
# pkgver=1.0.0 / pkgrel=1 / arch=(any); a stub that stamps, times, sleeps or
# signals is an oracle and stays inline in its fixture.
stub_makepkg() {
    cat >"$1/bin/makepkg" <<'EOF'
#!/usr/bin/env bash
set -eu
id=$(basename "$PWD")
[[ "${GSA_FAKE_FAIL_PACKAGE:-}" == "$id" ]] && exit 1
: >"$PWD/$id-1.0.0-1-any.pkg.tar.zst"
printf 'fake makepkg %s\n' "$PWD"
exit 0
EOF
    chmod +x "$1/bin/makepkg"
}

# fixture_installed DIR ID… — fabricate a pacman local DB holding ID… and
# point the engine's installed-world read at it: a `pacman-conf` DBPath stub
# under DIR/bin (the caller puts DIR/bin on PATH), one
# `db/local/<id>-1-1/{desc,files}` entry per id, and `GSA_FAKE_DB_PATH`
# exported so a fixture can re-point the stub. §C.3's consumer expansion is
# intersected with this world (contract amendment 2026-11-20), so a fixture
# that pins expansion must install the members it expects.
fixture_installed() {
    local dir=$1
    shift
    mkdir -p "$dir/bin" "$dir/db/local"
    cat >"$dir/bin/pacman-conf" <<'EOF'
#!/usr/bin/env bash
set -u
if [ "${1:-}" = DBPath ]; then
    printf '%s\n' "${GSA_FAKE_DB_PATH:?}"
    exit 0
fi
exit 1
EOF
    chmod +x "$dir/bin/pacman-conf"
    export GSA_FAKE_DB_PATH="$dir/db"
    local id entry
    for id in "$@"; do
        entry="$dir/db/local/$id-1-1"
        mkdir -p "$entry"
        {
            printf '%%NAME%%\n%s\n\n' "$id"
            printf '%%VERSION%%\n1-1\n\n'
            printf '%%BASE%%\n%s\n' "$id"
        } >"$entry/desc"
        printf '%%FILES%%\n' >"$entry/files"
    done
}

# Bind synthetic receipts to the fixture DB entries. Never infer ownership
# for stock-only fixtures, which use fixture_installed alone.
fixture_owners() {
    local state=${1:?scratch state required}
    [[ -n ${GSA_FAKE_DB_PATH:-} && -d $GSA_FAKE_DB_PATH/local ]] || return 1
    [[ $state == "$fixture/"* && $state != *"/../"* ]] || return 1
    rm -f "$state/ownership.json"
    python3 - "$GSA_FAKE_DB_PATH" "$state" <<'PYTHON'
import json
import sys
from pathlib import Path

db, state = map(Path, sys.argv[1:])
owners = {}
for entry in (db / "local").iterdir():
    name = entry.name.removesuffix("-1-1")
    st = entry.stat()
    owners[name] = dict(recipe=name, version="0:1-1", run_id="fixture",
                        archive_sha256="0" * 64, identity=dict(
                            device=st.st_dev, inode=st.st_ino,
                            modified_seconds=st.st_mtime_ns // 10**9,
                            modified_nanoseconds=st.st_mtime_ns % 10**9))
state.mkdir(exist_ok=True)
snapshot = {"owners": owners, "graph": {}}
(state / "ownership.json").write_text(json.dumps(
    {"format": 1, "targets": {str(db.resolve()): snapshot}}))
PYTHON
    /usr/bin/sudo -n chown 0:0 "$state/ownership.json"
}

# stub_sleep DIR — the capped-sleep stub. The builder's own long waits are
# pure latency no fixture asserts on — the VCS transport-retry backoffs in
# lib/sources.fish (2 s/5 s/10 s), the dispatcher's 0.5 s poll cycle, the
# bounded db.lck poll — and at fixture scale they dwarf the work under test
# (skip-upstream burned ~45 s of its ~135 s in retry backoffs alone; a stub
# package dispatch costs one 0.5 s poll cycle). A `sleep` stub on PATH
# re-runs /usr/bin/sleep with every numeric operand >= 0.4 s replaced by
# 0.05 s; SHORTER operands pass through unchanged, so fixture-side polling
# (0.05-0.3 s loops and their iteration budgets) keeps its exact cadence.
# Only install it where no long sleep is a lease or a measured duration: the
# `sleep 60 60<"$lock"` lock-holder of signal-abort-lock/local-db-repair,
# run-record's `sleep 3` mid-build stall and scheduler-core-solo's duration
# table all need real time and must never see this stub.
stub_sleep() {
    cat >"$1/bin/sleep" <<'EOF'
#!/usr/bin/env bash
set -u
args=()
for a in "$@"; do
    ip=${a%%.*}
    fp=0
    [[ $a == *.* ]] && fp=${a#*.}
    fp=${fp:0:1}
    if [[ $ip =~ ^[0-9]+$ && $fp =~ ^[0-9]$ ]] && ((ip >= 1 || (ip == 0 && fp >= 4))); then
        a=0.05
    fi
    args+=("$a")
done
exec /usr/bin/sleep "${args[@]}"
EOF
    chmod +x "$1/bin/sleep"
}

# run_builder CMD [ARG...] — the capture helper. Runs the command with combined
# stdout+stderr captured in FIXTURE_OUTPUT and its exit status in FIXTURE_RC.
# ALWAYS returns 0 (a failing builder is the fixture's data, not a reason to
# trip the fixture's own `set -e`) — assert on FIXTURE_RC explicitly. A fixture
# that wants `if run_builder ...` status semantics wraps this in a local
# one-liner that returns $FIXTURE_RC.
run_builder() {
    local had_errexit=0
    [[ $- == *e* ]] && had_errexit=1
    set +e
    FIXTURE_OUTPUT=$("$@" 2>&1)
    FIXTURE_RC=$?
    ((had_errexit)) && set -e
    return 0
}

# makepkg_printsrcinfo DIR — `makepkg --printsrcinfo` with GIT_CONFIG_COUNT=0:
# agent shells inject git config (safe.bareRepository=explicit) that breaks
# makepkg VCS operations, so every printsrcinfo call carries that override.
# stdout/stderr pass through; the caller redirects and checks the status.
makepkg_printsrcinfo() {
    GIT_CONFIG_COUNT=0 makepkg --printsrcinfo --dir "$1"
}

# ─── Run-record parsing — the machine-block interface ────────────────────────
# print_run_record emits one bounded block at the end of every started run:
#
#   --- run record begin ---
#   format: 1
#   selection-source: groups=… packages=… ranges=…
#   order: p1 p2 p3
#   lanes: N
#   normal-jobs: N
#   core-jobs: N
#   intensity: LEVEL
#   outcome: success|failed|interrupted
#   rc: N
#   pkg status rc dur reason      ← one row per package, topological order
#   --- run record end ---
#
# These helpers parse that block out of a captured builder run (the combined
# stdout+stderr run_builder produces, or a fixture's own capture file). All
# of them read stdin, so both `<<<"$output"` and `<"$dir/out.txt"` work;
# trailing CR is stripped first, so PTY captures parse like pipe output. Each
# helper fails loudly when the block is missing or duplicated instead of
# letting a fixture fall back to asserting on prose outside it. Everything
# derived stays in the fixture: these four parse, they do not interpret.

# rr_extract — the block BODY (between the two markers, exclusive). Fails
# unless exactly one block is present.
rr_extract() {
    awk '
        { sub(/\r$/, "") }
        /^--- run record begin ---$/ { blocks++; inb = 1; next }
        /^--- run record end ---$/ { inb = 0; next }
        inb { print }
        END {
            if (blocks != 1) {
                printf("rr_extract: expected exactly one run-record block, saw %d\n", blocks) > "/dev/stderr"
                exit 1
            }
        }
    '
}

# rr_scalar KEY — the value of one `key: value` plan scalar (format,
# selection-source, order, lanes, normal-jobs, core-jobs, intensity, outcome,
# rc). Fails when the key is absent.
rr_scalar() {
    rr_extract | awk -v key="$1" '
        index($0, key ": ") == 1 && !found {
            print substr($0, length(key) + 3)
            found = 1
        }
        END {
            if (!found) {
                printf("rr_scalar: no %s scalar in the run record\n", key) > "/dev/stderr"
                exit 1
            }
        }
    '
}

# rr_rows — the package rows only (`pkg status rc dur reason`, one per line,
# topological order). Anything non-empty that is not a `key: value` scalar is
# a row, so a malformed row stays visible to the fixture's grammar check
# instead of being filtered away here.
rr_rows() {
    rr_extract | awk 'NF > 0 && $0 !~ /^[a-z0-9-]+: / { print }'
}

# rr_row PKG [status|rc|dur|reason] — one package's row, or one of its
# fields (field names mirror the builder's own run_record_field). The reason
# is the remainder of the line. Fails when the package has no row.
rr_row() {
    rr_rows | awk -v pkg="$1" -v field="${2:-}" '
        $1 == pkg && !found {
            found = 1
            if (field == "") { print; next }
            if (field == "status") { print $2; next }
            if (field == "rc") { print $3; next }
            if (field == "dur") { print $4; next }
            if (field == "reason") {
                for (i = 5; i <= NF; i++) printf("%s%s", (i > 5 ? " " : ""), $i)
                print ""
                next
            }
            bad = 1
        }
        END {
            if (!found) {
                printf("rr_row: package %s has no run-record row\n", pkg) > "/dev/stderr"
                exit 1
            }
            if (bad) {
                printf("rr_row: unknown field %s (want status|rc|dur|reason)\n", field) > "/dev/stderr"
                exit 1
            }
        }
    '
}

# rr_remaining — the resume set: every row whose status is not `succeeded`,
# in row (= topological) order. This is exactly what the builder's
# continuation suggestion lists — a failed package must rebuild BEFORE its
# dependents, so it stays in (2026-09-26).
rr_remaining() {
    rr_rows | awk '$2 != "succeeded" { print $1 }'
}

# Inspect the actual worker inputs after preparation, including refusals.
# Copy only the disposable run tree handed to the build user's cleanup.
capture_recipe_stage() {
    cat >"$1/bin/rm" <<'STUB'
#!/usr/bin/env bash
set -eu
if [[ $# == 3 && $1 == -rf && $2 == -- && $3 == */recipes/run-* && -d $3/packages ]]; then
    dest=$(dirname "$0")/../prepared
    cp -aT -- "$3/packages" "$dest"
fi
exec /usr/bin/rm "$@"
STUB
    chmod +x "$1/bin/rm"
}
