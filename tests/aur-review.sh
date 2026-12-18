#!/usr/bin/env bash
# Exercise the build-user review helper with isolated Git and approval stores.
set -euo pipefail
engine=${GSA_TEST_GSA_BIN:-$(command -v gsa)}
fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT
export XDG_CACHE_HOME="$fixture/cache" XDG_STATE_HOME="$fixture/state" GIT_CONFIG_COUNT=0
cache=$XDG_CACHE_HOME/gsa/recipes/aur/demo.git
export GIT_CONFIG_GLOBAL=/dev/null
git init -q --bare "$cache"
repo=$fixture/source
git init -q "$repo"
commit() {
    git -C "$repo" add .
    git -C "$repo" -c user.name=fixture -c user.email=test@example.invalid commit -qm fixture
    git -C "$repo" push -q "$cache" HEAD:refs/heads/main
    git -C "$repo" rev-parse HEAD
}
printf 'pkgname=demo\n# \033[2J\n' >"$repo/PKGBUILD"
printf 'install script\n' >"$repo/demo.install"
mkdir "$repo/nested"
printf "nested source\n" >"$repo/nested/PKGBUILD"
pin=$(commit)
"$engine" --diff-external-recipe demo "$pin" --review >"$fixture/first"
grep -Fx 'pkgname=demo' "$fixture/first"
grep -F 'demo.install' "$fixture/first"
grep -Fx "+nested source" "$fixture/first"
grep -F '\u{1b}[2J' "$fixture/first"
if grep -q $'\033' "$fixture/first"; then exit 1; fi
if command -v bat >/dev/null; then
    "$engine" --diff-external-recipe demo "$pin" --review-color >"$fixture/color"
    grep pkgname "$fixture/color" | grep -q $'\033\\['
fi
# An unavailable highlighter must never hide the text being approved.
mkdir "$fixture/bin"
ln -s "$(command -v git)" "$fixture/bin/git"
PATH="$fixture/bin" "$engine" --diff-external-recipe demo "$pin" --review-color >"$fixture/plain"
cmp "$fixture/first" "$fixture/plain"
"$engine" --approve-external-recipe demo "$pin"
printf 'pkgname=changed\n' >"$repo/PKGBUILD"
new=$(commit)
"$engine" --diff-external-recipe demo "$new" --review >"$fixture/next"
grep -Fx '+pkgname=changed' "$fixture/next"
grep -Fx -- '-pkgname=demo' "$fixture/next"
if grep -Fq demo.install "$fixture/next"; then exit 1; fi
if command -v bat >/dev/null; then
    "$engine" --diff-external-recipe demo "$new" --review-color >"$fixture/color"
    grep -q $'\033\\[' "$fixture/color"
fi
