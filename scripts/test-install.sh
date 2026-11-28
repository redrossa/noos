#!/bin/sh
# Tests for install.sh.
#
#   sh scripts/test-install.sh
#
# Each case runs install.sh the way users do, `sh -s -- ARGS` with the script on stdin, in
# an empty environment whose PATH holds only a few base tools and the stubs the case asks
# for: uname, gh, curl, sha256sum and shasum. The release archives are made here, and the
# `noos` inside each one is a stub too. install.sh runs the noos it downloaded by its path,
# never a noos from PATH.
#
# Every case runs once per userland found here:
#   dash   /bin/sh with GNU tools (Debian and Ubuntu's sh)
#   bash   bash started as sh, so in POSIX mode (macOS's sh)
#   busybox  busybox's ash and busybox's own tools (Alpine)
#
# Some busybox builds (Ubuntu's) run their own applets before anything on PATH, so a stub
# uname or sha256sum is never reached. Under those, the cases that need one are skipped and
# counted, and the rest run with busybox's real uname, which needs a Linux x86_64 host.
#
# Last, when target/distrib holds a real archive for this machine (`dist build`), the real
# install.sh installs it through NOOS_TEST_ARCHIVE and the installed noos is run.

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
install_sh=$root/install.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-install.XXXXXX") || exit 1
e2e_noos=
e2e_home=

cleanup() {
    # A node the end-to-end test started and did not get to stop: its own NOOS_HOME, never
    # the user's.
    if [ -n "$e2e_noos" ] && [ -x "$e2e_noos" ] && [ -n "$e2e_home" ]; then
        "$ENV" -i NOOS_HOME="$e2e_home" NOOS_NETWORK=local "$e2e_noos" stop >/dev/null 2>&1
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

TARGETS="x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin"
LATEST=v1.2.3
OLDER=v1.0.0
TOKEN=github_pat_11TESTTOKEN_never_print_me
REPO_API=https://api.github.com/repos/redrossa/noos

# What install.sh may use besides the stubs: tools every Linux and macOS has. GNU tar needs
# xz for .tar.xz; busybox's tar and macOS's tar unpack it themselves.
BASE_TOOLS="awk cat chmod cp grep mkdir mktemp mv rm sed tar tr xz"

ENV=$(command -v env)
REAL_SHA256SUM=$(command -v sha256sum)

checks=0
failures=0
skipped=0
applets_first=no
profile=
case_name=

fail() {
    failures=$((failures + 1))
    printf 'FAIL [%s] %s: %s\n' "$profile" "$case_name" "$*" >&2
}

check() {
    checks=$((checks + 1))
}

# --- Stubs -----------------------------------------------------------------------------

stubs=$work/stubs
mkdir -p "$stubs"

cat >"$stubs/uname" <<'EOF'
#!/bin/sh
case $1 in
    -s) echo "$STUB_UNAME_S" ;;
    -m) echo "$STUB_UNAME_M" ;;
    *) echo "uname stub: unexpected $*" >&2; exit 1 ;;
esac
EOF

# gh: `auth status` answers STUB_GH_AUTH (0 = logged in); releases come from STUB_ASSETS/TAG.
cat >"$stubs/gh" <<'EOF'
#!/bin/sh
printf 'gh %s\n' "$*" >>"$STUB_LOG"
case "$1 $2" in
    "auth status") exit "${STUB_GH_AUTH:-0}" ;;
    "release view")
        shift 2
        tag=
        while [ $# -gt 0 ]; do
            case $1 in
                -R | --repo | --json | --jq | -q) shift ;;
                -*) ;;
                *) tag=$1 ;;
            esac
            shift
        done
        tag=${tag:-$STUB_LATEST}
        [ -d "$STUB_ASSETS/$tag" ] || { echo "release not found" >&2; exit 1; }
        echo "$tag"
        ;;
    "release download")
        shift 2
        tag= dir=. patterns=
        while [ $# -gt 0 ]; do
            case $1 in
                -R | --repo) shift ;;
                -p | --pattern) shift; patterns="$patterns $1" ;;
                -D | --dir) shift; dir=$1 ;;
                -*) ;;
                *) tag=$1 ;;
            esac
            shift
        done
        tag=${tag:-$STUB_LATEST}
        for pattern in $patterns; do
            [ -f "$STUB_ASSETS/$tag/$pattern" ] || {
                echo "no assets match the file pattern" >&2
                exit 1
            }
            cp "$STUB_ASSETS/$tag/$pattern" "$dir/"
        done
        ;;
    *) echo "gh stub: unexpected $*" >&2; exit 1 ;;
