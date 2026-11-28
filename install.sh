#!/bin/sh
# Install noos from a release of redrossa/noos, a private GitHub repo.
#
#   gh api repos/redrossa/noos/contents/install.sh -H "Accept: application/vnd.github.raw" | sh
#
#   curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" \
#     -H "Accept: application/vnd.github.raw" \
#     https://api.github.com/repos/redrossa/noos/contents/install.sh | sh
#
# Options go after `sh -s --`, as in `... | sh -s -- --dry-run`. Run with `--help` for
# them and for the environment variables.
#
# Downloads use gh when it is installed and logged in, and otherwise GITHUB_TOKEN with
# the GitHub API. The archive's sha256 is checked before anything is installed. A node
# that was running is restarted on the new noos, and no node is started otherwise.
#
# Plain POSIX sh: it runs under dash, bash, busybox (Alpine) and macOS's sh. Everything is
# inside main, which runs on the last line, so a download cut short runs nothing.

usage() {
    cat >&2 <<'EOF'
Install noos from the latest release of redrossa/noos.

Usage: ... | sh -s -- [OPTIONS]

Options:
  --dry-run   Print the target, version, download method and install path, and change
              nothing
  -h, --help  Print this help

Environment:
  NOOS_VERSION       The release to install, as vX.Y.Z (default: the latest)
  NOOS_INSTALL_DIR   Where to install noos (default: $HOME/.local/bin)
  GITHUB_TOKEN       Used when gh is missing or logged out: a fine-grained token with
                     Contents: read on redrossa/noos
  NOOS_TEST_ARCHIVE  For tests only: install this local noos-cli-<target>.tar.xz, with
                     its .sha256 beside it, instead of downloading a release
EOF
}

REPO=redrossa/noos
API=https://api.github.com/repos/$REPO

say() {
    printf 'noos-install: %s\n' "$*" >&2
}

die() {
    say "error: $*"
    exit 1
}

# Removed on exit, whatever the reason: the download dir, and a half-installed copy.
tmp=
staged=
cleanup() {
    if [ -n "$staged" ]; then rm -f "$staged"; fi
    if [ -n "$tmp" ]; then rm -rf "$tmp"; fi
}

# The release build for this machine, from uname.
detect_target() {
    os=$(uname -s) || die "could not run uname"
    arch=$(uname -m) || die "could not run uname"
    case "$os $arch" in
        "Linux x86_64") target=x86_64-unknown-linux-musl ;;
        "Linux aarch64" | "Linux arm64") target=aarch64-unknown-linux-musl ;;
        "Darwin arm64") target=aarch64-apple-darwin ;;
        "Darwin x86_64") target=x86_64-apple-darwin ;;
        *)
            die "unsupported platform: $os $arch. Releases are built for Linux on x86_64 and \
aarch64, and macOS on arm64 and x86_64."
            ;;
    esac
}

# Whether $1 is a release tag: vX.Y.Z, digits only.
is_version() {
    case $1 in
        v*.*.*) ;;
        *) return 1 ;;
    esac
    numbers=${1#v}
    case $numbers in
        *[!0-9.]* | .* | *. | *..* | *.*.*.*) return 1 ;;
    esac
    return 0
}

# curl against the GitHub API with GITHUB_TOKEN: github_curl ACCEPT URL [CURL_ARGS...].
#
# The token goes to curl as a config file on its stdin, so it is on no command line that
# `ps` shows. curl drops the Authorization header when an asset download redirects to
# another host, which is what that host wants.
github_curl() {
    accept=$1
    url=$2
    shift 2
    printf 'header = "Authorization: Bearer %s"\n' "$GITHUB_TOKEN" |
        curl -fsSL --proto '=https' --tlsv1.2 -K - \
            -H "Accept: $accept" -H "X-GitHub-Api-Version: 2022-11-28" "$@" "$url"
}

