#!/bin/sh
# Prints the tags a release's container image gets, one full reference per line:
#
#   gh release list ... | sh scripts/image-tags.sh <image> <tag>
#
# stdin is the tags of the published releases, one per line. The image gets X.Y.Z for the tag
# vX.Y.Z, and latest too when no release is newer, comparing versions as numbers. Lines that
# aren't vX.Y.Z are ignored. A tag that isn't vX.Y.Z prints why on stderr and exits 1. Run by
# .github/workflows/release-image.yml, and tested by crates/noos-cli/tests/cli/image.rs.

set -u

image=$1
tag=$2

if ! printf '%s\n' "$tag" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+'; then
    printf "tag is '%s'; it takes vX.Y.Z\n" "$tag" >&2
    exit 1
fi
version=${tag#v}

# The release being published counts too, in case the list doesn't have it yet.
newest=$({ cat; printf '%s\n' "$tag"; } |
    grep -Ex 'v[0-9]+\.[0-9]+\.[0-9]+' |
    sed 's/^v//' |
    sort -t. -k1,1n -k2,2n -k3,3n |
    tail -n 1)

printf '%s:%s\n' "$image" "$version"
if [ "$newest" = "$version" ]; then
    printf '%s:latest\n' "$image"
fi
