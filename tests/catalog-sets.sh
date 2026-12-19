#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export HOME=$tmp XDG_CACHE_HOME=$tmp/cache GSA_CONF=$tmp/gsa.conf GSA_STATE_DIR=$tmp/state PATH=$tmp:$PATH
printf 'recipe_manifest_url = https://example.invalid/catalog\nbuild_dir = %s/build\nsrcdest = %s/sources\n' "$tmp" "$tmp" >gsa.conf
cat >curl <<'CURL'
#!/bin/sh
echo '{"format":1,"recipes":[{"id":"demo","path":"packages/demo","groups":["stable"],"update_mode":"stable","stock":{},"srcinfo":{"base":{"pkgbase":["demo"],"pkgver":["1"],"pkgrel":["1"]},"outputs":{"demo":{}}},"bundle":{"url":"https://example.invalid/demo.tar.gz","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"shared":{"config/build-defaults.conf":""}}'
CURL
chmod +x curl
printf '#!/bin/sh\necho "$PWD/db"\n' >pacman-conf
chmod +x pacman-conf
mkdir -p state/kv db/local/alien-1-1
printf '[options]\nDBPath = %s/db\n' "$tmp" >pacman.conf
printf '%%NAME%%\nalien\n\n%%VERSION%%\n1-1\n' >db/local/alien-1-1/desc
touch db/local/alien-1-1/files
python3 - <<'PY'
import json, pathlib
db = pathlib.Path('db').resolve()
s = (db/'local/alien-1-1').stat()
identity = dict(device=s.st_dev, inode=s.st_ino, modified_seconds=s.st_mtime_ns//10**9,
                modified_nanoseconds=s.st_mtime_ns%10**9)
owner = dict(version='0:1-1',recipe='alien-base',archive_sha256='a'*64,run_id='test',identity=identity)
snapshot = dict(owners=dict(alien=owner), graph={})
pathlib.Path('owner').write_text(json.dumps(dict(format=1,targets={str(db):snapshot})))
PY
for key in world set:mine; do
    printf '{"op":"set","key":"%s","value":"retired alien-base"}\n' "$key" >>state/kv/kv.jsonl
done
"$engine" -Mw >world
grep -Fx 'world member retired' world
"$engine" -Mw --remove retired --dry-run | grep -Fx 'world remove retired'
"$engine" -Ms mine --remove retired --dry-run | grep -Fx 'mine remove retired'
if ! /usr/bin/sudo -n true; then
    echo "SKIP ownership checks require sudo for a root-owned fixture"
    exit 0
fi
/usr/bin/sudo -n /usr/bin/install -m644 owner state/ownership.json
"$engine" -Mw --add alien --dry-run | grep -Fx 'world present alien-base'
"$engine" -Mw >world
grep -Fx "world drift unknown-ref retired" world
if grep "unknown-ref alien-base" world; then exit 1; fi
"$engine" -Mi --config "$tmp/pacman.conf" --backfill --dry-run >plan
grep -Fx 'alien add planned' plan
if grep -q 'demo add planned' plan; then exit 1; fi
# Explicit -U paths have no recipe ID, but their current output remains protected.
sed -i 's/"recipe": "alien-base"/"recipe": null/' owner
/usr/bin/sudo -n /usr/bin/install -m644 owner state/ownership.json
"$engine" -Mi --config "$tmp/pacman.conf" --backfill --dry-run >plan
grep -Fx "alien add planned" plan
touch db/local/alien-1-1
"$engine" -Mi --config "$tmp/pacman.conf" --backfill --dry-run >plan
if grep -q 'alien add planned' plan; then exit 1; fi
mkdir db/local/broken
if "$engine" -Mi --config "$tmp/pacman.conf" --prune --dry-run >plan 2>err; then exit 1; fi
grep -F 'installed-db incomplete' err
mv db/local db/gone
if "$engine" -Mi --config "$tmp/pacman.conf" --prune --dry-run >plan 2>err; then exit 1; fi
grep -F 'installed-db unavailable' err
