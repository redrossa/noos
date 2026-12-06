#!/bin/sh
# Checks the Flaky workflow's inputs, from a checkout with the repository's history:
#
#   sh scripts/flaky-inputs.sh <sha> <runs>
#
# On success it prints `sha=<sha>` and `runs=<runs>` for $GITHUB_OUTPUT. Otherwise it prints
# why on stderr and exits 1. Tested by scripts/test-flaky.sh.

set -u

sha=$1
runs=$2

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

printf 'sha=%s\nruns=%s\n' "$sha" "$runs"