# JSON on stdin as `PATH<tab>VALUE` lines, one per string, number or literal at most
# three levels down: `tag_name`, `assets.0.id`, `assets.0.name`, and so on. Strings keep
# their escapes.
#
# A tokenizer rather than a pattern, because a release's body is free text that can say
# `"name": "noos-cli-..."` itself, and an asset's `uploader` has an `id` of its own. Only
# paths tell those apart, and only a reader that knows where strings end has paths.
json_paths() {
    awk '
        function path(   k, p) {
            p = ""
            for (k = 1; k <= d; k++)
                p = p (k > 1 ? "." : "") (type[k] == "o" ? key[k] : idx[k])
            return p
        }
        function value(v) {
            if (d <= 3) printf "%s\t%s\n", path(), v
        }
        { s = s $0 "\n" }
        END {
            n = length(s); i = 1; d = 0
            while (i <= n) {
                c = substr(s, i, 1)
                if (c == "\"") {
                    j = i + 1; str = ""
                    while (1) {
                        rest = substr(s, j)
                        if (!match(rest, /["\\]/)) exit 1
                        str = str substr(rest, 1, RSTART - 1)
                        if (substr(rest, RSTART, 1) == "\"") { j += RSTART; break }
                        str = str substr(rest, RSTART, 2); j += RSTART + 1
                    }
                    i = j
                    if (d > 0 && type[d] == "o" && want_key[d]) key[d] = str
                    else value(str)
                    continue
                }
                if (c == "{") { d++; type[d] = "o"; want_key[d] = 1; key[d] = "" }
                else if (c == "[") { d++; type[d] = "a"; idx[d] = 0 }
                else if (c == "}" || c == "]") d--
                else if (c == ",") { if (type[d] == "o") want_key[d] = 1; else idx[d]++ }
                else if (c == ":") want_key[d] = 0
                else if (c != " " && c != "\t" && c != "\n" && c != "\r") {
                    rest = substr(s, i)
                    match(rest, /^[^],} \t\r\n]+/)
                    value(substr(rest, 1, RLENGTH)); i += RLENGTH; continue
                }
                i++
            }
        }
    '
}

# The release's tag, from the paths json_paths printed.
release_tag() {
    printf '%s\n' "$release_paths" | awk -F '\t' '$1 == "tag_name" { print $2; exit }'
}

# The ID of the release asset named $1, or nothing.
asset_id() {
    printf '%s\n' "$release_paths" | awk -F '\t' -v want="$1" '
        $1 ~ /^assets\.[0-9]+\.name$/ { split($1, p, "."); name[p[2]] = $2 }
        $1 ~ /^assets\.[0-9]+\.id$/ { split($1, p, "."); id[p[2]] = $2 }
        END { for (i in name) if (name[i] == want) { print id[i]; exit } }
    '
}

# How to download, in order: a local archive for tests, gh, then the token.
choose_method() {
    if [ -n "${NOOS_TEST_ARCHIVE:-}" ]; then
        method=local
        method_text="local archive $NOOS_TEST_ARCHIVE (NOOS_TEST_ARCHIVE, for tests only)"
        return
    fi

    gh_state=missing
    if command -v gh >/dev/null 2>&1; then
        gh_state=logged-out
        if gh auth status --hostname github.com >/dev/null 2>&1 </dev/null; then
            method=gh
            method_text="gh release download (gh is logged in)"
            return
        fi
    fi

    if [ -n "${GITHUB_TOKEN:-}" ]; then
        method=token
        method_text="GitHub API with GITHUB_TOKEN"
        return
    fi

    case $gh_state in
        missing) why="gh is not installed and GITHUB_TOKEN is not set" ;;
        *) why="gh is installed but not logged in, and GITHUB_TOKEN is not set" ;;
    esac
    die "cannot download from the private repo $REPO: $why. Either:
  - install gh (https://cli.github.com) and run: gh auth login
  - or set GITHUB_TOKEN to a fine-grained token with Contents: read on $REPO"
}

# The release to install: NOOS_VERSION, or the latest. With the token, this also reads
# the release's assets, which the download needs next.
resolve_version() {
    case $method in
        local)
            version=${version:-"(from the local archive)"}
            ;;
        gh)
            if [ -z "$version" ]; then
                version=$(gh release view -R "$REPO" --json tagName --jq .tagName </dev/null) ||
                    die "gh could not find the latest release of $REPO"
            fi
            ;;
        token)
            if [ -n "$version" ]; then
                release_url=$API/releases/tags/$version
                which="release $version"
            else
                release_url=$API/releases/latest
                which="the latest release"
            fi
            release_json=$(github_curl application/vnd.github+json "$release_url") ||
                die "could not read $which of $REPO. Check that it exists and that \
GITHUB_TOKEN is a token with Contents: read on $REPO."
            release_paths=$(printf '%s\n' "$release_json" | json_paths) ||
                die "could not read the GitHub API's answer about $which"
            version=$(release_tag)
            ;;
    esac

    if [ "$method" != local ] && ! is_version "$version"; then
        die "the release's tag is '$version', not vX.Y.Z"
    fi
}

# The archive and its .sha256, into $tmp.
download() {
    case $method in
        local)
            [ "${NOOS_TEST_ARCHIVE##*/}" = "$archive" ] ||
                die "NOOS_TEST_ARCHIVE is $NOOS_TEST_ARCHIVE, and this machine needs $archive"
            if ! cp "$NOOS_TEST_ARCHIVE" "$tmp/$archive" ||
                ! cp "$NOOS_TEST_ARCHIVE.sha256" "$tmp/$archive.sha256"; then
                die "could not copy $NOOS_TEST_ARCHIVE and its .sha256"
            fi
            ;;
        gh)
            gh release download "$version" -R "$REPO" -p "$archive" -p "$archive.sha256" \
                -D "$tmp" </dev/null ||
                die "gh could not download $archive from release $version of $REPO"
            ;;
        token)
            for name in "$archive" "$archive.sha256"; do
                id=$(asset_id "$name")
                case $id in
                    '' | *[!0-9]*) die "release $version of $REPO has no $name" ;;
                esac
                github_curl application/octet-stream "$API/releases/assets/$id" \
                    -o "$tmp/$name" || die "could not download $name from release $version"
            done
            ;;
    esac

    [ -f "$tmp/$archive" ] && [ -f "$tmp/$archive.sha256" ] ||
        die "the download did not produce $archive and $archive.sha256"
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi
}

