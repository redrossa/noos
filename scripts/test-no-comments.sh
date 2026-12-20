#!/bin/sh
# Tests for no-comments.sh, which fails on Rust code with a comment, and that crates/ has none.
#
#   sh scripts/test-no-comments.sh

set -u

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/noos-test-no-comments.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
failures=0
total=0

# fail NAME EXPECTED_STATUS: reports the run in $work/out, $work/err and $status.
fail() {
    failures=$((failures + 1))
    printf 'FAIL: %s\n  status: %s (expected %s)\n  stdout:\n%s\n  expected stdout:\n%s\n  stderr:\n%s\n' \
        "$1" "$status" "$2" "$(cat "$work/out")" "$(cat "$work/expected")" "$(cat "$work/err")"
}

# run ARG...: runs no-comments.sh with these arguments in $work/case.
run() {
    (cd "$work/case" && sh "$root/scripts/no-comments.sh" "$@") >"$work/out" 2>"$work/err"
    status=$?
}

# fresh: an empty $work/case with a src/ folder.
fresh() {
    rm -rf "$work/case"
    mkdir -p "$work/case/src"
}

# case_ NAME LINES <FILE_TEXT: src/a.rs is the text on stdin, and LINES are the lines a comment
# starts on, in order, a line once per comment on it. no-comments.sh src/a.rs must print
# `src/a.rs:<LINE>: <TEXT>` for each, <TEXT> being that line without its leading whitespace,
# exit 1 if LINES isn't empty and 0 if it is, and print nothing on stderr.
case_() {
    total=$((total + 1))
    fresh
    cat >"$work/case/src/a.rs"
    for line in $2; do
        printf 'src/a.rs:%s: ' "$line"
        sed -n "${line}p" "$work/case/src/a.rs" | sed 's/^[[:space:]]*//'
    done >"$work/expected"
    expected_status=0
    [ -n "$2" ] && expected_status=1
    run src/a.rs
    if [ "$status" = "$expected_status" ] && cmp -s "$work/out" "$work/expected" && [ ! -s "$work/err" ]; then
        return
    fi
    fail "$1" "$expected_status"
}

# literal NAME EXPECTED_STATUS EXPECTED_STDOUT EXPECTED_STDERR ARG...: no-comments.sh, given ARG...
# in $work/case, exits EXPECTED_STATUS and prints exactly EXPECTED_STDOUT and EXPECTED_STDERR,
# each with a newline after it unless it is empty.
literal() {
    total=$((total + 1))
    name=$1 expected_status=$2 expected_out=$3 expected_err=$4
    shift 4
    if [ -n "$expected_out" ]; then printf '%s\n' "$expected_out"; fi >"$work/expected"
    if [ -n "$expected_err" ]; then printf '%s\n' "$expected_err"; fi >"$work/expected_err"
    run "$@"
    if [ "$status" = "$expected_status" ] && cmp -s "$work/out" "$work/expected" &&
        cmp -s "$work/err" "$work/expected_err"; then
        return
    fi
    fail "$name" "$expected_status"
}



# The output, exactly.

fresh
printf 'fn main() {\n    let y = 2;\n    let x = 1; // note\n}\n' >"$work/case/src/a.rs"
literal "the issue's example" 1 "src/a.rs:3: let x = 1; // note" "" src/a.rs

fresh
printf 'fn main() {\n\t  \tlet x = 1; /* note */\n}\n' >"$work/case/src/a.rs"
literal "leading tabs and spaces are removed" 1 "src/a.rs:2: let x = 1; /* note */" "" src/a.rs

fresh
printf '// note  \nfn main() {}\n' >"$work/case/src/a.rs"
literal "trailing whitespace is kept" 1 "src/a.rs:1: // note  " "" src/a.rs

fresh
printf 'fn main() {}\n' >"$work/case/src/a.rs"
literal "no comment" 0 "" "" src/a.rs

fresh
mkdir -p "$work/case/src/b"
printf '// a\nfn f() {}\n/// g\nfn g() {}\n' >"$work/case/src/a.rs"
printf 'fn h() {}\n//! b\n' >"$work/case/src/b/c.rs"
printf 'fn i() {}\n' >"$work/case/src/d.rs"
literal "several files, in the order given, each as given" 1 "./src/b/c.rs:2: //! b
src/a.rs:1: // a
src/a.rs:3: /// g" "" src/d.rs ./src/b/c.rs src/a.rs

