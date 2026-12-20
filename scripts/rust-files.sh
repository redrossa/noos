#!/bin/sh
# Lists the crates' Rust files, separated by NUL, for the checks that read them:
#
#   sh scripts/rust-files.sh
#
# Those git tracks under crates/, or where git can't list them, as in the gate container,
# whose checkout's .git is elsewhere, every one under crates/. Tested by
# scripts/test-rust-files.sh.

git ls-files -z 'crates/*.rs' 2>/dev/null || find crates -name '*.rs' -print0
