#!/usr/bin/env bash
set -euo pipefail
engine=$(realpath "${GSA_TEST_GSA_BIN:-$(command -v gsa)}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
export HOME=$tmp XDG_CACHE_HOME=$tmp/cache GSA_CONF=$tmp/gsa.conf GSA_STATE_DIR=$tmp/state PATH=$tmp:$PATH
export GSA_BUILD_DIR="$tmp/build"
printf 'recipe_manifest_url = https://example.invalid/catalog\nbuild_dir = %s/build\nsrcdest = %s/sources\n' "$tmp" "$tmp" >gsa.conf
cat >curl <<'CURL'
#!/bin/sh
echo '{"format":1,"recipes":[{"id":"demo","path":"packages/demo","groups":["stable"],"update_mode":"stable","stock":{},"srcinfo":{"base":{"pkgbase":["demo"],"pkgver":["1"],"pkgrel":["1"],"source":["a::git+https://example.invalid/repo","b::git+https://example.invalid/repo","https://example.invalid/src.zip","unrelated::git+https://example.invalid/unrelated"]},"outputs":{"demo":{}}},"bundle":{"url":"https://example.invalid/demo.tar.gz","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}],"shared":{"config/build-defaults.conf":""}}'
CURL
chmod +x curl
mkdir -p packages/demo/src state sources
mkdir -p build/build/demo
git init -q --bare sources/unrelated
git -C sources/unrelated remote add origin https://example.invalid/other
git init -q --bare sources/a
git -C sources/a remote add origin https://example.invalid/repo
touch packages/demo/.srcinfo.err sources/src.zip
"$engine" -Ma >audit
grep -F 'scope=catalog' audit
grep -F 'state-integrity' audit
if grep -F '.srcinfo.err' audit; then exit 1; fi
for action in '-Mc demo' '-Mcc' '-Mccc' '-Mm'; do
    read -r -a args <<<"$action"
    "$engine" "${args[@]}" --dry-run >plan
    case $action in
        "-Mc demo") grep -F "$tmp/build/build/demo" plan ;;
        -Mccc) grep -F "$tmp/sources/src.zip" plan; grep -F "$tmp/sources/unrelated keep" plan ;;
        -Mm) grep -F "$tmp/sources/b" plan ;;
    esac
    if grep -F 'packages/demo' plan; then exit 1; fi
done

# maintenance_tail_bounded_memory: the browse verb validates the entire file
# and emits one row per selected line, including internal blank lines.
mkdir -p state/logs
tail_log() {
    "$engine" -Ml --tail demo --color=never >tail.out
    sed '1d' tail.out >tail.rows
}
printf 'one\r\n\nlast' >state/logs/demo.log
printf 'demo tail one\ndemo tail\ndemo tail last\n' >tail.expected
tail_log
cmp tail.expected tail.rows
printf '\n' >>state/logs/demo.log
tail_log
cmp tail.expected tail.rows
printf '\n\n' >state/logs/demo.log
tail_log
printf 'demo tail\n' >tail.expected
cmp tail.expected tail.rows
: >state/logs/demo.log
tail_log
grep -Fx 'demo tail (empty log)' tail.rows
seq 21 >state/logs/demo.log
tail_log
seq -f 'demo tail %.0f' 2 21 >tail.expected
cmp tail.expected tail.rows
printf '\377\n' >state/logs/demo.log
seq 21 >>state/logs/demo.log
tail_log
grep -Eq '^demo failed cannot read .*valid UTF-8' tail.rows
[[ $(wc -l <tail.rows) == 1 ]]

# Put the two leading bytes of a four-byte UTF-8 character at the end of
# a read chunk. The line is larger than a chunk and must be streamed whole.
python3 - <<'PY'
from pathlib import Path

long_line = b'x' * (65536 - 2) + '🦀'.encode() + b'x' * (2 * 65536)
Path('state/logs/demo.log').write_bytes(long_line + b'\r\nlast\n')
Path('tail.expected').write_bytes(b'demo tail ' + long_line + b'\ndemo tail last\n')
PY
tail_log
cmp tail.expected tail.rows

# The process must fit under the limit even when the selected line is
# larger than it. Capture a byte count without retaining the output.
: >state/logs/demo.log
truncate -s 128M state/logs/demo.log
{
    printf 'demo tail '
    cat state/logs/demo.log
    printf '\n'
} | sha256sum >tail.expected
(
    ulimit -v $((96 * 1024))
    "$engine" -Ml --tail demo --color=never
) | sed '1d' | sha256sum >tail.rows
cmp tail.expected tail.rows