esac
EOF

# curl: answers GitHub API URLs from STUB_ASSETS/api, like the API does when the request
# carries `Authorization: Bearer STUB_TOKEN`. Asset downloads need
# `Accept: application/octet-stream`, without which the API answers with the asset's JSON.
cat >"$stubs/curl" <<'EOF'
#!/bin/sh
{
    printf curl
    for arg in "$@"; do printf ' %s' "$arg"; done
    printf '\n'
} >>"$STUB_LOG"
config= out= url= accept=
while [ $# -gt 0 ]; do
    case $1 in
        -K | --config)
            shift
            if [ "$1" = - ]; then config=$(cat); else config=$(cat "$1"); fi
            ;;
        -H | --header) shift; case $1 in "Accept: "*) accept=${1#Accept: } ;; esac ;;
        -o | --output) shift; out=$1 ;;
        --proto | -w | --write-out) shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
case $config in
    *"header = \"Authorization: Bearer $STUB_TOKEN\""*) ;;
    *) echo "curl: (22) The requested URL returned error: 401" >&2; exit 22 ;;
esac
path=${url#https://api.github.com/repos/redrossa/noos/}
if [ "$path" = "$url" ] || [ ! -f "$STUB_ASSETS/api/$path" ]; then
    echo "curl: (22) The requested URL returned error: 404" >&2
    exit 22
fi
file=$STUB_ASSETS/api/$path
case $path in
    releases/assets/*)
        [ "$accept" = application/octet-stream ] || file=$STUB_ASSETS/api/asset-metadata
        ;;
esac
if [ -n "$out" ]; then cp "$file" "$out"; else cat "$file"; fi
EOF

for sum in sha256sum shasum; do
    cat >"$stubs/$sum" <<'EOF'
#!/bin/sh
name=${0##*/}
printf '%s %s\n' "$name" "$*" >>"$STUB_LOG"
if [ "$name" = shasum ]; then
    [ "$1" = -a ] && [ "$2" = 256 ] || { echo "shasum stub: wanted -a 256" >&2; exit 1; }
    shift 2
