#!/usr/bin/env bash
set -euo pipefail

# tests/completion.sh — shell completion is answered by the engine, not by a
# script that restates the grammar (contract §D.1).
#
# Two seams, one protocol:
#   `gsa --complete <words…>`      — candidates for the last word, which is the
#                                    partial token and may be empty;
#   `gsa --print-completion <sh>`  — the wrapper text for fish|bash|zsh, which
#                                    contains no grammar and calls the seam.
#
# What this fixture pins:
#   1. names come from the workspace on disk (a package the fixture created is
#      offered), never from a compiled list;
#   2. the `@` namespace offers the closed group roster plus a committed set;
#   3. a value position offers exactly what the engine will accept
#      (`--toolchain` → gcc, clang), with menu text on the wire;
#   4. a path position — after `--`, `-U <path>`, a path-valued flag — answers
#      `#mode files` so the shell completes a path;
#   5. the seam FAILS SOFT: an absent workspace and a corrupt topology both
#      answer nothing with rc 0. This is the one deliberate exception to the
#      unreadable-is-not-absent rule (rule 71): completion decides nothing, so
#      a broken store must not colour a prompt red;
#   6. the seam stays hidden (`--help` never names it) and the contract owns
#      it;
#   7. every emitted wrapper parses in its own shell, mentions the seam, and
#      carries no grammar of its own.
#
# Read-only and $TMPDIR-scoped like every battery member: the workspace is
# synthesized under $TMPDIR and nothing outside it is touched.

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-completion.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT

fail() {
    printf 'completion fixture: %s\n' "$1" >&2
    exit 1
}

# Completion runs as an unprivileged user in a real shell (the wrapper is the
# invoking user's), so the fixture never runs it through sudo.
complete_at() { # WORKSPACE WORD...
    local ws=$1
    shift
    run_engine_user "$ws" --complete "$@"
}

ws=$fixture/ws
make_workspace "$ws"
add_package "$ws" zlib-fixture
add_package "$ws" alpha-fixture
# A committed set: the `@` namespace's second half (config/sets/<name>).
mkdir -p "$ws/config/sets"
printf 'zlib-fixture\n' >"$ws/config/sets/deskworld"

# ─── 0. the first token grows from family to short cluster ───────────────────
(
    complete_at "$ws" -Q
    ((FIXTURE_RC == 0)) || fail "0: -Q completion exited $FIXTURE_RC"
    grep -q $'^-Qo\t.' <<<"$FIXTURE_OUTPUT" ||
        fail "0: -Q must offer -Qo with menu text: $FIXTURE_OUTPUT"
    for pair in '- -Q' '-S -Sf' '-S -Sc' '-B -Bc' '-U -Ua' '-U -Uf' \
        '-Sy -Syu' '-Syu -Syuf' '-Sf -Sfc' '-Mc -Mcc' '-Mcc -Mccc'; do
        read -r prefix candidate <<<"$pair"
        complete_at "$ws" "$prefix"
        grep -q "^$candidate"$'\t.' <<<"$FIXTURE_OUTPUT" ||
            fail "0: $prefix must offer $candidate with menu text: $FIXTURE_OUTPUT"
    done
    for prefix in -Qo -Sl -Mccc -Si -Z; do
        complete_at "$ws" "$prefix"
        [[ -z $FIXTURE_OUTPUT ]] || fail "0: $prefix offered an invalid extension: $FIXTURE_OUTPUT"
    done
    complete_at "$ws" -Q -
    grep -q '^--machine' <<<"$FIXTURE_OUTPUT" || fail "0: missing long options after a space"
    if grep -q '^-[^-]' <<<"$FIXTURE_OUTPUT"; then
        fail "0: short clusters must stay in the first token: $FIXTURE_OUTPUT"
    fi
    printf '0: short flags extend the family token\n'
)

# ─── 1. names come from the workspace ───────────────────────────────────────
(
    set -euo pipefail
    complete_at "$ws" -S ""
    ((FIXTURE_RC == 0)) || fail "1: --complete must exit 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *zlib-fixture* && $FIXTURE_OUTPUT == *alpha-fixture* ]] ||
        fail "1: the roster of the workspace is not offered: $FIXTURE_OUTPUT"
    # A prefix narrows, and the description field never leaks into the value.
    complete_at "$ws" -S "zlib"
    [[ $FIXTURE_OUTPUT == *zlib-fixture* && $FIXTURE_OUTPUT != *alpha-fixture* ]] ||
        fail "1: the prefix does not narrow the answer: $FIXTURE_OUTPUT"
    printf '1: completion reads the topology on disk\n'
)

