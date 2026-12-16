#!/usr/bin/env bash
set -euo pipefail

# tests/workspace-hint.sh — an engine checkout is not a recipe workspace.
#
# The recipe half lives in its own repository (contract §B.8), so this
# repository has no `config/recipe-store.toml` and must never look like a
# workspace. Every command that needs one has to fail with the SAME remedy:
# `WORKSPACE_HINT` (`gsa-model`), a single string with two rungs — set
# `project`, or run inside the recipe repository. The retired
# cwd-only advice taught a workflow the store replaced, and a second copy of the
# sentence drifts from the first, so both the CLI's discovery error and the
# hidden `--fetch-job` child error must render that one constant.
#
# Two cases, one $TMPDIR tree:
#   a. no store, no `project`  → rc 2, the hint names both remedies, and
#      the message names the missing file (`config/recipe-store.toml`);
#   b. `project` in gsa.conf   → `-Qt` resolves the synthetic workspace and
#      lists its records, proving the hint's first rung is real advice;
#   plus the `--fetch-job` child, which owns its own preamble but not its own
#   remedy.
#
# Read-only and $TMPDIR-scoped like every battery member: `-Qt` and the fetch
# child are query paths, and the synthetic workspace is built under $TMPDIR.
# The engine is $GSA_TEST_GSA_BIN when set, else the installed one.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-workspace-hint.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT

fail() {
    printf 'workspace-hint fixture: %s\n' "$1" >&2
    exit 1
}

# The remedies, spelled once here as the fixture's INDEPENDENT half: the
# fixture must fail if the engine rewords the hint, because a rewording is a
# behaviour change nobody asked for.
hint_project='set `project` in gsa.conf'
hint_inside='run inside the recipe repository'
hint_store='fetch the store with `sudo gsa -Sy`'

mkdir -p "$fixture/empty"
: >"$fixture/empty.conf"

# ─── a. no store, no project: the shared hint, with all two rungs ─────────
(
    set -euo pipefail
    printf 'project = %s\n' "$fixture/empty" >"$fixture/missing.conf"
    GSA_CONF="$fixture/missing.conf" run_engine "$fixture/empty" -Qt
    ((FIXTURE_RC == 2)) ||
        fail "a: a directory with no workspace must be a usage error (rc 2, §G.1), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *"$hint_store"* ]] || fail "obsolete sync advice: $FIXTURE_OUTPUT"
    for clause in "$hint_project" "$hint_inside"; do
        [[ $FIXTURE_OUTPUT == *"$clause"* ]] ||
            fail "a: the hint drops '$clause': $FIXTURE_OUTPUT"
    done
    [[ $FIXTURE_OUTPUT == *'config/recipe-store.toml'* ]] ||
        fail "a: the error never names the file it looked for: $FIXTURE_OUTPUT"
    printf 'a: the shared workspace hint names both remedies\n'
)

# ─── b. `project` resolves a real tree: the hint's first rung is advice ─────
(
    set -euo pipefail
    make_workspace "$fixture/ws"
    add_package "$fixture/ws" hint-pkg
    printf 'project = %s\n' "$fixture/ws" >"$fixture/with-project.conf"

    GSA_CONF="$fixture/with-project.conf" GSA_STATE_DIR="$fixture/state" \
        run_engine "$fixture/empty" -Qt
    ((FIXTURE_RC == 0)) ||
        fail "b: a configured project must resolve (rc 0), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    grep -Fq 'hint-pkg|' <<<"$FIXTURE_OUTPUT" ||
        fail "b: the topology channel does not list the configured workspace: $FIXTURE_OUTPUT"
    printf 'b: a configured project resolves the workspace\n'
)