fi
exec "$REAL_SHA256SUM" "$@"
EOF
done
chmod 755 "$stubs"/*

# --- Releases --------------------------------------------------------------------------

fixtures=$work/fixtures
mkdir -p "$fixtures/api/releases/tags" "$fixtures/api/releases/assets"
printf '{"id": 1, "name": "asset metadata, not the asset"}\n' >"$fixtures/api/asset-metadata"

# The noos in each archive: says its version and records every run, and `status` answers
# STUB_NODE: "running", "fail" to fail, and anything else is "not running". It also
# records whether STUB_WATCH, the noos being installed, was there yet when it was asked.
noos_stub() { # noos_stub VERSION TARGET
    cat <<EOF
#!/bin/sh
# target: $2
printf '%s %s\n' "\$0" "\$*" >>"\$STUB_LOG"
case \$1 in
    --version) echo "noos $1" ;;
    status)
        if [ -e "\${STUB_WATCH:-/nonexistent}" ]; then
            echo "status asked after the install" >>"\$STUB_LOG"
        else
            echo "status asked before the install" >>"\$STUB_LOG"
        fi
        case \${STUB_NODE:-} in
            running) echo running ;;
            fail) echo "noos: unexpected" >&2; exit 1 ;;
            *) echo "not running" ;;
        esac
        ;;
    stop) [ -z "\${STUB_STOP_FAILS:-}" ] || { echo "noos: the node did not stop" >&2; exit 1; } ;;
    start) ;;
    *) exit 2 ;;
esac
EOF
}

asset_json() { # asset_json ID NAME TAG
    cat <<EOF
    {
      "url": "$REPO_API/releases/assets/$1",
      "id": $1,
      "node_id": "RA_kwDOtest$1",
      "name": "$2",
      "label": "",
      "uploader": {
        "login": "github-actions[bot]",
        "id": 41898282,
        "type": "Bot",
        "site_admin": false
      },
      "content_type": "application/octet-stream",
      "state": "uploaded",
      "size": 1024,
      "download_count": 0,
      "browser_download_url": "https://github.com/redrossa/noos/releases/download/$3/$2"
    }
EOF
}

# A release as the API returns it, pretty-printed. The body quotes field names, an asset
# name, a tag, braces and escapes, which only a parser that knows strings gets past.
make_release() { # make_release TAG NUMBER
    tag=$1
    number=$2
    mkdir -p "$fixtures/$tag"
    assets=
    k=0
    for target in $TARGETS; do
        k=$((k + 1))
        name=noos-cli-$target.tar.xz
        stage=$work/stage/$tag
        mkdir -p "$stage/noos-cli-$target"
        noos_stub "${tag#v}" "$target" >"$stage/noos-cli-$target/noos"
        chmod 755 "$stage/noos-cli-$target/noos"
        (cd "$stage" && tar -cJf "$fixtures/$tag/$name" "noos-cli-$target") || exit 1
        hex=$("$REAL_SHA256SUM" <"$fixtures/$tag/$name" | cut -c1-64)
        printf '%s *%s\n' "$hex" "$name" >"$fixtures/$tag/$name.sha256"

        archive_id=$((number * 100 + k * 10 + 1))
        sum_id=$((number * 100 + k * 10 + 2))
        cp "$fixtures/$tag/$name" "$fixtures/api/releases/assets/$archive_id"
        cp "$fixtures/$tag/$name.sha256" "$fixtures/api/releases/assets/$sum_id"
        # Checksums first, as an API listing is free to order them.
        assets="$assets${assets:+,
}$(asset_json "$sum_id" "$name.sha256" "$tag"),
$(asset_json "$archive_id" "$name" "$tag")"
    done
    {
        printf '{\n'
        printf '  "url": "%s/releases/%s",\n' "$REPO_API" "$number"
        printf '  "id": %s,\n' "$number"
        printf '  "author": {\n    "login": "redrossa",\n    "id": 1\n  },\n'
        # shellcheck disable=SC1003 # JSON escapes, not shell ones
        printf '  "body": "%s",\n' 'Not fields: \"tag_name\": \"v6.6.6\", \"assets\": [{\"id\": 999, \"name\": \"noos-cli-x86_64-unknown-linux-musl.tar.xz\"}] } ] { [ C:\\noos\\'
        printf '  "tag_name": "%s",\n' "$tag"
        printf '  "target_commitish": "main",\n'
        printf '  "name": "%s",\n' "$tag"
        printf '  "draft": false,\n  "prerelease": false,\n'
        printf '  "assets": [\n%s\n  ],\n' "$assets"
        printf '  "reactions": {\n    "url": "%s/releases/%s/reactions",\n    "+1": 0\n  }\n' "$REPO_API" "$number"
        printf '}\n'
    } >"$fixtures/api/releases/tags/$tag"
}

make_release "$OLDER" 1
make_release "$LATEST" 2
cp "$fixtures/api/releases/tags/$LATEST" "$fixtures/api/releases/latest"

# --- Cases -----------------------------------------------------------------------------

# Base tools for the userland being tested, linked once per profile.
base=
link_base() { # link_base PROFILE
    base=$work/base-$1
    mkdir -p "$base"
    case $1 in
        busybox)
            for tool in sh $BASE_TOOLS; do ln -s "$(command -v busybox)" "$base/$tool"; done
            ;;
        *)
            for tool in $BASE_TOOLS; do ln -s "$(command -v "$tool")" "$base/$tool"; done
            case $1 in
                dash) ln -s "$(command -v dash)" "$base/sh" ;;
                bash) ln -s "$(command -v bash)" "$base/sh" ;;
            esac
            ;;
    esac
}

case_number=0
# A fresh case: Linux x86_64, gh logged in, no token, no node running, install dir not on
# PATH.
new_case() { # new_case NAME
    case_name=$1
    case_number=$((case_number + 1))
    C=$work/cases/$profile-$case_number
    mkdir -p "$C/bin" "$C/home" "$C/tmp"
    cp -R "$fixtures" "$C/assets"
    : >"$C/log"
    cp -P "$base"/* "$C/bin/"
    cp "$stubs/uname" "$stubs/gh" "$stubs/curl" "$stubs/sha256sum" "$C/bin/"
    case_path=$C/bin
    case_env="STUB_UNAME_S=Linux STUB_UNAME_M=x86_64"
    install_dir=$C/home/.local/bin
}

# Whether this profile can stub every TOOL. If not, the case is counted as skipped.
can_stub() {
    for tool; do
        if [ "$applets_first" = yes ] && busybox --list | grep -qx "$tool"; then
            skipped=$((skipped + 1))
            return 1
        fi
    done
}

with_env() { case_env="$case_env $*"; }
without() { for tool in "$@"; do rm -f "$C/bin/$tool"; done; }
with_stub() { for stub in "$@"; do cp "$stubs/$stub" "$C/bin/"; done; }

# Run install.sh as `... | sh -s -- ARGS`. Whatever happens: nothing on stdout, nothing
# left in TMPDIR, and the token in no output and no command line.
run_install() {
    # shellcheck disable=SC2086 # case_env is NAME=value words, and none has a space
    "$ENV" -i PATH="$case_path" HOME="$C/home" TMPDIR="$C/tmp" \
        STUB_LOG="$C/log" STUB_ASSETS="$C/assets" STUB_TOKEN="$TOKEN" \
        STUB_LATEST="$LATEST" REAL_SHA256SUM="$REAL_SHA256SUM" $case_env \
        "$C/bin/sh" -s -- "$@" <"$install_sh" >"$C/out" 2>"$C/err"
    rc=$?
    check
    [ ! -s "$C/out" ] || fail "printed on stdout: $(cat "$C/out")"
    [ -z "$(ls -A "$C/tmp")" ] || fail "left in TMPDIR: $(ls -A "$C/tmp")"
    ! grep -qF -- "$TOKEN" "$C/out" "$C/err" || fail "printed the token"
    ! grep -F -- "$TOKEN" "$C/log" >/dev/null || fail "put the token on a command line"
}

expect_rc() {
    check
    [ "$rc" -eq "$1" ] || fail "exit $rc, expected $1; stderr: $(cat "$C/err")"
}
expect_err() {
    check
    grep -qF -- "$1" "$C/err" || fail "stderr lacks '$1': $(cat "$C/err")"
}
expect_no_err() {
    check
    ! grep -qF -- "$1" "$C/err" || fail "stderr has '$1': $(cat "$C/err")"
}
expect_call() {
    check
    grep -qF -- "$1" "$C/log" || fail "no call '$1' in: $(cat "$C/log")"
}
expect_no_call() {
    check
    ! grep -qF -- "$1" "$C/log" || fail "unexpected call '$1' in: $(cat "$C/log")"
}
# The noos of release VERSION for TARGET is installed in DIR, and nothing else is there.
expect_installed() { # expect_installed VERSION TARGET [DIR]
    dir=${3:-$install_dir}
    check
    if [ ! -x "$dir/noos" ]; then
        fail "no executable $dir/noos; stderr: $(cat "$C/err")"
        return
    fi
    grep -qx "    --version) echo \"noos $1\" ;;" "$dir/noos" || fail "$dir/noos is not $1"
    grep -qx "# target: $2" "$dir/noos" || fail "$dir/noos is not for $2"
    [ "$(ls -A "$dir")" = noos ] || fail "$dir holds more than noos: $(ls -A "$dir")"
}
expect_nothing_installed() {
    check
    [ ! -e "$install_dir" ] || fail "created $install_dir: $(ls -A "$install_dir")"
}

t_targets() {
    for platform in \
        "Linux x86_64 x86_64-unknown-linux-musl" \
        "Linux aarch64 aarch64-unknown-linux-musl" \
        "Linux arm64 aarch64-unknown-linux-musl" \
        "Darwin arm64 aarch64-apple-darwin" \
        "Darwin x86_64 x86_64-apple-darwin"; do
        # shellcheck disable=SC2086 # three words
        set -- $platform
        [ "$1 $2" = "Linux x86_64" ] || can_stub uname || continue
        new_case "uname $1 $2 is $3"
        with_env "STUB_UNAME_S=$1" "STUB_UNAME_M=$2"
        run_install --dry-run
        expect_rc 0
        expect_err "target: $3"

        new_case "uname $1 $2 installs $3"
        with_env "STUB_UNAME_S=$1" "STUB_UNAME_M=$2"
        run_install
        expect_rc 0
        expect_call "-p noos-cli-$3.tar.xz -p noos-cli-$3.tar.xz.sha256"
        expect_installed 1.2.3 "$3"
    done
}

t_unsupported() {
    for platform in "Linux i686" "Linux armv7l" "FreeBSD amd64" "MINGW64_NT-10.0 x86_64"; do
        # shellcheck disable=SC2086 # two words
        set -- $platform
        can_stub uname || continue
        new_case "uname $1 $2 is unsupported"
        with_env "STUB_UNAME_S=$1" "STUB_UNAME_M=$2"
        run_install
        expect_rc 1
        expect_err "unsupported platform: $1 $2"
        expect_no_call "gh release"
        expect_nothing_installed
    done
}

t_gh_preferred() {
    new_case "gh is used even with a token"
    with_env "GITHUB_TOKEN=$TOKEN"
    run_install
    expect_rc 0
    expect_call "gh release view -R redrossa/noos"
    expect_call "gh release download v1.2.3 -R redrossa/noos"
    expect_no_call "curl"
    expect_installed 1.2.3 x86_64-unknown-linux-musl
}

t_token_without_gh() {
    new_case "the token is used when gh is missing"
    without gh
    with_env "GITHUB_TOKEN=$TOKEN"
    run_install
    expect_rc 0
    expect_call "curl"
    expect_call "$REPO_API/releases/latest"
    # x86_64-unknown-linux-musl is the first target: release 2, target 1.
    expect_call "$REPO_API/releases/assets/211"
    expect_call "$REPO_API/releases/assets/212"
    expect_no_call "assets/999"
    expect_no_call "assets/41898282"
    expect_installed 1.2.3 x86_64-unknown-linux-musl
}

t_token_when_gh_logged_out() {
    new_case "the token is used when gh is logged out"
    with_env "GITHUB_TOKEN=$TOKEN" STUB_GH_AUTH=1
    run_install
    expect_rc 0
    expect_call "gh auth status"
    expect_no_call "gh release"
    expect_call "$REPO_API/releases/assets/211"
    expect_installed 1.2.3 x86_64-unknown-linux-musl
}

t_token_compact_json() {
    new_case "the token path reads JSON on one line"
    without gh
    with_env "GITHUB_TOKEN=$TOKEN"
    latest=$C/assets/api/releases/latest
    sed 's/^ *//' "$latest" | tr -d '\n' >"$latest.compact"
    mv "$latest.compact" "$latest"
    run_install
    expect_rc 0
    expect_call "$REPO_API/releases/assets/211"
    expect_call "$REPO_API/releases/assets/212"
    expect_installed 1.2.3 x86_64-unknown-linux-musl
}

