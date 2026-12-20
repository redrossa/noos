#!/bin/sh
# Fails when code silences a clippy lint, so that a lint is fixed rather than switched off:
#
#   sh scripts/no-clippy-allow.sh
#
# It checks every Rust file git tracks under crates/, or where git can't tell, every one there,
# and prints `<file>:<line>: <first line>`
# for each `#[allow(...)]`, `#![allow(...)]`, `#[expect(...)]` or `#![expect(...)]` that names
# a clippy lint, however many lines it spans. Other lints, such as `dead_code`, don't count.
# Tested by scripts/test-no-clippy-allow.sh.

set -u

# Where git can't list them, as in the gate container, whose checkout's .git is elsewhere:
# every Rust file under crates/.
rust_files() {
    git ls-files -z 'crates/*.rs' 2>/dev/null || find crates -name '*.rs' -print0
}

# shellcheck disable=SC2016 # The program is Perl's, in single quotes so the shell leaves it alone.
found=$(rust_files | xargs -0 -r perl -0777 -ne '
    while (/#!?\[\s*(?:allow|expect)\s*\(([^\]]*)\)\s*\]/g) {
        my ($start, $inside) = ($-[0], $1);
        next unless $inside =~ /\bclippy::/;
        my $line = 1 + (substr($_, 0, $start) =~ tr/\n//);
        my ($first) = substr($_, $start) =~ /^([^\n]*)/;
        my ($indent) = substr($_, 0, $start) =~ /([ \t]*)\z/;
        print "$ARGV:$line: $indent$first\n";
    }
')
[ -z "$found" ] && exit 0
printf '%s\n' "$found"
exit 1
