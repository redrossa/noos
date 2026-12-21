#!/bin/sh
# Tests for the Flaky workflow's scripts: flaky-inputs.sh, which checks its inputs, and
# flaky-summary.sh, which names the tests that failed across its runs.
#
#   sh scripts/test-flaky.sh

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-flaky.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
failures=0
total=0

# expect NAME EXPECTED_STATUS EXPECTED_STDOUT EXPECTED_STDERR STATUS STDOUT STDERR
expect() {
    total=$((total + 1))
    if [ "$5" = "$2" ] && [ "$6" = "$3" ] && [ "$7" = "$4" ]; then return; fi
    failures=$((failures + 1))
    printf 'FAIL: %s\n  status: %s (expected %s)\n  stdout: %s\n  expected: %s\n  stderr: %s\n  expected: %s\n' \
        "$1" "$5" "$2" "$6" "$3" "$7" "$4"
}

# A repository with one commit, for the commit check.
repo=$work/repo
git init --quiet "$repo"
git -C "$repo" -c user.name=t -c user.email=t@t commit --quiet --allow-empty -m one
sha=$(git -C "$repo" rev-parse HEAD)
missing=0123456789abcdef0123456789abcdef01234567

# inputs NAME EXPECTED_STATUS EXPECTED_STDOUT EXPECTED_STDERR SHA RUNS [RUNNERS [PLATFORMS [TESTS]]]
#
# RUNNERS is github, and PLATFORMS and TESTS empty, when left out.
inputs() {
    out=$(cd "$repo" && sh "$root/scripts/flaky-inputs.sh" "$5" "$6" "${7-github}" "${8-}" "${9-}" 2>"$work/err")
    status=$?
    expect "$1" "$2" "$3" "$4" "$status" "$out" "$(cat "$work/err")"
}

linux='{"platform":"linux","os":"ubuntu-latest"}'
macos='{"platform":"macos","os":"macos-latest"}'
windows='{"platform":"windows","os":"windows-latest"}'
own='{"platform":"macos","os":["self-hosted","noos-gate","macOS","ARM64"]}'
all="matrix=[$linux,$macos,$windows]"

inputs "a commit and a number of runs" 0 "sha=$sha
runs=20
tests=
$all" "" "$sha" 20
inputs "the fewest runs" 0 "sha=$sha
runs=1
tests=
$all" "" "$sha" 1
inputs "the most runs" 0 "sha=$sha
runs=50
tests=
$all" "" "$sha" 50
inputs "github, as on main" 0 "sha=$sha
runs=20
tests=
$all" "" "$sha" 20 github
inputs "self-hosted: macos on the owner's runner" 0 "sha=$sha
runs=20
tests=
matrix=[$linux,$own,$windows]" "" "$sha" 20 self-hosted
runners_err="it takes github or self-hosted"
inputs "an unknown runners value" 1 "" "runners is 'mine'; $runners_err" "$sha" 20 mine
inputs "no runners value" 1 "" "runners is ''; $runners_err" "$sha" 20 ""
inputs "the runs are checked before the runners" 1 "" "runs is '0'; it takes a whole number from 1 to 50" "$sha" 0 mine
sha_err="it takes a full 40-character lowercase commit hash"
inputs "a short sha" 1 "" "sha is 'abc'; $sha_err" abc 10
inputs "an uppercase sha" 1 "" "sha is 'ABCDEF0123456789ABCDEF0123456789ABCDEF01'; $sha_err" \
    ABCDEF0123456789ABCDEF0123456789ABCDEF01 10
inputs "a sha that isn't in the repository" 1 "" "sha is '$missing'; $sha_err" "$missing" 10
inputs "no sha" 1 "" "sha is ''; $sha_err" "" 10
runs_err="it takes a whole number from 1 to 50"
inputs "no runs" 1 "" "runs is '0'; $runs_err" "$sha" 0
inputs "too many runs" 1 "" "runs is '51'; $runs_err" "$sha" 51
inputs "runs that aren't a number" 1 "" "runs is 'ten'; $runs_err" "$sha" ten
inputs "runs with a leading zero" 1 "" "runs is '010'; $runs_err" "$sha" 010
inputs "empty runs" 1 "" "runs is ''; $runs_err" "$sha" ""

inputs "one platform" 0 "sha=$sha
runs=5
tests=
matrix=[$macos]" "" "$sha" 5 github macos
inputs "platforms in any order, as linux, macos, windows" 0 "sha=$sha
runs=5
tests=
matrix=[$linux,$windows]" "" "$sha" 5 github windows,linux
inputs "all three platforms, named" 0 "sha=$sha
runs=5
tests=
$all" "" "$sha" 5 github linux,macos,windows
inputs "self-hosted with macos alone" 0 "sha=$sha
runs=5
tests=
matrix=[$own]" "" "$sha" 5 self-hosted macos
platforms_err="it takes a comma-separated list of linux, macos and windows, each at most once"
inputs "an unknown platform" 1 "" "platforms is 'linux,bsd'; $platforms_err" "$sha" 5 github linux,bsd
inputs "a repeated platform" 1 "" "platforms is 'linux,linux'; $platforms_err" "$sha" 5 github linux,linux
inputs "a trailing comma" 1 "" "platforms is 'linux,'; $platforms_err" "$sha" 5 github linux,
inputs "an empty name" 1 "" "platforms is 'linux,,macos'; $platforms_err" "$sha" 5 github linux,,macos
inputs "a platform with a space" 1 "" "platforms is 'linux, macos'; $platforms_err" "$sha" 5 github "linux, macos"
inputs "the runners are checked before the platforms" 1 "" "runners is 'mine'; $runners_err" "$sha" 5 mine bsd

