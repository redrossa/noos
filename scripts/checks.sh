#!/bin/sh
# Runs the checks in docs/checks.md, in its order, from the repo root:
#
#   sh scripts/checks.sh
#   docker compose run --rm gate      # the same, in a container
#
# Each check is announced as `== <command>`. All of them run, even after a failure, and the
# last line counts them. Exits 1 if any failed. scripts/test-checks.sh keeps this list and
# docs/checks.md's the same.

set -u

checks='cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
sh scripts/no-clippy-allow.sh
sh scripts/no-comments-in-crates.sh
jscpd
cargo deny check
cargo machete crates
rumdl check .
shellcheck install.sh scripts/*.sh
dist generate --check
cargo test --workspace --locked
sh scripts/test-install.sh
sh scripts/test-checks.sh
sh scripts/test-gate-inputs.sh
sh scripts/test-flaky.sh
sh scripts/test-no-clippy-allow.sh
sh scripts/test-rust-files.sh'

passed=0
failed=0
while IFS= read -r check; do
    printf '== %s\n' "$check"
    # stdin is the list itself: keep the check from reading it.
    if sh -c "$check" </dev/null; then
        passed=$((passed + 1))
    else
        failed=$((failed + 1))
    fi
done <<EOF_CHECKS
$checks
EOF_CHECKS

printf 'checks: %s passed, %s failed\n' "$passed" "$failed"
[ "$failed" -eq 0 ]