fresh
literal "no files" 0 "" ""

# CRLF line endings: the carriage return is part of no line's text and no token.

fresh
printf '#[\r\n    doc = "note"\r\n]\r\nfn f() {}\r\n' >"$work/case/src/a.rs"
literal "a CRLF #[doc = ...] attribute over several lines" 1 "src/a.rs:1: #[" "" src/a.rs

fresh
printf '#![\r\n    doc\r\n    =\r\n    "the crate"\r\n]\r\nfn f() {}\r\n' >"$work/case/src/a.rs"
literal "a CRLF #![doc = ...] attribute over several lines" 1 "src/a.rs:1: #![" "" src/a.rs

fresh
printf 'fn f() {}\r\nlet x = 1; // note\r\n// SAFETY: fine\r\n' >"$work/case/src/a.rs"
literal "a CRLF // comment, and a CRLF // SAFETY: comment" 1 "src/a.rs:2: let x = 1; // note" "" src/a.rs

fresh
printf '#[\r\n    doc(hidden)\r\n]\r\nfn f() {}\r\n' >"$work/case/src/a.rs"
literal "a CRLF #[doc(...)] attribute is no comment" 0 "" "" src/a.rs

fresh
literal "a file it can't read" 1 "" "no-comments: cannot read src/missing.rs" src/missing.rs

# Each kind of comment.

case_ "no comment in plain code" "" <<'EOF'
fn main() {
    let x = 1;
    println!("{x}");
}
EOF

case_ "a // comment" "2" <<'EOF'
fn f() {}
// note
fn g() {}
EOF

case_ "a /// doc comment" "1" <<'EOF'
/// Does nothing.
fn f() {}
EOF

case_ "a //! doc comment" "1" <<'EOF'
//! The crate.
fn f() {}
EOF

case_ "a //// comment" "1" <<'EOF'
//// four slashes
fn f() {}
EOF

case_ "an empty // comment" "1" <<'EOF'
//
fn f() {}
EOF

case_ "a /* */ comment" "1" <<'EOF'
/* note */
fn f() {}
EOF

case_ "a /** */ doc comment" "1" <<'EOF'
/** Does nothing. */
fn f() {}
EOF

case_ "a /*! */ doc comment" "1" <<'EOF'
/*! The crate. */
fn f() {}
EOF

case_ "empty /**/ and /***/ comments" "1 2" <<'EOF'
/**/
/***/
fn f() {}
EOF

case_ "a #[doc = ...] attribute" "1" <<'EOF'
#[doc = "Does nothing."]
fn f() {}
EOF

case_ "a #![doc = ...] attribute" "1" <<'EOF'
#![doc = "The crate."]
fn f() {}
EOF

case_ "#[doc = ...] attributes written other ways" "1 3 5 7" <<'EOF'
#[doc="no spaces"]
fn f() {}
#[doc = include_str!("../README.md")]
fn g() {}
#[doc = r#"a "raw" one"#]
fn h() {}
    #[doc = concat!("a", "b")]
fn i() {}
EOF

case_ "a #[doc = ...] attribute over several lines" "2" <<'EOF'
fn f() {}
#[doc = "first
second"]
fn g() {}
EOF

case_ "#[doc = ...] attributes with spaces inside" "1 3 5" <<'EOF'
#[ doc = "note"]
fn f() {}
#! [ doc = "the crate" ]
fn g() {}
	# [	doc	= "tabs"]
fn h() {}
EOF

case_ "#[doc = ...] attributes split over several lines" "1 6 11" <<'EOF'
#[
    doc = "note"
]
fn f() {}

#![doc
    = "the crate"]
fn g() {}

fn h() {}
#
[
doc
=
"note"
]
fn i() {}
EOF

case_ "attributes that only look like #[doc = ...] are no comments" "" <<'EOF'
#[ doc (hidden)]
pub fn f() {}
#[
    doc(alias = "g")
]
pub fn g() {}
#[docs = "x"]
pub fn h() {}
#[cfg(doc)]
pub fn i() {}
let doc = 1;
let x = [doc];
EOF