t_token_rejected() {
    new_case "a token the API refuses says what it needs"
    without gh
    with_env "GITHUB_TOKEN=not-$TOKEN"
    run_install
    expect_rc 1
    expect_err "Contents: read"
    expect_nothing_installed
}

t_neither() {
    new_case "no gh and no token is an error"
    without gh
    run_install
    expect_rc 1
    expect_err "gh auth login"
    expect_err "GITHUB_TOKEN"
    expect_err "Contents: read on redrossa/noos"
    expect_nothing_installed

    new_case "gh logged out and no token is an error"
    with_env STUB_GH_AUTH=1
    run_install
    expect_rc 1
    expect_err "gh is installed but not logged in"
    expect_err "Contents: read on redrossa/noos"
    expect_no_call "gh release"
    expect_nothing_installed
}

t_version() {
    new_case "NOOS_VERSION picks the release with gh"
    with_env "NOOS_VERSION=$OLDER"
    run_install
    expect_rc 0
    expect_call "gh release download v1.0.0"
    expect_no_call "gh release view"
    expect_installed 1.0.0 x86_64-unknown-linux-musl

    new_case "NOOS_VERSION picks the release with the token"
    without gh
    with_env "NOOS_VERSION=$OLDER" "GITHUB_TOKEN=$TOKEN"
    run_install
    expect_rc 0
    expect_call "$REPO_API/releases/tags/v1.0.0"
    expect_call "$REPO_API/releases/assets/111"
    expect_installed 1.0.0 x86_64-unknown-linux-musl

    for bad in 1.2.3 v1.2 v1.2.3.4 v1.2.x "v1.2.3;rm"; do
        new_case "NOOS_VERSION=$bad is refused"
        with_env "NOOS_VERSION=$bad"
        run_install
        expect_rc 1
        expect_err "NOOS_VERSION"
        expect_no_call "gh release"
        expect_nothing_installed
    done

    new_case "a release that does not exist"
    without gh
    with_env NOOS_VERSION=v9.9.9 "GITHUB_TOKEN=$TOKEN"
    run_install
    expect_rc 1
    expect_err "v9.9.9"
    expect_nothing_installed

    new_case "a release without this platform's archive"
    without gh
    with_env "GITHUB_TOKEN=$TOKEN"
    sed 's/noos-cli-x86_64-unknown-linux-musl/noos-cli-renamed/' "$C/assets/api/releases/latest" \
        >"$C/assets/latest" && mv "$C/assets/latest" "$C/assets/api/releases/latest"
    run_install
    expect_rc 1
    expect_err "has no noos-cli-x86_64-unknown-linux-musl.tar.xz"
    expect_no_call "assets/"
    expect_nothing_installed
}