# ─── 2. the @ namespace: the closed roster plus the committed set ───────────
(
    set -euo pipefail
    complete_at "$ws" -S "@"
    ((FIXTURE_RC == 0)) || fail "2: rc $FIXTURE_RC: $FIXTURE_OUTPUT"
    for group in git stable core misc app build-tools; do
        [[ $FIXTURE_OUTPUT == *"@$group"* ]] ||
            fail "2: the group roster drops @$group: $FIXTURE_OUTPUT"
    done
    [[ $FIXTURE_OUTPUT == *'@deskworld'* ]] ||
        fail "2: a committed config/sets/ name is invisible to completion: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'zlib-fixture'* ]] ||
        fail "2: the @ position offers the roster, not the ids: $FIXTURE_OUTPUT"
    printf '2: @ offers the roster and the committed sets\n'
)

# ─── 3. a value position offers what the engine accepts ─────────────────────
(
    set -euo pipefail
    complete_at "$ws" -B --toolchain ""
    ((FIXTURE_RC == 0)) || fail "3: rc $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $(grep -c . <<<"$FIXTURE_OUTPUT") == 2 ]] ||
        fail "3: --toolchain must offer exactly gcc and clang: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *gcc* && $FIXTURE_OUTPUT == *clang* ]] ||
        fail "3: --toolchain does not offer both families: $FIXTURE_OUTPUT"
    # Menu text is a second, TAB-separated field on the same line.
    grep -q $'\t' <<<"$FIXTURE_OUTPUT" ||
        fail "3: the candidates carry no menu text: $FIXTURE_OUTPUT"
    complete_at "$ws" -B --toolchain gc
    [[ $(grep -c . <<<"$FIXTURE_OUTPUT") == 1 && $FIXTURE_OUTPUT == *gcc* ]] ||
        fail "3: the value position ignores the prefix: $FIXTURE_OUTPUT"
    printf '3: --toolchain offers gcc and clang with menu text\n'
)

# ─── 4. a path position hands the work back to the shell ────────────────────
(
    set -euo pipefail
    for case in '-U -- x' '--state-dir /v' '--build-dir /v' '-U /var/cache/pkg/'; do
        # shellcheck disable=SC2086 # each case is a deliberate word list
        complete_at "$ws" $case
        ((FIXTURE_RC == 0)) || fail "4: '$case' exited $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ $FIXTURE_OUTPUT == '#mode files' ]] ||
            fail "4: '$case' must answer only '#mode files', got: $FIXTURE_OUTPUT"
    done
    printf '4: path positions answer #mode files\n'
)

# ─── 5. fail-soft: a broken store answers nothing, never an error ───────────
(
    set -euo pipefail
    mkdir -p "$fixture/empty"
    # Pin a missing local project so the production catalog cannot answer.
    printf 'project = %s\n' "$fixture/empty" >"$fixture/missing.conf"
    GSA_CONF="$fixture/missing.conf" complete_at "$fixture/empty" -S ""
    ((FIXTURE_RC == 0)) ||
        fail "5: no workspace must still exit 0 (fail-soft), got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ -z $FIXTURE_OUTPUT ]] ||
        fail "5: no workspace must answer nothing, got: $FIXTURE_OUTPUT"

    # A workspace whose topology is unreadable is the same answer: silent.
    broken=$fixture/broken
    make_workspace "$broken"
    printf 'not-a-record\n' >>"$broken/config/recipe-store.toml"
    complete_at "$broken" -S ""
    ((FIXTURE_RC == 0)) ||
        fail "5: a corrupt topology must still exit 0, got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ -z $FIXTURE_OUTPUT ]] ||
        fail "5: a corrupt topology must answer nothing, got: $FIXTURE_OUTPUT"
    printf '5: the seam is fail-soft (rc 0, silent)\n'
)