# The archive's sha256 against the one published beside it. Nothing is installed yet.
verify() {
    command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 ||
        die "needs sha256sum or shasum to check the download"

    expected=$(awk 'NR == 1 { print tolower($1) }' "$tmp/$archive.sha256")
    actual=$(sha256_of "$tmp/$archive" | awk '{ print tolower($1) }')
    case $expected in
        '' | *[!0-9a-f]*) die "$archive.sha256 holds no sha256" ;;
    esac
    [ "${#expected}" -eq 64 ] || die "$archive.sha256 holds no sha256"
    [ "$actual" = "$expected" ] ||
        die "checksum mismatch for $archive: expected $expected, got $actual. Nothing was \
installed."
}

main() {
    dry_run=no
    for arg in "$@"; do
        case $arg in
            --dry-run) dry_run=yes ;;
            -h | --help)
                usage
                exit 0
                ;;
            *) die "unknown argument: $arg (see --help)" ;;
        esac
    done

    version=${NOOS_VERSION:-}
    if [ -n "$version" ] && ! is_version "$version"; then
        die "NOOS_VERSION is '$version'; it takes a release tag such as v1.2.3"
    fi

    if [ -n "${NOOS_INSTALL_DIR:-}" ]; then
        dir=$NOOS_INSTALL_DIR
    else
        [ -n "${HOME:-}" ] || die "HOME is not set; set NOOS_INSTALL_DIR"
        dir=$HOME/.local/bin
    fi

    detect_target
    archive=noos-cli-$target.tar.xz
    choose_method
    resolve_version

    if [ "$dry_run" = yes ]; then
        say "dry run: nothing is downloaded or changed"
        say "  target: $target"
        say "  version: $version"
        say "  download: $method_text"
        say "  install: $dir/noos"
        exit 0
    fi

    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/noos-install.XXXXXX") ||
        die "could not make a temporary directory"

    say "downloading noos $version for $target"
    download
    verify

    tar -xJf "$tmp/$archive" -C "$tmp" </dev/null ||
        die "could not unpack $archive (tar needs xz support)"
    new=$tmp/noos-cli-$target/noos
    [ -f "$new" ] || die "$archive holds no noos-cli-$target/noos"
    new_version=$("$new" --version </dev/null) ||
        die "the downloaded noos does not run on this machine"

    # Whether to restart, asked before anything changes, of the new noos, which is the
    # one sure to have `noos status`. It answers from the node's lock, which goes with the
    # node's process: a killed node's socket file is not a running node.
    node=$("$new" status </dev/null 2>/dev/null) || node=unknown

    mkdir -p "$dir" || die "could not create $dir"
    [ ! -d "$dir/noos" ] || die "$dir/noos is a directory"
    # A copy beside the old noos, then a rename over it: the old one is whole until the
    # new one is, and a node running the old one keeps its file.
    staged=$dir/.noos.install.$$
    if ! cp "$new" "$staged" || ! chmod 755 "$staged" || ! mv -f "$staged" "$dir/noos"; then
        die "could not install $dir/noos"
    fi
    staged=
    say "installed $new_version to $dir/noos"

    case ":${PATH:-}:" in
        *":$dir:"*) ;;
        *)
            if [ -n "${HOME:-}" ] && [ "$dir" = "$HOME/.local/bin" ]; then
                # shellcheck disable=SC2016 # the line as the user pastes it
                line='export PATH="$HOME/.local/bin:$PATH"'
            else
                # shellcheck disable=SC2016 # $PATH as the user pastes it
                line='export PATH="'$dir':$PATH"'
            fi
            # shellcheck disable=SC2088 # file names for the user to read, not paths here
            case $os in
                Darwin) where="~/.zshrc" ;;
                *) where="your shell's startup file, such as ~/.bashrc or ~/.profile" ;;
            esac
            say "$dir is not on your PATH. Add this line to $where, then open a new terminal:"
            printf '  %s\n' "$line" >&2
            ;;
    esac

    case $node in
        running)
            "$dir/noos" stop </dev/null >&2 ||
                die "could not stop the running node. Restart it with: noos stop && noos start"
            "$dir/noos" start </dev/null >&2 ||
                die "stopped the old node, but the new one did not start. Run: noos start"
            say "restarted the running node on $new_version"
            ;;
        "not running") ;;
        *)
            say "could not tell whether a node is running. If one is, restart it on the new \
version with: noos stop && noos start"
            ;;
    esac
}

main "$@"