case_ "#[doc(...)] attributes are no comments" "" <<'EOF'
#[doc(hidden)]
pub fn f() {}
#[doc(alias = "g")]
pub fn g() {}
EOF

# Comments after code, and several on a line.

case_ "a // comment after code" "2" <<'EOF'
fn main() {
    let x = 1; // note
}
EOF

case_ "a /* */ comment inside code" "2" <<'EOF'
fn main() {
    let x = /* one */ 1;
}
EOF

case_ "a doc comment after code" "1" <<'EOF'
fn f() {} /// odd but a comment
EOF

case_ "two comments on one line print it twice" "2 2" <<'EOF'
fn main() {
    let x = /* one */ 1; // note
}
EOF

# /* */ comments over several lines.

case_ "a /* */ comment over several lines" "2" <<'EOF'
fn f() {}
/* first
   second
   third */
fn g() {}
EOF

case_ "a /** */ doc comment over several lines" "1" <<'EOF'
/**
 * Does nothing.
 */
fn f() {}
EOF

case_ "a /* */ comment over several lines, after code and before code" "1 3" <<'EOF'
let x = 1; /* first
   second */ let y = 2;
let z = 3; // after
EOF

case_ "// and quotes inside a /* */ comment over several lines" "1" <<'EOF'
/* first
// still the same comment
" not a string
' not a char
*/
fn f() {}
EOF

case_ "nested /* */ comments" "1" <<'EOF'
/* outer /* inner */ still outer
*/ let s = "/* not";
fn f() {}
EOF

case_ "/* inside a // comment opens nothing" "1" <<'EOF'
// a /* b
let x = 1;
EOF

case_ "a quote inside a // comment opens no string" "1 3" <<'EOF'
// "
let x = 1;
// "
EOF

# // SAFETY: comments.

case_ "a // SAFETY: comment" "" <<'EOF'
fn f() {
    // SAFETY: the pointer came from a reference.
    unsafe { g() };
}
EOF

case_ "a // SAFETY: comment at the start of a line" "" <<'EOF'
// SAFETY: sound.
unsafe { g() };
EOF

case_ "a // SAFETY: comment after code" "" <<'EOF'
let x = unsafe { g() }; // SAFETY: sound.
EOF

case_ "a // line after a // SAFETY: comment" "3" <<'EOF'
fn f() {
    // SAFETY: the pointer came from a reference,
    // which outlives the call.
    unsafe { g() };
}
EOF

case_ "a /* */ comment after a // SAFETY: comment" "2" <<'EOF'
// SAFETY: sound.
/* more */
unsafe { g() };
EOF

case_ "two // SAFETY: comments" "" <<'EOF'
// SAFETY: sound.
unsafe { g() };
// SAFETY: sound too.
unsafe { h() };
EOF

case_ "comments that only look like // SAFETY:" "1 2 3 4 5 6 7" <<'EOF'
/// SAFETY: a doc comment.
//! SAFETY: a doc comment.
/* SAFETY: a block. */
//SAFETY: no space.
// SAFETY no colon.
// Safety: not in capitals.
//  SAFETY: two spaces.
unsafe { g() };
EOF

# String literals.

case_ "// and /* inside a string" "" <<'EOF'
let a = "// not";
let b = "/* not";
let c = "a */ b";
let d = "#[doc = \"not\"]";
let e = "/// not";
EOF

case_ "// and /* after an escaped quote inside a string" "" <<'EOF'
let a = "a \" // not";
let b = "a \" /* not";
let c = "a \\\" // not";
EOF

case_ "a comment after a string that ends in a backslash" "1" <<'EOF'
let a = "\\"; // yes
EOF

case_ "a comment after a string" "1 2" <<'EOF'
let a = "a"; // yes
let b = "/*"; /* yes */
EOF