t_checksum() {
    new_case "a checksum mismatch installs nothing"
    sum=$C/assets/$LATEST/noos-cli-x86_64-unknown-linux-musl.tar.xz.sha256
    printf '%064d *noos-cli-x86_64-unknown-linux-musl.tar.xz\n' 0 >"$sum"
    run_install
    expect_rc 1
    expect_err "checksum"
    expect_nothing_installed
    expect_no_call "/noos --version"
    expect_no_call "noos status"

    new_case "a checksum mismatch leaves an installed noos alone"
    printf '%064d *noos-cli-x86_64-unknown-linux-musl.tar.xz\n' 0 \
        >"$C/assets/$LATEST/noos-cli-x86_64-unknown-linux-musl.tar.xz.sha256"
    mkdir -p "$install_dir"
    echo old >"$install_dir/noos"
    run_install
    expect_rc 1
    check
    [ "$(cat "$install_dir/noos")" = old ] || fail "replaced the installed noos"
    [ "$(ls -A "$install_dir")" = noos ] || fail "left files: $(ls -A "$install_dir")"

    can_stub uname sha256sum || return

    new_case "the checksum uses sha256sum"
    run_install
    expect_rc 0
    expect_call "sha256sum "
    expect_no_call "shasum"

    new_case "macOS checks with shasum -a 256"
    without sha256sum
    with_stub shasum
    with_env STUB_UNAME_S=Darwin STUB_UNAME_M=x86_64
    run_install
    expect_rc 0
    expect_call "shasum -a 256 "
    expect_installed 1.2.3 x86_64-apple-darwin

    new_case "a mismatch through shasum installs nothing"
    without sha256sum
    with_stub shasum
    with_env STUB_UNAME_S=Darwin STUB_UNAME_M=arm64
    printf '%064d *noos-cli-aarch64-apple-darwin.tar.xz\n' 0 \
        >"$C/assets/$LATEST/noos-cli-aarch64-apple-darwin.tar.xz.sha256"
    run_install
    expect_rc 1
    expect_err "checksum"
    expect_nothing_installed
}