# ─── 5b. the documented surface: family mask, inline values, real vocabularies ──
(
    set -euo pipefail
    # A build knob is not suggested where the dispatcher would refuse it.
    complete_at "$ws" -Q --
    [[ $FIXTURE_OUTPUT != *'--toolchain'* ]] ||
        fail "5b: -Q is offered a build-run flag: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'--machine'* ]] ||
        fail "5b: -Q lost a flag it does document: $FIXTURE_OUTPUT"
    # `--toolchain=gc` is one token and must complete the whole token back.
    complete_at "$ws" -B --toolchain=gc
    [[ $FIXTURE_OUTPUT == *'--toolchain=gcc'* && $FIXTURE_OUTPUT != *clang* ]] ||
        fail "5b: the inline value form does not complete: $FIXTURE_OUTPUT"
    complete_at "$ws" -B --intensity ""
    expected_levels=$'low\nmedium\nhigh\nxhigh'
    [[ $(cut -f1 <<<"$FIXTURE_OUTPUT") == "$expected_levels" ]] ||
        fail "5b: unexpected --intensity roster: $FIXTURE_OUTPUT"
    printf '5b: the mask, the inline form and the real vocabularies hold\n'
)

# ─── 5c. the seam reads; it never creates state ─────────────────────────────
(
    set -euo pipefail
    absent=$fixture/never-created
    GSA_STATE_DIR="$absent" complete_at "$ws" -S ""
    ((FIXTURE_RC == 0)) || fail "5c: rc $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ ! -e $absent ]] ||
        fail "5c: completion created its state root ($absent) — §D.1 promises a read-only seam"
    printf '5c: completion creates no state\n'
)