case_ "// and /* inside a string over several lines" "" <<'EOF'
let a = "first
// not
/* not
last";
let b = 1;
EOF

case_ "// and /* inside a raw string" "" <<'EOF'
let a = r"// not";
let b = r"/* not";
let c = r#"" // not"#;
let d = r##"a "# /* not"##;
let e = r"\";
let f = 1;
EOF

case_ "a comment after a raw string" "1 2" <<'EOF'
let a = r#"a"#; // yes
let b = r"\"; // yes
EOF

case_ "// and /* inside a raw string over several lines" "" <<'EOF'
let a = r#"first
" // not
/* not
"#;
let b = 1;
EOF

case_ "// and /* inside a byte string" "" <<'EOF'
let a = b"// not";
let b = b"/* not";
let c = b"a \" // not";
EOF

case_ "// and /* inside a raw byte string" "" <<'EOF'
let a = br"// not";
let b = br#"" /* not"#;
let c = br##"a "# // not"##;
EOF

case_ "a comment after a byte string and a raw byte string" "1 2" <<'EOF'
let a = b"a"; // yes
let b = br#"a"#; /* yes */
EOF

case_ "raw identifiers open no raw string" "1 3 4" <<'EOF'
fn f() { let r#type = 1; // note
}
let r#match = r#"// not"#; /* yes */
let r#br = 2; // yes
EOF

case_ "identifiers ending in r or b open no string" "1 2" <<'EOF'
let bar = 1; let sub = 2; // yes
let r = 1; let b = 2; let br = 3; /* yes */
EOF

case_ "// and /* inside a C string and a raw C string" "" <<'EOF'
let a = c"// not";
let b = cr#"/* not "quoted" */"#;
EOF

case_ "a comment after a C string and a raw C string" "1 2" <<'EOF'
let a = c"a"; // yes
let b = cr#"a"#; /* yes */
EOF

# Character literals and lifetimes.

case_ "'/' and '*' beside lifetimes" "" <<'EOF'
fn f<'a>(s: &'a str) -> bool {
    s.starts_with('/') && s.ends_with('*')
}
fn g(c: char) -> &'static str {
    match c {
        '/' | '*' => "//",
        _ => "/*",
    }
}
fn h<'a, 'b: 'a>(x: &'a u8, _: &'b u8) -> (u8, u8, &'a u8) {
    'outer: loop {
        break 'outer;
    }
    (b'/', b'*', x)
}
EOF

case_ "'/' and '*' beside real comments" "1 2 3 4 5 6" <<'EOF'
fn f<'a>(_: &'a str) -> char { '/' } // after a lifetime and a slash
let c = '*'; /* after a star */
let p = ('/', '*'); // after both
let b = (b'/', b'*'); // after bytes
let d = '/'; /* a block
over two lines */ let s: &'static str = "x"; // after a lifetime
EOF

case_ "quote and backslash character literals" "1 2 3 4" <<'EOF'
let q = '"'; // after a quote
let e = '\''; // after an escaped quote
let b = '\\'; // after a backslash
let n = '\n'; // after an escape
let s = '"'; let t = "// not";
EOF

case_ "a lifetime starts no character literal" "1" <<'EOF'
fn f<'a>(s: &'a str) -> &'a str { "// not" } // yes
fn g<'a>(s: &'a str) -> &'a str { s }
EOF

case_ "division and dereference are no comments" "" <<'EOF'
let z = a / b * c;
let p = a / *b;
let mut x = 4;
x /= 2;
let y = *p/2;
EOF

# Every Rust file under crates/, noos-sys included: no comments.
total=$((total + 1))
: >"$work/expected"
status=$(cd "$root" && {
    find crates -name '*.rs' -type f -exec sh scripts/no-comments.sh {} + >"$work/out" 2>"$work/err"
    echo $?
})
if [ "$status" != 0 ] || [ -s "$work/out" ] || [ -s "$work/err" ]; then
    fail "every Rust file under crates/ has no comment" 0
fi
count=$(cd "$root" && find crates -name '*.rs' -type f | wc -l | tr -d ' ')
total=$((total + 1))
if [ "$count" -lt 100 ]; then
    failures=$((failures + 1))
    printf 'FAIL: crates/ has its Rust files: found %s\n' "$count"
fi
total=$((total + 1))
if ! (cd "$root" && find crates/noos-sys -name '*.rs' -type f | grep -q .); then
    failures=$((failures + 1))
    printf 'FAIL: crates/noos-sys has its Rust files\n'
fi

printf '%s checks, %s failed\n' "$total" "$failures"
[ "$failures" -eq 0 ]
