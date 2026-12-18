#!/bin/sh
# Checks the Gate workflow's inputs and says which platforms run:
#
#   sh scripts/gate-inputs.sh <sha> <platforms> <runners> <expect>
#
# <runners> is github, GitHub's own runners, or self-hosted, the owner's: macos and windows
# then run on runners labelled noos-gate, and linux stays on GitHub's (see docs/checks.md).
# <expect> is pass, or fail for tests that should fail: the test jobs then pass either way
# (see docs/checks.md).
#
# On success it prints `matrix=<JSON>` for $GITHUB_OUTPUT: the platforms to test, in the
# order linux, macos, windows, each with its runner. Otherwise it prints why on stderr and
# exits 1, at the first input that is wrong, in the order sha, platforms, runners, expect. Tested by
# scripts/test-gate-inputs.sh.

set -u

sha=$1
platforms=$2
runners=$3
expect=$4

case $sha in
    *[!0-9a-f]* | '') ok=false ;;
    *) [ "${#sha}" -eq 40 ] && ok=true || ok=false ;;
esac
if [ "$ok" = false ]; then
    printf "sha is '%s'; it takes a full 40-character lowercase commit hash\n" "$sha" >&2
    exit 1
fi

linux=false
macos=false
windows=false
bad=false
[ -n "$platforms" ] || bad=true
# A trailing comma would vanish in the split below: it counts as an empty name too.
case $platforms in *, | ,*) bad=true ;; esac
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
if [ "$bad" = true ]; then
    printf "platforms is '%s'; it takes a comma-separated list of linux, macos and windows, each at most once\n" \
        "$platforms" >&2
    exit 1
fi

case $runners in
    github)
        mac='"macos-latest"'
        win='"windows-latest"'
        ;;
    self-hosted)
        mac='["self-hosted","noos-gate","macOS","ARM64"]'
        win='["self-hosted","noos-gate","Windows","X64"]'
        ;;
    *)
        printf "runners is '%s'; it takes github or self-hosted\n" "$runners" >&2
        exit 1
        ;;
esac

case $expect in
    pass | fail) ;;
    *)
        printf "expect is '%s'; it takes pass or fail\n" "$expect" >&2
        exit 1
        ;;
esac

matrix=
[ "$linux" = true ] && matrix=$matrix'{"platform":"linux","os":"ubuntu-latest"},'
[ "$macos" = true ] && matrix=$matrix'{"platform":"macos","os":'$mac'},'
[ "$windows" = true ] && matrix=$matrix'{"platform":"windows","os":'$win'},'
printf 'matrix=[%s]\n' "${matrix%,}"