completion_catalog_foreground() {
    python3 - "$(realpath "${GSA_TEST_GSA_BIN:-/usr/bin/gsa}")" "$fixture" <<'PYTHON'
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

engine, fixture = sys.argv[1:]
root = Path(fixture) / 'catalog'
root.mkdir()
os.chdir(root)
env = dict(os.environ, XDG_CACHE_HOME=str(root / 'cache'),
           GSA_CONF=str(root / 'gsa.conf'), PATH=str(root) + ':' + os.environ['PATH'])
url = 'https://example.invalid/completion.json'
Path('gsa.conf').write_text(f'recipe_manifest_url = {url}\n')
Path('pacman.conf').write_text(f'[options]\nDBPath = {root}/db\n')
local = Path('db/local/demo-3-1')
local.mkdir(parents=True)
(local / 'desc').write_text('%NAME%\ndemo\n\n%VERSION%\n3-1\n')
cache = root / 'cache/gsa/catalogs' / (hashlib.sha256(url.encode()).hexdigest() + '.json')
cache.parent.mkdir(parents=True)
entry = dict(id='demo', path='packages/demo', groups=['stable'], update_mode='stable',
             stock={}, bundle=dict(url='https://example.invalid/demo.tar.gz', sha256='1'*64),
             srcinfo=dict(base=dict(pkgbase=['demo'], pkgver=['1'], pkgrel=['1']),
                          outputs={'demo': {}, 'demo-extra': {}}))
good = json.dumps(dict(format=1, recipes=[entry], shared={'config/build-defaults.conf': ''}))
cache.write_text(good)
requests = Path('requests')
requests.touch()
Path('curl').write_text("""#!/bin/sh
printf 'request\n' >>requests
while [ ! -f release ]; do sleep .02; done
exit 22
""")
Path('curl').chmod(0o755)

def start(case_env=env):
    return subprocess.Popen([engine, '--complete', '-Qi', '--config',
                             str(root / 'pacman.conf'), 'demo'],
                            env=case_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

def answer(process, expected):
    stdout, stderr = process.communicate(timeout=2)
    assert process.returncode == 0 and not stderr and stdout.splitlines() == expected, (
        process.returncode, stdout, stderr, expected)

def wait_until(predicate, message):
    deadline = time.monotonic() + 3
    while not predicate():
        assert time.monotonic() < deadline, message
        time.sleep(.01)

both = ['demo\t3-1', 'demo-extra']
installed = ['demo\t3-1']
answer(start(), both)
assert not requests.read_text(), 'fresh cache fetched'
os.utime(cache, (1, 1))
try:
    processes = [start() for _ in range(6)]
    for process in processes:
        answer(process, both)
    wait_until(requests.read_text, 'refresh request never started')
    assert requests.read_text().splitlines() == ['request'], 'refresh was not single-flight'
finally:
    Path('release').touch()
    for process in processes:
        process.communicate(timeout=3)
# Observe the worker's retry marker before checking a post-failure burst.
wait_until(cache.with_suffix('.retry').exists, 'refresh did not record failure')
for _ in range(3):
    answer(start(), both)
assert requests.read_text().splitlines() == ['request'], 'failed refresh retried immediately'
assert cache.read_text() == good, 'failed refresh replaced a good cache'
for case in ['absent', 'invalid']:
    case_cache = root / case
    if case == 'invalid':
        invalid = case_cache / 'gsa/catalogs' / cache.name
        invalid.parent.mkdir(parents=True)
        invalid.write_text('invalid catalog')
    answer(start(dict(env, XDG_CACHE_HOME=str(case_cache))), installed)
    retry = case_cache / 'gsa/catalogs' / cache.with_suffix('.retry').name
    wait_until(retry.exists, f'{case} cache did not schedule a refresh')
PYTHON
    printf '5d: cached catalog completion and detached refresh\n'
}


# ─── 6. hidden from --help, owned by the contract ───────────────────────────
(
    set -euo pipefail
    run_engine_user "$ws" --help
    ((FIXTURE_RC == 0)) || fail "6: --help exited $FIXTURE_RC"
    [[ $FIXTURE_OUTPUT != *'--complete'* ]] ||
        fail "6: --help names a hidden seam: $FIXTURE_OUTPUT"
    for seam in '--complete' '--print-completion' '--seam-roster'; do
        grep -Fq -- "\`$seam" "$repo/docs/design/gsa-contract.md" ||
            fail "6: the contract does not own $seam (§D.1)"
    done
    # `--seam-roster` publishes TEXT_SEAMS, which gsa-pm's packaging battery
    # diffs against its own roster (ADR 0006). It must name the live seams and
    # must not name itself: a `--print-*` name would owe a shipped file.
    run_engine_user "$ws" --seam-roster
    ((FIXTURE_RC == 0)) || fail "6: --seam-roster exited $FIXTURE_RC"
    grep -qx -- '--print-conf' <<<"$FIXTURE_OUTPUT" ||
        fail "6: --seam-roster omits --print-conf: $FIXTURE_OUTPUT"
    grep -qx -- '--print-completion' <<<"$FIXTURE_OUTPUT" ||
        fail "6: --seam-roster omits --print-completion: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT != *'--seam-roster'* ]] ||
        fail "6: --seam-roster names itself (it would owe a shipped file)"
    grep -Fq -- '--seam-roster' "$repo/docs/design/gsa-contract.md" ||
        fail "6: the contract does not own --seam-roster (§D.1)"
    grep -Fq 'fail-soft' "$repo/docs/design/gsa-contract.md" ||
        fail "6: the contract does not state the fail-soft exception"
    printf '6: the seam is hidden but contractual\n'
)

# ─── 7. the wrappers are grammar-free and parse in their own shell ──────────
(
    set -euo pipefail
    declare -A body=()
    for shell in fish bash zsh; do
        run_engine_user "$ws" --print-completion "$shell"
        ((FIXTURE_RC == 0)) ||
            fail "7: --print-completion $shell exited $FIXTURE_RC: $FIXTURE_OUTPUT"
        [[ -n $FIXTURE_OUTPUT ]] || fail "7: $shell wrapper is empty"
        grep -Fq 'gsa --complete' <<<"$FIXTURE_OUTPUT" ||
            fail "7: the $shell wrapper does not call the seam: $FIXTURE_OUTPUT"
        for grammar in '--dry-run' '@core' '--toolchain'; do
            [[ $FIXTURE_OUTPUT != *"$grammar"* ]] ||
                fail "7: the $shell wrapper restates the grammar ('$grammar')"
        done
        body[$shell]=$FIXTURE_OUTPUT
        printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/wrapper.$shell"
    done

    # The shells' own parsers are the authority; a missing shell is a loud
    # SKIP, never a pass.
    if command -v fish >/dev/null 2>&1; then
        fish -n "$fixture/wrapper.fish" || fail "7: the fish wrapper does not parse"
        mkdir -p "$fixture/fish/nested-directory"
        touch "$fixture/fish/a space.pkg.tar.zst" \
            "$fixture/fish/Documents.pkg.tar.zst" "$fixture/fish/demo-local-file" \
            "$fixture/fish/nested-directory/inner.pkg.tar.zst"
        fish --no-config -c '
            cd "$argv[2]"
            set -gx HOME "$PWD"
            function gsa
                echo call >>calls
                switch $argv[2]
                    case -Qi
                        printf "demo\t3-1\n"
                    case -Qp
                        printf "#mode files\n"
                end
            end
            source "$argv[1]"
            complete -C "gsa -Qi de" >names
            complete -C "gsa -Qp a" >files
            complete -C "gsa -Qp \"a sp" >quoted-files
            complete -C "gsa -Qp ~/Doc" >tilde-files
            complete -C "gsa -Qp \$PWD/Doc" >variable-files
            complete -C "gsa -Qp Nest/In" >nested-files
            complete -C "gsa-fixture-native-files Nest/In" >native-files
            complete -C "gsa -Qx de" >empty
        ' "$fixture/wrapper.fish" "$fixture/fish"
        [[ $(cat "$fixture/fish/names") == $'demo\t3-1' ]] ||
            fail "7: fish lost the name or tab-separated version"
        [[ $(cat "$fixture/fish/files") == 'a space.pkg.tar.zst' ]] ||
            fail "7: fish did not complete a path with spaces"
        [[ $(cat "$fixture/fish/quoted-files") == 'a space.pkg.tar.zst' ]] ||
            fail "7: fish did not complete a quoted path with spaces"
        [[ $(cat "$fixture/fish/tilde-files") == '~/Documents.pkg.tar.zst' ]] ||
            fail "7: fish did not complete a tilde path"
        [[ $(cat "$fixture/fish/variable-files") == '$PWD/Documents.pkg.tar.zst' ]] ||
            fail "7: fish did not complete a path with a variable"
        [[ -s "$fixture/fish/native-files" ]] &&
            cmp -s "$fixture/fish/nested-files" "$fixture/fish/native-files" ||
            fail "7: fish did not match native completion through a partial directory"
        [[ -f "$fixture/fish/empty" && ! -s "$fixture/fish/empty" ]] ||
            fail "7: fish completed a path without file mode"
        [[ $(wc -l <"$fixture/fish/calls") == 7 ]] ||
            fail "7: fish invoked the engine more than once per request"
    else
        printf '7: SKIP fish -n (fish not installed)\n'
    fi
    bash -n "$fixture/wrapper.bash" || fail "7: the bash wrapper does not parse"
    bash --noprofile --norc -c '
        source "$1"
        gsa() { printf "demo\t3-1\n"; }
        COMP_WORDS=(gsa -Qi de)
        COMP_CWORD=2
        _gsa
        [[ ${COMPREPLY[*]} == demo ]]
    ' _ "$fixture/wrapper.bash" || fail "7: bash must insert the name alone"
    if command -v zsh >/dev/null 2>&1; then
        zsh -n "$fixture/wrapper.zsh" || fail "7: the zsh wrapper does not parse"
        zsh -f -c '
            words=(gsa -Qi qt)
            CURRENT=3
            gsa() { printf "qt6-base\t6.12-1\n" }
            compadd() { [[ ${(P)2} == "qt6-base (6.12-1)" && $4 == qt6-base ]] }
            source "$1"
        ' _ "$fixture/wrapper.zsh" || fail "7: zsh must display name and version but insert only name"
    else
        printf '7: SKIP zsh -n (zsh not installed)\n'
    fi

    # An unknown shell is a usage error naming the three it accepts.
    run_engine_user "$ws" --print-completion tcsh
    ((FIXTURE_RC == 2)) ||
        fail "7: an unknown shell must be rc 2, got $FIXTURE_RC: $FIXTURE_OUTPUT"
    [[ $FIXTURE_OUTPUT == *'fish|bash|zsh'* ]] ||
        fail "7: the refusal does not name the shells: $FIXTURE_OUTPUT"
    printf '7: three wrappers, no grammar, all parse\n'
)

completion_catalog_foreground

printf 'completion fixture: PASS\n'
