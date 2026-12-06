#!/bin/sh
# Names the tests that failed across the Flaky workflow's runs of the suite:
#
#   sh scripts/flaky-summary.sh <dir>
#
# <dir> holds each run's output as run-<i>.log and its exit status as run-<i>.status. It prints
# one line per test that failed in any run, `<test> failed in <K> of <N> runs`, most failures
# first, then by name, and exits 1. A run that failed without naming a test is counted on a line
# of its own. When nothing failed, it prints `No test failed in <N> runs` and exits 0. Tested by
# scripts/test-flaky.sh.

set -u

dir=$1
total=0
unnamed=0
# The escape that starts a color code: written out, as BSD sed has no \x escapes.
esc=$(printf '\033')
names=$(mktemp "${TMPDIR:-/tmp}/noos-flaky.XXXXXX") || exit 1
trap 'rm -f "$names"' EXIT

for status in "$dir"/run-*.status; do
    [ -e "$status" ] || continue
    total=$((total + 1))
    log=${status%.status}.log
    # The tests libtest marks FAILED in this run, each once, colors and carriage returns removed:
    # PowerShell, which runs the suite on Windows, may end lines with \r\n.
    failed=$(tr -d '\r' <"$log" | sed "s/$esc\[[0-9;]*m//g" | sed -n 's/^test \(.*\) \.\.\. FAILED$/\1/p' | sort -u)
    if [ -n "$failed" ]; then
        printf '%s\n' "$failed" >>"$names"
    elif [ "$(tr -d '\r' <"$status")" != 0 ]; then
        unnamed=$((unnamed + 1))
    fi
done

if [ ! -s "$names" ] && [ "$unnamed" -eq 0 ]; then
    printf 'No test failed in %s runs\n' "$total"
    exit 0
fi

# Count each name, then order by count, most first, and by name, comparing bytes.
sort "$names" | uniq -c | LC_ALL=C sort -k1,1nr -k2 |
    while read -r count name; do
        printf '%s failed in %s of %s runs\n' "$name" "$count" "$total"
    done
if [ "$unnamed" -gt 0 ]; then
    printf 'cargo test failed in %s of %s runs without naming a test\n' "$unnamed" "$total"
fi
exit 1