inputs "one test" 0 "sha=$sha
runs=10
tests=dns_lookups::a_port_in_use_is_not_answering_until_it_is_free
$all" "" "$sha" 10 github "" dns_lookups::a_port_in_use_is_not_answering_until_it_is_free
inputs "tests with and without a module, on some platforms" 0 "sha=$sha
runs=10
tests=name::net_shows_a_dash setup_is_kept_by_macos a::b::C_9
matrix=[$linux,$macos]" "" "$sha" 10 github linux,macos "name::net_shows_a_dash setup_is_kept_by_macos a::b::C_9"
tests_err="it takes test names of letters, digits, _ and ::, separated by single spaces"
inputs "a test name with a semicolon" 1 "" "tests is 'a;b'; $tests_err" "$sha" 10 github "" "a;b"
inputs "a test name with a dollar sign" 1 "" "tests is 'a\$(x)'; $tests_err" "$sha" 10 github "" "a\$(x)"
inputs "two spaces between names" 1 "" "tests is 'a  b'; $tests_err" "$sha" 10 github "" "a  b"
inputs "a leading space" 1 "" "tests is ' a'; $tests_err" "$sha" 10 github "" " a"
inputs "a trailing space" 1 "" "tests is 'a '; $tests_err" "$sha" 10 github "" "a "
inputs "a name ending in ::" 1 "" "tests is 'a::'; $tests_err" "$sha" 10 github "" "a::"
inputs "a name starting with ::" 1 "" "tests is '::a'; $tests_err" "$sha" 10 github "" "::a"
inputs "a single colon" 1 "" "tests is 'a:b'; $tests_err" "$sha" 10 github "" "a:b"
inputs "three colons" 1 "" "tests is 'a:::b'; $tests_err" "$sha" 10 github "" "a:::b"
inputs "a tab between names" 1 "" "tests is 'a	b'; $tests_err" "$sha" 10 github "" "a	b"
inputs "a newline between names, which could add an output" 1 "" "tests is 'a
matrix=x'; $tests_err" "$sha" 10 github "" "a
matrix=x"
inputs "a cargo option" 1 "" "tests is '--ignored'; $tests_err" "$sha" 10 github "" "--ignored"
inputs "the platforms are checked before the tests" 1 "" "platforms is 'bsd'; $platforms_err" "$sha" 10 github bsd ";"

# run DIR N STATUS LOG: one run of the suite, as the workflow saves it.
run() {
    mkdir -p "$1"
    printf '%b\n' "$3" >"$1/run-$2.status"
    printf '%b' "$4" >"$1/run-$2.log"
}

# summary NAME EXPECTED_STATUS EXPECTED_STDOUT DIR
summary() {
    out=$(sh "$root/scripts/flaky-summary.sh" "$4" 2>"$work/err")
    status=$?
    expect "$1" "$2" "$3" "" "$status" "$out" "$(cat "$work/err")"
}

passing='running 2 tests\ntest a::one ... ok\ntest a::two ... ok\n\ntest result: ok. 2 passed; 0 failed\n'
dir=$work/clean
run "$dir" 1 0 "$passing"
run "$dir" 2 0 "$passing"
summary "no test failed" 0 "No test failed in 2 runs" "$dir"

dir=$work/flaky
run "$dir" 1 101 'test b::often ... FAILED\ntest a::once ... ok\n\nfailures:\n    b::often\n'
run "$dir" 2 101 'test a::once ... FAILED\ntest b::often ... FAILED\n'
run "$dir" 3 0 "$passing"
run "$dir" 4 101 '\033[31mtest c::colored ... FAILED\033[0m\ntest b::often ... FAILED\n'
summary "the tests that failed, most first, then by name" 1 "b::often failed in 3 of 4 runs
a::once failed in 1 of 4 runs
c::colored failed in 1 of 4 runs" "$dir"

dir=$work/unnamed
run "$dir" 1 0 "$passing"
run "$dir" 2 101 'error[E0425]: cannot find value x in this scope\n'
summary "a run that failed without naming a test" 1 "cargo test failed in 1 of 2 runs without naming a test" "$dir"

# PowerShell, which runs the suite on Windows, may end the status line with \r\n.
dir=$work/windows
run "$dir" 1 '0\r' "$passing"
run "$dir" 2 '101\r' 'test a::two ... FAILED\r\n'
summary "statuses and lines that end with a carriage return" 1 "a::two failed in 1 of 2 runs" "$dir"

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