# ─── c. a BROKEN gsa.conf names its own error, never a missing topolog ─────
# A typo'd key used to be answered with "cannot find a recipe workspace
# (missing config/recipe-store.toml)": the parse error was discarded by the
# discovery seam and the reader chased a file that was never the problem
# (blind review, 2026-11-11).
(
    set -euo pipefail
    printf 'projekt = %s\n' "$fixture/ws" >"$fixture/typo.conf"
    GSA_CONF="$fixture/typo.conf" GSA_STATE_DIR="$fixture/state" \
    run_engine "$fixture/empty" -Qt
    ((FIXTURE_RC == 2)) ||
        fail "c: a malformed gsa.conf must be a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'unknown gsa.conf key'* && $FIXTURE_OUTPUT == *projekt* ]] ||
        fail "c: the real config error is discarded: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'missing config/recipe-store.toml'* ]] ||
        fail "c: the workspace prose still masks the config error: $FIXTURE_OUTPUT"
    printf 'c: a malformed gsa.conf reports its own error\n'
)

# ─── d. an explicitly named GSA_CONF must exist ────────────────────────────
# `GSA_CONF` "replaces the auto-read layers with exactly one file", so a
# misspelt path is an operator error — not an empty layer that silently ran
# against the built-in directories (blind review, 2026-11-11).
(
    set -euo pipefail
    GSA_CONF="$fixture/nope.conf" GSA_STATE_DIR="$fixture/state" \
    run_engine "$fixture/empty" -Qt
    ((FIXTURE_RC == 2)) ||
        fail "d: a missing GSA_CONF must be a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *"cannot read $fixture/nope.conf"* ]] ||
        fail "d: the missing file is not named: $FIXTURE_OUTPUT"
    printf 'd: an explicitly named GSA_CONF must exist\n'
)

# ─── e. a first mutating run asks the privilege gate, not the OS ───────────
# Reaching the store means CREATING the state root, and on a fresh host that
# is the first privileged act. An unprivileged `-S` used to die there with
# `cannot create /var/lib/gsa: Permission denied` (rc 2) before the gate could
# say "rerun as sudo" — the exact first command a new host runs (blind
# review, 2026-11-11). A read verb must still answer with the workspace hint
# and create nothing.
(
    set -euo pipefail
    ((EUID != 0)) || { printf 'e: skipped (a root battery run has no unprivileged case)\n'; exit 0; }
    locked="$fixture/locked"
    mkdir -p "$locked"
    chmod 0555 "$locked"
    GSA_CONF="$fixture/empty.conf" GSA_STATE_DIR="$locked/state" \
        run_engine_user "$fixture/empty" -S @core
    ((FIXTURE_RC == 3)) ||
        fail "e: an unprivileged first run must refuse with rc 3 (§B.10), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'you cannot perform this operation unless you are root'* ]] ||
        fail "e: the refusal wording is missing: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'cannot create'* ]] ||
        fail "e: a raw OS error answered before the gate: $FIXTURE_OUTPUT"

    GSA_CONF="$fixture/missing.conf" GSA_STATE_DIR="$locked/state" \
        run_engine_user "$fixture/empty" -Sl
    ((FIXTURE_RC == 2)) ||
        fail "e: a read verb with no store must stay a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *"$hint_inside"* ]] ||
        fail "e: the read verb lost the shared hint: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'cannot create'* ]] ||
        fail "e: a read verb tried to create the state root: $FIXTURE_OUTPUT"
    printf 'e: a first mutating run asks the privilege gate, not the OS\n'
)

# ─── the fetch child: its own preamble, the shared remedy ──────────────────
(
    set -euo pipefail
    GSA_CONF="$fixture/empty.conf" GSA_STATE_DIR="$fixture/state" \
        run_engine "$fixture/empty" --fetch-job hint-pkg "$fixture/verdict"
    ((FIXTURE_RC == 2)) ||
        fail "fetch-job: no workspace must be a usage error (rc 2), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'cannot find config/recipe-store.toml'* ]] ||
        fail "fetch-job: the child lost its own preamble: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *"$hint_project"* && $FIXTURE_OUTPUT == *"$hint_inside"* ]] ||
        fail "fetch-job: the child carries its own copy of the remedy instead of WORKSPACE_HINT: $FIXTURE_OUTPUT"
    printf 'fetch-job: one remedy string, two call sites\n'
)

printf 'workspace-hint fixture: PASS (shared hint, project resolution, fetch child)\n'
