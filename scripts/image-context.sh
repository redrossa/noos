#!/bin/sh
# Lays out the container image's build context from a release's Linux archives:
#
#   sh scripts/image-context.sh <archives> <context>
#
# <context>/amd64/noos is the noos in <archives>/noos-cli-x86_64-unknown-linux-musl.tar.xz,
# and <context>/arm64/noos the one in noos-cli-aarch64-unknown-linux-musl.tar.xz, byte for
# byte. The repo root's Dockerfile copies the one for the platform it builds. If an archive is
# missing or unreadable, it prints why on stderr, exits 1 and leaves no <context>. Run by the
# image jobs in .github/workflows/ci.yml and release-image.yml, and tested by
# crates/noos-cli/tests/cli/image.rs.

set -u

archives=$1
context=$2

for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
    if [ ! -f "$archives/noos-cli-$target.tar.xz" ]; then
        printf 'no %s\n' "$archives/noos-cli-$target.tar.xz" >&2
        exit 1
    fi
done

if [ -e "$context" ]; then
    printf '%s already exists\n' "$context" >&2
    exit 1
fi

for pair in amd64:x86_64-unknown-linux-musl arm64:aarch64-unknown-linux-musl; do
    arch=${pair%%:*}
    target=${pair#*:}
    if ! { mkdir -p "$context/$arch" &&
        tar -xJOf "$archives/noos-cli-$target.tar.xz" "noos-cli-$target/noos" \
            >"$context/$arch/noos" 2>/dev/null &&
        chmod 0755 "$context/$arch/noos"; }; then
        rm -rf "$context"
        printf 'could not take noos out of %s\n' "$archives/noos-cli-$target.tar.xz" >&2
        exit 1
    fi
done
