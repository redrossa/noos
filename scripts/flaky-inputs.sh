#!/bin/sh
# Checks the Flaky workflow's inputs, from a checkout with the repository's history:
#
#   sh scripts/flaky-inputs.sh <sha> <runs> <runners>
#
# <runners> is github, GitHub's own runners, or self-hosted: macos then runs on the owner's
# runner labelled noos-gate, and linux and windows stay on GitHub's (see docs/checks.md).
#
# On success it prints `sha=<sha>`, `runs=<runs>` and `mac=<JSON>`, the macos job's runs-on,
# for $GITHUB_OUTPUT. Otherwise it prints why on stderr and exits 1, at the first input that
# is wrong, in the order sha, runs, runners. Tested by scripts/test-flaky.sh.

set -u

sha=$1
runs=$2
runners=$3

case $sha in
    *[!0-9a-f]* | '') ok=false ;;
    *)
        # A commit of this repository, not just a hash of the right form.
        if [ "${#sha}" -eq 40 ] && git cat-file -e "$sha^{commit}" 2>/dev/null; then
            ok=true
        else
            ok=false
        fi
        ;;
esac
if [ "$ok" = false ]; then
    printf "sha is '%s'; it takes a full 40-character lowercase commit hash\n" "$sha" >&2
    exit 1
fi

case $runs in
    '' | *[!0-9]* | 0*) ok=false ;;
    *) [ "$runs" -le 50 ] && ok=true || ok=false ;;
esac
if [ "$ok" = false ]; then
    printf "runs is '%s'; it takes a whole number from 1 to 50\n" "$runs" >&2
    exit 1
fi

case $runners in
    github) mac='"macos-latest"' ;;
    self-hosted) mac='["self-hosted","noos-gate","macOS","ARM64"]' ;;
    *)
        printf "runners is '%s'; it takes github or self-hosted\n" "$runners" >&2
        exit 1
        ;;
esac

printf 'sha=%s\nruns=%s\nmac=%s\n' "$sha" "$runs" "$mac"
