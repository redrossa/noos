#!/bin/sh
# Checks the Gate workflow's inputs and says which platforms run:
#
#   sh scripts/gate-inputs.sh <sha> <platforms>
#
# On success it prints `matrix=<JSON>` for $GITHUB_OUTPUT: the platforms to test, in the
# order linux, macos, windows, each with its runner. Otherwise it prints why on stderr and
# exits 1. Tested by scripts/test-gate-inputs.sh.

set -u

sha=$1
platforms=$2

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

matrix=
[ "$linux" = true ] && matrix=$matrix'{"platform":"linux","os":"ubuntu-latest"},'
[ "$macos" = true ] && matrix=$matrix'{"platform":"macos","os":"macos-latest"},'
[ "$windows" = true ] && matrix=$matrix'{"platform":"windows","os":"windows-latest"},'
printf 'matrix=[%s]\n' "${matrix%,}"
