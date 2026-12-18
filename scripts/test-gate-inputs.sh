#!/bin/sh
# Tests for gate-inputs.sh, which checks the Gate workflow's inputs.
#
#   sh scripts/test-gate-inputs.sh

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
sha=0123456789abcdef0123456789abcdef01234567
failures=0
total=0

# check NAME EXPECTED_STATUS EXPECTED_STDOUT EXPECTED_STDERR SHA PLATFORMS [RUNNERS [EXPECT]]
#
# RUNNERS is github and EXPECT is pass when left out.
check() {
    total=$((total + 1))
    out=$(sh "$root/scripts/gate-inputs.sh" "$5" "$6" "${7-github}" "${8-pass}" 2>/tmp/gate-inputs-err.$$)
    status=$?
    err=$(cat /tmp/gate-inputs-err.$$)
    rm -f /tmp/gate-inputs-err.$$
    if [ "$status" = "$2" ] && [ "$out" = "$3" ] && [ "$err" = "$4" ]; then return; fi
    failures=$((failures + 1))
    printf 'FAIL: %s\n  status: %s (expected %s)\n  stdout: %s\n  expected: %s\n  stderr: %s\n  expected: %s\n' \
        "$1" "$status" "$2" "$out" "$3" "$err" "$4"
}

all='matrix=[{"platform":"linux","os":"ubuntu-latest"},{"platform":"macos","os":"macos-latest"},{"platform":"windows","os":"windows-latest"}]'

check "the default platforms" 0 'matrix=[{"platform":"linux","os":"ubuntu-latest"},{"platform":"macos","os":"macos-latest"}]' "" "$sha" "linux,macos"
check "all three, in any order, as linux, macos, windows" 0 "$all" "" "$sha" "windows,linux,macos"
check "one platform" 0 'matrix=[{"platform":"windows","os":"windows-latest"}]' "" "$sha" "windows"

check "a short sha" 1 "" "sha is 'abc'; it takes a full 40-character lowercase commit hash" "abc" "linux"
check "an uppercase sha" 1 "" "sha is 'ABCDEF0123456789ABCDEF0123456789ABCDEF01'; it takes a full 40-character lowercase commit hash" \
    "ABCDEF0123456789ABCDEF0123456789ABCDEF01" "linux"
check "an unknown platform" 1 "" "platforms is 'linux,bsd'; it takes a comma-separated list of linux, macos and windows, each at most once" \
    "$sha" "linux,bsd"
check "a repeated platform" 1 "" "platforms is 'linux,linux'; it takes a comma-separated list of linux, macos and windows, each at most once" \
    "$sha" "linux,linux"
check "no platform" 1 "" "platforms is ''; it takes a comma-separated list of linux, macos and windows, each at most once" \
    "$sha" ""
check "an empty name" 1 "" "platforms is 'linux,,macos'; it takes a comma-separated list of linux, macos and windows, each at most once" \
    "$sha" "linux,,macos"
check "the sha is checked first" 1 "" "sha is 'x'; it takes a full 40-character lowercase commit hash" "x" "bsd"

mac='["self-hosted","noos-gate","macOS","ARM64"]'
win='["self-hosted","noos-gate","Windows","X64"]'
check "self-hosted runners for macos and windows, and linux on GitHub" 0 \
    "matrix=[{\"platform\":\"linux\",\"os\":\"ubuntu-latest\"},{\"platform\":\"macos\",\"os\":$mac},{\"platform\":\"windows\",\"os\":$win}]" \
    "" "$sha" "linux,macos,windows" "self-hosted"
check "self-hosted with one platform" 0 "matrix=[{\"platform\":\"macos\",\"os\":$mac}]" "" "$sha" "macos" "self-hosted"
check "github, as on main" 0 "$all" "" "$sha" "linux,macos,windows" "github"
check "an unknown runners value" 1 "" "runners is 'mine'; it takes github or self-hosted" "$sha" "linux" "mine"
check "no runners value" 1 "" "runners is ''; it takes github or self-hosted" "$sha" "linux" ""
check "the platforms are checked before the runners" 1 "" \
    "platforms is 'bsd'; it takes a comma-separated list of linux, macos and windows, each at most once" "$sha" "bsd" "mine"

check "expect fail" 0 "$all" "" "$sha" "linux,macos,windows" "github" "fail"
check "expect pass, as on main" 0 "$all" "" "$sha" "linux,macos,windows" "github" "pass"
check "an unknown expect value" 1 "" "expect is 'maybe'; it takes pass or fail" "$sha" "linux" "github" "maybe"
check "no expect value" 1 "" "expect is ''; it takes pass or fail" "$sha" "linux" "github" ""
check "the runners are checked before expect" 1 "" "runners is 'mine'; it takes github or self-hosted" \
    "$sha" "linux" "mine" "maybe"

# Only the Gate and Flaky workflows may run on the owner's self-hosted runners: anything a
# pull request starts would run a stranger's code on them.
total=$((total + 1))
others=$(grep -l -i 'self-hosted\|noos-gate' "$root"/.github/workflows/*.yml | grep -v '/gate\.yml$\|/flaky\.yml$')
if [ -n "$others" ]; then
    failures=$((failures + 1))
    printf 'FAIL: only gate.yml and flaky.yml may use self-hosted runners, not:\n%s\n' "$others"
fi

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
