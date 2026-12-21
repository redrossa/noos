#!/bin/sh
# Checks the Flaky workflow's inputs, from a checkout with the repository's history:
#
#   sh scripts/flaky-inputs.sh <sha> <runs> <runners> <platforms> <tests>
#
# <runners> is github, GitHub's own runners, or self-hosted: macos then runs on the owner's
# runner labelled noos-gate, and linux and windows stay on GitHub's (see docs/checks.md).
# <platforms> is a comma-separated list of linux, macos and windows, each at most once, or
# empty for all three. <tests> is empty, for the whole suite, or test names separated by single
# spaces, each of letters, digits and _, in parts joined by ::.
#
# On success it prints `sha=<sha>`, `runs=<runs>`, `tests=<tests>` and `matrix=<JSON>`, the
# platforms to run in the order linux, macos, windows, each with its runner, for
# $GITHUB_OUTPUT. Otherwise it prints why on stderr and exits 1, at the first input that is
# wrong, in the order sha, runs, runners, platforms, tests. Tested by scripts/test-flaky.sh.

set -u

sha=$1
runs=$2
runners=$3
platforms=$4
tests=$5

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

linux=false
macos=false
windows=false
bad=false
case $platforms in
    '') linux=true macos=true windows=true ;;
    # A trailing comma would vanish in the split below: it counts as an empty name too.
    *, | ,*) bad=true ;;
    *)
        old_ifs=$IFS
        IFS=,
        for platform in $platforms; do
            case $platform in
                linux) [ "$linux" = false ] && linux=true || bad=true ;;
                macos) [ "$macos" = false ] && macos=true || bad=true ;;
                windows) [ "$windows" = false ] && windows=true || bad=true ;;
                *) bad=true ;;
            esac
        done
        IFS=$old_ifs
        ;;
esac
if [ "$bad" = true ]; then
    printf "platforms is '%s'; it takes a comma-separated list of linux, macos and windows, each at most once\n" \
        "$platforms" >&2
    exit 1
fi

# Each name on a line of its own: a name that isn't one, or an empty one from a space too
# many, fails the whole value. The value is then safe to split on spaces in a shell.
name='[A-Za-z0-9_][A-Za-z0-9_]*\(::[A-Za-z0-9_][A-Za-z0-9_]*\)*'
nl='
'
case $tests in
    '') ok=true ;;
    ' '* | *' ' | *'  '* | *"$nl"*) ok=false ;;
    *)
        if printf '%s\n' "$tests" | tr ' ' '\n' | grep -qv "^$name\$"; then ok=false; else ok=true; fi
        ;;
esac
if [ "$ok" = false ]; then
    printf "tests is '%s'; it takes test names of letters, digits, _ and ::, separated by single spaces\n" "$tests" >&2
    exit 1
fi

matrix=
[ "$linux" = true ] && matrix=$matrix'{"platform":"linux","os":"ubuntu-latest"},'
[ "$macos" = true ] && matrix=$matrix'{"platform":"macos","os":'$mac'},'
[ "$windows" = true ] && matrix=$matrix'{"platform":"windows","os":"windows-latest"},'
printf 'sha=%s\nruns=%s\ntests=%s\nmatrix=[%s]\n' "$sha" "$runs" "$tests" "${matrix%,}"
