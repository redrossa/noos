#!/bin/sh
# Tests for rust-files.sh, which lists the crates' Rust files, and no-comments-in-crates.sh,
# which checks them for comments.
#
#   sh scripts/test-rust-files.sh

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-rust-files.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
failures=0
total=0

check() {
    total=$((total + 1))
    if [ "$2" = "$3" ]; then return; fi
    failures=$((failures + 1))
    printf 'FAIL: %s\n  expected: %s\n  got:      %s\n' "$1" "$3" "$2"
}

# A repository with a tracked and an untracked Rust file in crates/, and one outside it.
repo=$work/repo
mkdir -p "$repo/crates/a/src" "$repo/other"
git -C "$repo" init --quiet
printf 'fn tracked() {}\n' >"$repo/crates/a/src/lib.rs"
printf 'fn outside() {}\n' >"$repo/other/x.rs"
git -C "$repo" add -A
printf 'fn untracked() {}\n' >"$repo/crates/a/src/new.rs"
check "in a git repository: the tracked files under crates/" \
    "$(cd "$repo" && sh "$root/scripts/rust-files.sh" | tr '\0' '\n')" "crates/a/src/lib.rs"

# Outside one, as in the gate container: every Rust file under crates/.
plain=$work/plain
mkdir -p "$plain/crates/a/src" "$plain/crates/b/tests"
printf 'fn a() {}\n' >"$plain/crates/a/src/lib.rs"
printf 'fn b() {}\n' >"$plain/crates/b/tests/t.rs"
check "outside a git repository: every file under crates/" \
    "$(cd "$plain" && GIT_CEILING_DIRECTORIES="$work" sh "$root/scripts/rust-files.sh" | tr '\0' '\n' | sort)" \
    "crates/a/src/lib.rs
crates/b/tests/t.rs"

# no-comments-in-crates.sh, with no comment and with one.
cp -R "$root/scripts" "$plain/scripts"
out=$(cd "$plain" && GIT_CEILING_DIRECTORIES="$work" sh scripts/no-comments-in-crates.sh 2>&1)
check "no comment: nothing printed, exit 0" "$out|$?" "|0"
printf 'fn c() {} // note\n' >"$plain/crates/a/src/c.rs"
out=$(cd "$plain" && GIT_CEILING_DIRECTORIES="$work" sh scripts/no-comments-in-crates.sh 2>&1)
check "a comment: printed, exit 1" "$out|$?" "crates/a/src/c.rs:1: fn c() {} // note|1"

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
