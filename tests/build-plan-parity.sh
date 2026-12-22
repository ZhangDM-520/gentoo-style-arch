#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.bash"
source "$(dirname "${BASH_SOURCE[0]}")/lib/rr-v2.bash"

fixture=$(mktemp -d "${TMPDIR:-/tmp}/gsa-build-plan.XXXXXX")
trap '/usr/bin/sudo -n rm -rf -- "$fixture" 2>/dev/null || rm -rf -- "$fixture"' EXIT
ws="$fixture/workspace"
make_workspace "$ws"
add_package "$ws" provider "$gsa_meta_any"
add_package "$ws" consumer "$gsa_meta_any"
set_topology_record "$ws" consumer git provider
stub_sudo "$ws"
stub_pacman "$ws"
export PATH="$ws/bin:$PATH"
export GSA_FAKE_PACMAN_LOG="$fixture/pacman.log"
mkdir -p "$fixture/db/local"
printf '[options]\nDBPath = %s\nCacheDir = %s\n' "$fixture/db" "$fixture/cache" >"$ws/pacman.conf"
cat >"$ws/bin/makepkg" <<'STUB'
#!/usr/bin/env bash
printf 'unexpected makepkg %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
exit 1
STUB
chmod +x "$ws/bin/makepkg"

cat >"$ws/bin/pacman-conf" <<STUB
#!/usr/bin/env bash
case "\$1" in
DBPath) printf '%s\n' '$fixture/db' ;;
CacheDir) printf '%s\n' '$fixture/cache' ;;
*) exit 1 ;;
esac
STUB
chmod +x "$ws/bin/pacman-conf"

check_refusal() {
    local order=$1
    shift
    local mode
    local -a flags
    local -a verb=("-S" --config "$ws/pacman.conf")
    if [ "${build_only:-no}" = yes ]; then verb=(-B); fi
    for mode in plan live; do
        flags=()
        [ "$mode" != plan ] || flags+=(--dry-run)
        run_engine "$ws" "${verb[@]}" --machine "${flags[@]}" "$@" consumer
        printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/$mode"
        if [ "$FIXTURE_RC" != 3 ] ||
            [ "$(rr2_scalar rc <"$fixture/$mode")" != 3 ] ||
            [ "$(rr2_scalar order <"$fixture/$mode")" != "$order" ]; then
            printf '%s: expected refusal with order %s\n%s\n' "$mode" "$order" "$FIXTURE_OUTPUT" >&2
            exit 1
        fi
        rr2_body <"$fixture/$mode" >/dev/null
    done
    diff -u <(rr2_plan_rows <"$fixture/plan") <(rr2_plan_rows <"$fixture/live")
    if grep -Eq 'unexpected makepkg|pacman .*(-Sw|-U)' "$GSA_FAKE_PACMAN_LOG"; then
        cat "$GSA_FAKE_PACMAN_LOG" >&2
        exit 1
    fi
}

# Unknown repo membership precedes prerequisite expansion. The empty
# installed DB would otherwise add provider to the consumer's plan.
: >"$GSA_FAKE_PACMAN_LOG"
check_refusal consumer --with nonexistent-stock-member

# Installed-world refusal is earlier still and skips even repo lookup.
: >"$GSA_FAKE_PACMAN_LOG"
rmdir "$fixture/db/local"
: >"$fixture/db/local"
check_refusal consumer --with nonexistent-stock-member
test ! -s "$GSA_FAKE_PACMAN_LOG"

# The shared ABI read preserves the prerequisites already added. Dry
# runs may read an existing state root without creating its directories.
rm "$fixture/db/local"
mkdir "$fixture/db/local"
mkdir -p "$fixture/broken-state/index/binpkg.jsonl"
run_engine_user "$ws" -S --machine --dry-run --config "$ws/pacman.conf" \
    --leaf --state-dir "$fixture/broken-state" consumer
[ "$FIXTURE_RC" = 3 ]
[ ! -e "$fixture/broken-state/runs" ]
[ ! -e "$fixture/broken-state/kv" ]
check_refusal consumer --leaf --state-dir "$fixture/broken-state"
check_refusal 'provider consumer' --state-dir "$fixture/broken-state"

# A structurally readable installed entry can still have unusable provide
# evidence. Fail at the prerequisite check before reading the broken index.
mkdir -p "$fixture/db/local/bad-1-1"
printf '%%NAME%%\nbad\n\n%%VERSION%%\n1-1\n\n%%PROVIDES%%\nprovider=\n' \
    >"$fixture/db/local/bad-1-1/desc"
touch "$fixture/db/local/bad-1-1/files"
build_only=yes check_refusal consumer --state-dir "$fixture/broken-state"
for mode in plan live; do
    grep -Fq 'invalid dependency "provider="' "$fixture/$mode"
    if grep -Fq 'ABI wave check refused' "$fixture/$mode"; then exit 1; fi
