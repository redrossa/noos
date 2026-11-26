#!/usr/bin/env bash
# Enforce Conventional Commits (https://www.conventionalcommits.org) on the subject line.
set -euo pipefail

msg_file="$1"
# First non-comment, non-empty line is the subject.
subject="$(grep -v '^#' "$msg_file" | sed '/^[[:space:]]*$/d' | head -n1 || true)"

# Let git-generated messages through.
if [[ "$subject" =~ ^(Merge|Revert\ \"|fixup!|squash!|amend!) ]]; then
  exit 0
fi

types='feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert'
pattern="^(${types})(\([a-z0-9._/-]+\))?!?: [^[:space:]].*$"

fail() {
  echo "commit-msg: $1" >&2
  echo "  got:      $subject" >&2
  echo "  expected: <type>(<optional scope>)<optional !>: <description>" >&2
  echo "  types:    ${types//|/, }" >&2
  exit 1
}

[[ -n "$subject" ]] || fail "empty commit message"
[[ "$subject" =~ $pattern ]] || fail "subject does not follow Conventional Commits"
[[ "$subject" != *. ]] || fail "subject must not end with a period"
(( ${#subject} <= 72 )) || fail "subject is ${#subject} chars (max 72)"