t_install_dir() {
    new_case "NOOS_INSTALL_DIR is created and used"
    install_dir=$C/opt/noos/bin
    with_env "NOOS_INSTALL_DIR=$install_dir"
    run_install
    expect_rc 0
    expect_installed 1.2.3 x86_64-unknown-linux-musl
    check
    [ ! -e "$C/home/.local" ] || fail "also wrote to ~/.local"

    new_case "an older noos is replaced"
    mkdir -p "$install_dir"
    echo old >"$install_dir/noos"
    run_install
    expect_rc 0
    expect_installed 1.2.3 x86_64-unknown-linux-musl
}

t_path_hint() {
    new_case "the default dir off PATH gets the line to add"
    run_install
    expect_rc 0
    # shellcheck disable=SC2016 # the line, as the user should paste it
    expect_err 'export PATH="$HOME/.local/bin:$PATH"'
    expect_no_err ".zshrc"

    if can_stub uname; then
        new_case "on macOS the hint names ~/.zshrc"
    with_env STUB_UNAME_S=Darwin STUB_UNAME_M=arm64
    run_install
    expect_rc 0
    # shellcheck disable=SC2016 # the line, as the user should paste it
    expect_err 'export PATH="$HOME/.local/bin:$PATH"'
    # shellcheck disable=SC2088 # the file's name, as the hint spells it
    expect_err "~/.zshrc"
    fi

    new_case "another dir off PATH gets its own line"
    install_dir=$C/opt/bin
    with_env "NOOS_INSTALL_DIR=$install_dir"
    run_install
    expect_rc 0
    # shellcheck disable=SC2016 # $PATH as the user should paste it
    expect_err "export PATH=\"$install_dir:\$PATH\""

    new_case "a dir on PATH gets no hint"
    case_path=$C/bin:$install_dir
    run_install
    expect_rc 0
    expect_no_err "export PATH"
}

