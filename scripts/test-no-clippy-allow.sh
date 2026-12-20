#!/bin/sh
# Tests for no-clippy-allow.sh, which fails on code that silences a clippy lint.
#
#   sh scripts/test-no-clippy-allow.sh

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-no-clippy-allow.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
failures=0
total=0

# case NAME EXPECTED_STATUS EXPECTED_STDOUT FILE_TEXT
case_() {
    total=$((total + 1))
    rm -rf "$work/repo"
    mkdir -p "$work/repo/crates/a/src"
    git -C "$work/repo" init --quiet
    printf '%s\n' "$4" >"$work/repo/crates/a/src/lib.rs"
    git -C "$work/repo" add -A
    out=$(cd "$work/repo" && sh "$root/scripts/no-clippy-allow.sh" 2>&1)
    status=$?
    if [ "$status" = "$2" ] && [ "$out" = "$3" ]; then return; fi
    failures=$((failures + 1))
    printf 'FAIL: %s\n  status: %s (expected %s)\n  stdout: %s\n  expected: %s\n' "$1" "$status" "$2" "$out" "$3"
}

case_ "no attributes" 0 "" 'fn f() {}'
case_ "an allow of a lint that isn't clippy's" 0 "" '#[allow(dead_code)]
fn f() {}'
case_ "an allow of a clippy lint" 1 "crates/a/src/lib.rs:2: #[allow(clippy::too_many_lines)]" 'fn g() {}
#[allow(clippy::too_many_lines)]
fn f() {}'
case_ "an inner allow" 1 "crates/a/src/lib.rs:1: #![allow(clippy::pedantic)]" '#![allow(clippy::pedantic)]'
case_ "an expect" 1 "crates/a/src/lib.rs:1: #[expect(clippy::cast_possible_truncation)]" '#[expect(clippy::cast_possible_truncation)]
fn f() {}'
case_ "an inner expect" 1 "crates/a/src/lib.rs:1: #![expect(clippy::pedantic)]" '#![expect(clippy::pedantic)]'
case_ "several lints, the clippy one last" 1 "crates/a/src/lib.rs:1: #[allow(dead_code, clippy::similar_names)]" '#[allow(dead_code, clippy::similar_names)]
fn f() {}'
case_ "over several lines, with a reason" 1 "crates/a/src/lib.rs:2:     #[allow(" 'fn f() {
    #[allow(
        unused_mut,
        clippy::needless_pass_by_value,
        reason = "why"
    )]
    let mut x = 1;
}'
case_ "a reason that only mentions clippy" 0 "" '#[allow(unused_mut, reason = "clippy is fine")]
fn f() {}'
case_ "two in one file" 1 "crates/a/src/lib.rs:1: #[allow(clippy::a)]
crates/a/src/lib.rs:3: #[allow(clippy::b)]" '#[allow(clippy::a)]
fn f() {}
#[allow(clippy::b)]
fn g() {}'

# Outside a git repository, as in the gate container: every Rust file under crates/.
total=$((total + 1))
rm -rf "$work/plain" && mkdir -p "$work/plain/crates/a/src"
printf '#[allow(clippy::x)]\nfn f() {}\n' >"$work/plain/crates/a/src/lib.rs"
out=$(cd "$work/plain" && GIT_CEILING_DIRECTORIES="$work" sh "$root/scripts/no-clippy-allow.sh" 2>&1)
status=$?
if [ "$status" != 1 ] || [ "$out" != "crates/a/src/lib.rs:1: #[allow(clippy::x)]" ]; then
    failures=$((failures + 1))
    printf 'FAIL: outside a git repository\n  status: %s (expected 1)\n  stdout: %s\n' "$status" "$out"
fi

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
