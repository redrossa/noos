#!/bin/sh
# Tests for checks.sh.
#
#   sh scripts/test-checks.sh
#
# checks.sh runs in a scratch copy of the repo, where scripts/test-install.sh is a stub, with
# stub cargo, rumdl, shellcheck, dist and jscpd first on PATH. Each stub logs its call and exits
# with the code the case asks for. The list of checks must also match docs/checks.md's.

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-checks.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT

failures=0
total=0

check() {
    total=$((total + 1))
    if [ "$2" = "$3" ]; then return; fi
    failures=$((failures + 1))
    printf 'FAIL: %s\n  expected: %s\n  got:      %s\n' "$1" "$3" "$2"
}

# The commands in the first code block of docs/checks.md, without comments.
# shellcheck disable=SC2016 # The backticks are Markdown's, not the shell's.
expected=$(sed -n '/^# Checks$/,/^## /p' "$root/docs/checks.md" |
    awk '/^```sh$/ { inside = 1; next } /^```$/ && inside { exit } inside' |
    sed 's/[[:space:]]*#.*$//' | sed '/^$/d')

# A scratch repo: the real checks.sh, a stub test-install.sh, and stubs on PATH. A stub
# fails when its whole command line is in $work/fail.
mkdir -p "$work/repo/scripts" "$work/bin"
cp "$root/scripts/checks.sh" "$work/repo/scripts/"
for tool in cargo rumdl shellcheck dist jscpd; do
    cat >"$work/bin/$tool" <<STUB
#!/bin/sh
call="$tool\${*:+ \$*}"
printf '%s\n' "\$call" >>"$work/calls"
grep -qxF "\$call" "$work/fail" 2>/dev/null && exit 1
exit 0
STUB
    chmod +x "$work/bin/$tool"
done
# Scripts the checks run, such as scripts/test-install.sh, are stubs in the scratch repo.
for script in $(printf '%s\n' "$expected" | sed -n 's|^sh \(scripts/[^ ]*\)$|\1|p'); do
    cat >"$work/repo/$script" <<STUB
printf '%s\n' "sh $script" >>"$work/calls"
grep -qxF "sh $script" "$work/fail" 2>/dev/null && exit 1
exit 0
STUB
done

run() {
    : >"$work/calls"
    printf '%s\n' "$@" >"$work/fail"
    (cd "$work/repo" && PATH="$work/bin:$PATH" sh scripts/checks.sh >"$work/out" 2>&1)
    status=$?
}

# All checks pass.
run
count=$(printf '%s\n' "$expected" | wc -l | tr -d ' ')
check "the checks are docs/checks.md's, in its order" \
    "$(sed -n 's/^== //p' "$work/out")" "$expected"
tools() { cut -d ' ' -f 1-2; }
check "each check is run" "$(tools <"$work/calls")" "$(printf '%s\n' "$expected" | tools)"
check "all passed: the summary" "$(tail -n 1 "$work/out")" "checks: $count passed, 0 failed"
check "all passed: exit code" "$status" 0

# One check fails: the rest still run.
first=$(printf '%s\n' "$expected" | head -n 1)
run "$first"
check "one failed: every check still runs" "$(tools <"$work/calls")" "$(printf '%s\n' "$expected" | tools)"
check "one failed: the summary" "$(tail -n 1 "$work/out")" "checks: $((count - 1)) passed, 1 failed"
check "one failed: exit code" "$status" 1

# The last one fails too.
last=$(printf '%s\n' "$expected" | tail -n 1)
run "$first" "$last"
check "two failed: the summary" "$(tail -n 1 "$work/out")" "checks: $((count - 2)) passed, 2 failed"
check "two failed: exit code" "$status" 1

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