t_restart() {
    new_case "a running node is restarted on the new noos"
    with_env STUB_NODE=running "STUB_WATCH=$install_dir/noos"
    run_install
    expect_rc 0
    expect_installed 1.2.3 x86_64-unknown-linux-musl
    expect_call "noos status"
    check
    calls=$(grep -F "$install_dir/noos" "$C/log")
    [ "$calls" = "$install_dir/noos stop
$install_dir/noos start" ] || fail "the installed noos ran: $calls"
    # The node is asked about before anything is installed.
    expect_call "status asked before the install"
    expect_err "restarted"

    new_case "no running node is left alone"
    with_env STUB_NODE=stopped
    run_install
    expect_rc 0
    expect_call "noos status"
    expect_no_call " stop"
    expect_no_call " start"
    expect_no_err "restart"

    new_case "a node that cannot be asked is left alone, with a hint"
    with_env STUB_NODE=fail
    run_install
    expect_rc 0
    expect_installed 1.2.3 x86_64-unknown-linux-musl
    expect_no_call " stop"
    expect_no_call " start"
    expect_err "noos stop && noos start"

    new_case "a node that does not stop is an error after the install"
    with_env STUB_NODE=running STUB_STOP_FAILS=1
    run_install
    expect_rc 1
    expect_installed 1.2.3 x86_64-unknown-linux-musl
    expect_no_call " start"
    expect_err "noos stop && noos start"
}

t_dry_run() {
    new_case "--dry-run with gh changes nothing"
    with_env STUB_NODE=running
    run_install --dry-run
    expect_rc 0
    expect_err "target: x86_64-unknown-linux-musl"
    expect_err "version: v1.2.3"
    expect_err "download: gh"
    expect_err "install: $install_dir/noos"
    expect_no_call "gh release download"
    expect_no_call "/noos --version"
    expect_no_call "noos status"
    expect_nothing_installed

    new_case "--dry-run with the token changes nothing"
    without gh
    with_env "GITHUB_TOKEN=$TOKEN" "NOOS_VERSION=$OLDER"
    run_install --dry-run
    expect_rc 0
    expect_err "version: v1.0.0"
    expect_err "download: GitHub API with GITHUB_TOKEN"
    expect_no_call "assets/"
    expect_nothing_installed

    new_case "--dry-run with neither still fails"
    without gh
    run_install --dry-run
    expect_rc 1
    expect_err "GITHUB_TOKEN"
}

t_arguments() {
    new_case "an unknown argument is an error"
    run_install --bogus
    expect_rc 1
    expect_err "unknown argument: --bogus"
    expect_no_call "gh"
    expect_nothing_installed

    new_case "--help explains and changes nothing"
    run_install --help
    expect_rc 0
    expect_err "--dry-run"
    expect_err "NOOS_VERSION"
    expect_err "NOOS_INSTALL_DIR"
    expect_no_call "gh"
    expect_nothing_installed
}

t_test_archive() {
    new_case "NOOS_TEST_ARCHIVE installs a local archive"
    without gh curl
    with_env "NOOS_TEST_ARCHIVE=$C/assets/$OLDER/noos-cli-x86_64-unknown-linux-musl.tar.xz"
    run_install
    expect_rc 0
    expect_installed 1.0.0 x86_64-unknown-linux-musl

    new_case "NOOS_TEST_ARCHIVE must be this platform's"
    with_env "NOOS_TEST_ARCHIVE=$C/assets/$OLDER/noos-cli-aarch64-apple-darwin.tar.xz"
    run_install
    expect_rc 1
    expect_err "noos-cli-x86_64-unknown-linux-musl.tar.xz"
    expect_nothing_installed
}

TESTS="t_targets t_unsupported t_gh_preferred t_token_without_gh t_token_when_gh_logged_out
t_token_compact_json t_token_rejected t_neither t_version t_checksum t_install_dir t_path_hint
t_restart t_dry_run t_arguments t_test_archive"

for profile in dash bash busybox; do
    if ! command -v "$profile" >/dev/null 2>&1; then
        printf 'skip [%s]: not installed\n' "$profile" >&2
        continue
    fi
    applets_first=no
    if [ "$profile" = busybox ] && busybox sh -c 'PATH=/nonexistent; uname' >/dev/null 2>&1; then
        applets_first=yes
        if [ "$(uname -s) $(uname -m)" != "Linux x86_64" ]; then
            printf 'skip [busybox]: it runs its own uname, and this is not Linux x86_64\n' >&2
            continue
        fi
    fi
    link_base "$profile"
    for test in $TESTS; do "$test"; done
done

# --- The README ------------------------------------------------------------------------

# The commands install.sh's header gives, one per line: `\` line breaks joined and runs
# of spaces squeezed, so the README may wrap them differently.
commands() { # commands FILE PREFIX: lines starting with PREFIX, the prefix removed
    sed -n "s/^$2//p" "$1" | awk '
        { sub(/[ \t]+$/, "") }
        /\\$/ { line = line substr($0, 1, length($0) - 1) " "; next }
        {
            line = line $0
            gsub(/[ \t]+/, " ", line); sub(/^ /, "", line)
            print line; line = ""
        }
    '
}
profile=readme
case_name="README.md's install commands are install.sh's"
header=$(sed -n '2,/^[^#]/p' "$install_sh" | commands /dev/stdin '#   ')
readme=$(commands "$root/README.md" '')
check
[ -n "$header" ] || fail "install.sh's header gives no commands"
printf '%s\n' "$header" | while IFS= read -r command; do
    printf '%s\n' "$readme" | grep -qxF -- "$command" || {
        echo "FAIL [readme] README.md lacks: $command" >&2
        exit 1
    }
done || fail "see above"

# --- End to end ------------------------------------------------------------------------

e2e() {
    case "$(uname -s) $(uname -m)" in
        "Linux x86_64") target=x86_64-unknown-linux-musl ;;
        "Linux aarch64") target=aarch64-unknown-linux-musl ;;
        "Darwin arm64") target=aarch64-apple-darwin ;;
        "Darwin x86_64") target=x86_64-apple-darwin ;;
        *) return ;;
    esac
    archive=$root/target/distrib/noos-cli-$target.tar.xz
    profile=e2e
    case_name="the real $target archive"
    if [ ! -f "$archive" ]; then
        printf 'skip [e2e]: no %s (mise x -- dist build --artifacts=local --target=%s)\n' \
            "$archive" "$target" >&2
        return
    fi

    E=$work/e2e
    e2e_home=$E/noos
    mkdir -p "$E/home" "$E/tmp"
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
    real() { # install.sh with the real tools, into $E, never the user's node
        "$ENV" -i PATH="$PATH" HOME="$E/home" TMPDIR="$E/tmp" NOOS_HOME="$e2e_home" \
            NOOS_NETWORK=local NOOS_INSTALL_DIR="$E/bin" NOOS_TEST_ARCHIVE="$archive" \
            sh -s <"$install_sh" 2>"$E/err"
    }
    in_e2e() { "$ENV" -i HOME="$E/home" NOOS_HOME="$e2e_home" NOOS_NETWORK=local "$@"; }

    check
    real || fail "install failed: $(cat "$E/err")"
    e2e_noos=$E/bin/noos
    check
    [ "$(in_e2e "$e2e_noos" --version)" = "noos $version" ] ||
        fail "installed noos --version: $(in_e2e "$e2e_noos" --version 2>&1)"
    check
    [ -z "$(ls -A "$E/tmp")" ] || fail "left in TMPDIR: $(ls -A "$E/tmp")"

    # An upgrade over a running node restarts it: a new process, still running after.
    in_e2e "$e2e_noos" start
    before=$(pgrep -f "^$e2e_noos start --foreground")
    check
    real || fail "reinstall failed: $(cat "$E/err")"
    grep -qF restarted "$E/err" || fail "no restart: $(cat "$E/err")"
    after=$(pgrep -f "^$e2e_noos start --foreground")
    check
    [ "$(in_e2e "$e2e_noos" status)" = running ] || fail "no node after the restart"
    [ -n "$before" ] && [ -n "$after" ] && [ "$before" != "$after" ] ||
        fail "the node was not restarted: before '$before', after '$after'"

    in_e2e "$e2e_noos" stop
    check
    [ "$(in_e2e "$e2e_noos" status)" = "not running" ] || fail "the node did not stop"
    e2e_noos=
}
e2e

printf '%s checks, %s failed, %s cases skipped\n' "$checks" "$failures" "$skipped" >&2
[ "$failures" -eq 0 ]