done
rm -r "$fixture/db/local/bad-1-1"

# Existing but unusable root paths are not a clean state.
: >"$fixture/broken-root"
check_refusal consumer --leaf --state-dir "$fixture/broken-root"

# A dangling directory or store file is broken state. An absent store
# under a readable state root remains valid.
mkdir -p "$fixture/dangling-state"
ln -s "$fixture/nonexistent" "$fixture/dangling-state/index"
check_refusal consumer --leaf --state-dir "$fixture/dangling-state"
rm "$fixture/dangling-state/index"
mkdir "$fixture/dangling-state/index"
ln -s "$fixture/nonexistent" "$fixture/dangling-state/index/binpkg.jsonl"
check_refusal consumer --leaf --state-dir "$fixture/dangling-state"
rm "$fixture/dangling-state/index/binpkg.jsonl"
mkdir "$fixture/dangling-state/abi"
ln -s "$fixture/nonexistent" "$fixture/dangling-state/abi/subscriptions"
check_refusal consumer --leaf --state-dir "$fixture/dangling-state"

# A valid member with no cached archive is still a valid plan. Stub
# repository queries explicitly and fail closed on every other action.
cat >"$ws/bin/pacman" <<'STUB'
#!/usr/bin/env bash
printf 'pacman %s\n' "$*" >>"${GSA_FAKE_PACMAN_LOG:?}"
if [[ "$*" == *-Si* && "$*" == *stock-member ]]; then
    printf 'Name : stock-member\nVersion : 1-1\nArchitecture : any\n'
    exit 0
fi
exit 1
STUB
mkdir -p "$fixture/cache"
: >"$GSA_FAKE_PACMAN_LOG"
run_engine_user "$ws" -S --machine --dry-run --config "$ws/pacman.conf" \
    --with stock-member consumer
[ "$FIXTURE_RC" = 0 ] || { printf '%s\n' "$FIXTURE_OUTPUT" >&2; exit 1; }
[ "$(rr2_scalar order <<<"$FIXTURE_OUTPUT")" = 'provider consumer' ]
[ "$(wc -l <"$GSA_FAKE_PACMAN_LOG")" = 1 ]
grep -Eq 'pacman .*-Si.*stock-member' "$GSA_FAKE_PACMAN_LOG"
# Healthy plans agree with stubbed build-only runs on managed expansion.
# First make the consumer a stock install, then make that exact local DB
# entry current GSA ownership. A range slices the expanded roster.
stub_makepkg "$ws"
mkdir -p "$fixture/db/local/consumer-1-1" "$fixture/healthy"
printf '%%NAME%%\nconsumer\n\n%%VERSION%%\n1-1\n' >"$fixture/db/local/consumer-1-1/desc"
touch "$fixture/db/local/consumer-1-1/files"

check_healthy() {
    local order=$1
    shift
    local -a args=(-B --machine --no-prefetch --state-dir "$fixture/healthy" provider "$@")
    run_engine_user "$ws" "${args[@]}" --dry-run
    [ "$FIXTURE_RC" = 0 ] || { printf '%s\n' "$FIXTURE_OUTPUT" >&2; exit 1; }
    printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/plan"
    run_engine "$ws" "${args[@]}"
    [ "$FIXTURE_RC" = 0 ] || { printf '%s\n' "$FIXTURE_OUTPUT" >&2; exit 1; }
    printf '%s\n' "$FIXTURE_OUTPUT" >"$fixture/live"
    for mode in plan live; do
        [ "$(rr2_scalar order <"$fixture/$mode")" = "$order" ]
    done
    diff -u <(rr2_plan_rows <"$fixture/plan") <(rr2_plan_rows <"$fixture/live")
}

check_healthy provider
python3 - "$fixture/db" >"$fixture/owner" <<'PYTHON'
import json
import pathlib
import sys

db = pathlib.Path(sys.argv[1]).resolve()
entry = (db / "local/consumer-1-1").stat()
identity = dict(device=entry.st_dev, inode=entry.st_ino,
                modified_seconds=entry.st_mtime_ns // 10**9,
                modified_nanoseconds=entry.st_mtime_ns % 10**9)
owner = dict(version="0:1-1", recipe="consumer", archive_sha256="a"*64,
             run_id="test", identity=identity)
print(json.dumps(dict(format=1, targets={str(db): dict(owners=dict(consumer=owner), graph={})})))
PYTHON
/usr/bin/sudo -n /usr/bin/install -m644 "$fixture/owner" "$fixture/healthy/ownership.json"
check_healthy 'provider consumer'
check_healthy provider 1..1
printf 'build plan parity fixture: PASS\n'
