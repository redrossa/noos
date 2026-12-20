#!/bin/sh
# Fails when Rust code has a comment, so that the code explains itself and no comment goes stale:
#
#   sh scripts/no-comments.sh <FILE>...
#
# Not implemented yet (#221). What it must do, as scripts/test-no-comments.sh tests:
#
# - For each comment in the given files, in the order the files are given and then in the order
#   of the comments, print `<FILE>:<LINE>: <TEXT>`: <FILE> as given, <LINE> the line the comment
#   starts on, and <TEXT> that whole line with its leading spaces and tabs removed. Two comments
#   on one line print that line twice. A `/* */` comment over several lines prints once, for its
#   first line. Exit 1 when it printed one, and print nothing and exit 0 when there is none,
#   given no files included.
# - A comment is a `//` or `/* */` comment of any kind (`/* */` ones nest, as Rust's do), a
#   `///`, `//!`, `/** */` or `/*! */` doc comment, and a `#[doc = ...]` or `#![doc = ...]`
#   attribute, which starts on its `#`. `#[doc(...)]`, such as `#[doc(hidden)]`, isn't one.
# - A `// SAFETY:` comment, alone on its line or after code, isn't one, but only on its own line:
#   a `//` line after it is a comment. `/// SAFETY:`, `/* SAFETY: */`, `//SAFETY:` and
#   `// Safety:` are comments.
# - Nothing inside a string, raw string, byte string or raw byte string literal is a comment, nor
#   a `'/'`, `'*'`, `b'/'` or `b'*'` character literal, and a `'"'` character literal or a
#   lifetime such as `'a` starts no string.
# - A file it can't read prints `no-comments: cannot read <FILE>` on stderr, and it exits 1.
# - Nothing else is printed on stderr.

echo "no-comments.sh: not implemented" >&2
exit 2
