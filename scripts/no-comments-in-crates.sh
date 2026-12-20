#!/bin/sh
# Checks every one of the crates' Rust files for comments, with scripts/no-comments.sh:
#
#   sh scripts/no-comments-in-crates.sh
#
# Tested by scripts/test-rust-files.sh.

dir=$(dirname "$0")
sh "$dir/rust-files.sh" | xargs -0 sh "$dir/no-comments.sh"
status=$?
# xargs reports a failed run as 123.
[ "$status" -eq 0 ] || exit 1
