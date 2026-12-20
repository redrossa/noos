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
# A line ending in a carriage return, as with CRLF line endings, is read without it.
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

# report: a comment starts on line number at, whose text is text; print that text without its
# leading whitespace.
function report(at, text) {
    sub(/^[ \t]+/, "", text)
    printf "%s:%d: %s\n", FILENAME, at, text
    found = 1
}

# token: the next token outside comments, as a step towards a `#[doc =` or `#![doc =`, which
# may have whitespace and line breaks between its tokens. t is `#`, `!`, `[`, `=`, `doc`, or
# `x` for any other token. The attribute starts on the line of its `#`, and once its `=` comes,
# it is reported, and the scan is inside it until its `]`.
function token(t) {
    if (attr == 1 && t == "!") { attr = 2; return }
    if ((attr == 1 || attr == 2) && t == "[") { attr = 3; return }
    if (attr == 3 && t == "doc") { attr = 4; return }
    if (attr == 4 && t == "=") {
        report(attr_at, attr_line)
        attr = 0
        mode = 1
        depth = 1
        return
    }
    attr = 0
    if (t == "#") { attr = 1; attr_at = lineno; attr_line = line }
}

{
    lineno = FNR
    line = $0
    sub(/\r$/, "", line)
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
        if (c == " " || c == "\t") { i++; continue }
        if (mode == 0 && c !~ /[A-Za-z_]/ && two != "//" && two != "/*") token(c == "#" || c == "!" || c == "[" || c == "=" ? c : "x")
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
        # An identifier, a raw identifier such as `r#type`, or the prefix of a literal: `b` or
        # `c` before a string, `b` before a character, and `r`, `br` or `cr` before any number of
        # `#` and a quote, which opens a raw string. `doc` is a step towards a doc attribute.
        if (c ~ /[A-Za-z_]/) {
            j = i
            while (j <= n && substr(line, j, 1) ~ /[A-Za-z0-9_]/) j++
            w = substr(line, i, j - i)
            nx = substr(line, j, 1)
            if (w == "r" || w == "br" || w == "cr") {
                k = 0
                while (substr(line, j + k, 1) == "#") k++
                if (substr(line, j + k, 1) == "\"") {
                    if (mode == 0) token("x")
                    instr = "raw"; hashes = k; i = j + k + 1
                    continue
                }
                if (w == "r" && k == 1 && substr(line, j + 1, 1) ~ /[A-Za-z_]/) {
                    j += 1
                    while (j <= n && substr(line, j, 1) ~ /[A-Za-z0-9_]/) j++
                    w = "x"
                }
            }
            if (mode == 0) token(w == "doc" ? "doc" : "x")
            if ((w == "b" || w == "c") && nx == "\"") { instr = "s"; i = j + 1; continue }
            if (w == "b" && nx == sq) { i = skip_body(j + 1); continue }
            i = j
            continue
        }
        # A string literal, which may run over the end of the line.
        if (c == "\"") { instr = "s"; i++; continue }
        if (two == "//") {
            if (mode == 0) {
                rest = substr(line, i + 2)
                if (rest !~ /^ SAFETY:/) report(lineno, line)
            }
            i = n + 1
            continue
        }
        if (two == "/*") {
            if (mode == 0) report(lineno, line)
            blk = 1
            i += 2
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