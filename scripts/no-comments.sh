#!/bin/sh
# Fails when Rust code has a comment, so that the code explains itself and no comment goes stale:
#
#   sh scripts/no-comments.sh <FILE>...
#
# For each comment in the files, in the order the files are given and then in the order of the
# comments, prints `<FILE>:<LINE>: <TEXT>`: <FILE> as given, <LINE> the line the comment starts
# on, and <TEXT> that whole line with its leading spaces and tabs removed. Two comments on one
# line print that line twice. A `/* */` comment over several lines prints once, for its first
# line. Exits 1 when it printed a comment, and prints nothing and exits 0 when there is none,
# given no files included.
#
# A comment is a `//` or `/* */` comment of any kind (`/* */` ones nest, as Rust's do), a `///`,
# `//!`, `/** */` or `/*! */` doc comment, and a `#[doc = ...]` or `#![doc = ...]` attribute,
# which starts on its `#`. `#[doc(...)]`, such as `#[doc(hidden)]`, isn't one. A `// SAFETY:`
# comment, alone on its line or after code, isn't one, but only on its own line: a `//` line
# after it is a comment. `/// SAFETY:`, `/* SAFETY: */`, `//SAFETY:` and `// Safety:` are
# comments.
#
# Nothing inside a string, raw string, byte string or raw byte string literal is a comment, nor
# a `'/'`, `'*'`, `b'/'` or `b'*'` character literal, and a `'"'` character literal or a lifetime
# such as `'a` starts no string.
#
# A file it can't read prints `no-comments: cannot read <FILE>` on stderr, and the script exits 1.
# Nothing else is printed on stderr.

failed=0

for file do
    if [ ! -f "$file" ] || [ ! -r "$file" ]; then
        printf 'no-comments: cannot read %s\n' "$file" >&2
        failed=1
        continue
    fi
    awk '
BEGIN {
    sq = sprintf("%c", 39)
    found = 0
}

# skip_escape: pos is the `\` of a character or byte character literal that starts with one.
# Returns the position after the literal, past the quote that closes it.
function skip_escape(pos,    j) {
    j = pos + 1
    if (substr(line, j, 1) == "u") {
        while (j <= n && substr(line, j, 1) != "}") j++
        j++
    } else {
        j++
    }
    while (j <= n && substr(line, j, 1) != sq) j++
    return j + 1
}

# skip_body: pos is just past the opening quote of a character or byte character literal. Returns
# the position after the literal, past the quote that closes it.
function skip_body(pos) {
    if (substr(line, pos, 1) == "\\") return skip_escape(pos)
    if (substr(line, pos, 1) == sq) return pos + 1
    return pos + 2
}

# report: a comment starts on the line being scanned; print the line without its leading
# whitespace.
function report(    text) {
    text = line
    sub(/^[ \t]+/, "", text)
    printf "%s:%d: %s\n", FILENAME, lineno, text
    found = 1
}

{
    lineno = FNR
    line = $0
    n = length(line)
    i = 1
    while (i <= n) {
        # A /* */ comment, however it was opened: only /* and */ matter in it, and it nests.
        if (blk > 0) {
            two = substr(line, i, 2)
            if (two == "/*") { blk++; i += 2 }
            else if (two == "*/") { blk--; i += 2 }
            else i++
            continue
        }
        # A string literal that ran over the end of the line. A normal or byte string ends at the
        # next quote that no `\` escapes; a raw string ends at a quote followed by as many `#` as
        # its opening had, and a `\` in it is no escape.
        if (instr != "") {
            if (instr == "raw") {
                if (substr(line, i, 1) == "\"") {
                    k = 0
                    while (substr(line, i + 1 + k, 1) == "#") k++
                    if (k == hashes) { instr = ""; i += 1 + k; continue }
                }
                i++
                continue
            }
            if (substr(line, i, 1) == "\\") { i += 2; continue }
            if (substr(line, i, 1) == "\"") { instr = ""; i++ }
            else i++
            continue
        }
        c = substr(line, i, 1)
        two = substr(line, i, 2)
        # A character literal or a byte character literal, and a lifetime, which is no literal:
        # a quote followed by one character and another quote is a literal, and anything else
        # after a quote is a lifetime, which runs to its next `:` at most.
        if (c == sq) {
            j = i + 1
            if (substr(line, j, 1) == "\\") { i = skip_escape(j); continue }
            if (substr(line, j, 1) == sq) { i = j + 1; continue }
            if (substr(line, j + 1, 1) == sq) { i = j + 2; continue }
            i = j
            while (i <= n && substr(line, i, 1) ~ /[A-Za-z0-9_]/) i++
            if (substr(line, i, 1) == ":") i++
            continue
        }
        # A byte string, a raw byte string, a byte character literal, or an identifier that only
        # looks like the start of one.
        if (c == "b") {
            nx = substr(line, i + 1, 1)
            if (nx == "\"") { instr = "s"; i += 2; continue }
            if (nx == sq) { i = skip_body(i + 2); continue }
            if (nx == "r") {
                nx = substr(line, i + 2, 1)
                if (nx == "\"" || nx == "#") {
                    k = 0
                    while (substr(line, i + 2 + k, 1) == "#") k++
                    instr = "raw"; hashes = k; i += k + 3
                    continue
                }
            }
            i++
            continue
        }
        # A raw string, `r"..."` with any number of `#` between the `r` and the quote, or an
        # identifier that ends in `r`.
        if (c == "r") {
            nx = substr(line, i + 1, 1)
            if (nx == "\"" || nx == "#") {
                k = 0
                while (substr(line, i + 1 + k, 1) == "#") k++
                instr = "raw"; hashes = k; i += k + 2
                continue
            }
            i++
            continue
        }
        # A string literal, which may run over the end of the line.
        if (c == "\"") { instr = "s"; i++; continue }
        if (two == "//") {
            if (mode == 0) {
                rest = substr(line, i + 2)
                if (rest !~ /^ SAFETY:/) report()
            }
            i = n + 1
            continue
        }
        if (two == "/*") {
            if (mode == 0) report()
            blk = 1
            i += 2
            continue
        }
        # A `#[doc = ...]` or `#![doc = ...]` attribute, which starts on its `#` and runs to the
        # `]` that closes it, however many lines that takes. `#[doc(...)]` is no comment.
        if (mode == 0 && c == "#") {
            j = i + 1
            if (substr(line, j, 1) == "!") j++
            if (substr(line, j, 1) == "[") {
                j++
                if (substr(line, j, 3) == "doc") {
                    j += 3
                    while (substr(line, j, 1) == " " || substr(line, j, 1) == "\t") j++
                    if (substr(line, j, 1) == "=") {
                        report()
                        mode = 1
                        depth = 1
                        i = j + 1
                        continue
                    }
                }
            }
            i++
            continue
        }
        # Inside a doc attribute: strings, comments and literals are no parts of it to report,
        # and the brackets keep its `]` from ending it early.
        if (mode == 1) {
            if (c == "[" || c == "(" || c == "{") depth++
            else if (c == "]" || c == ")" || c == "}") {
                depth--
                if (depth == 0) mode = 0
            }
        }
        i++
    }
}

END { exit(found ? 1 : 0) }
' "$file" || failed=1
done

exit "$failed"