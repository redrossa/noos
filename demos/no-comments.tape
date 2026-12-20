# #221: the no-comments checker reports every comment as <file>:<line>: <text> and exits 1,
# prints nothing and exits 0 when there is none, every Rust file under crates/ (noos-sys
# included) has none, and noos's help is unchanged.
#
# Record from the repo root, with noos built into target/debug:
#   mise x -- vhs demos/no-comments.tape

Output demos/no-comments.gif

Set Shell "bash"
Set FontSize 18
Set Width 1300
Set Height 800
Set TypingSpeed 35ms

Hide
Type `export PATH="$PWD/target/debug:$PATH" D="$(mktemp -d)"` Enter
Type `PS1='$ ' && clear` Enter
Show

# The checker reports a comment as <file>:<line>: <text>, and exits 1.
Type `printf 'fn main() {\n    let y = 2;\n    let x = 1; // note\n}\n' > "$D/a.rs"` Sleep 300ms Enter Sleep 300ms
Type `sh scripts/no-comments.sh "$D/a.rs"; echo "exit: $?"` Sleep 300ms Enter Sleep 2s
# Every Rust file under crates/ has no comment: the checker prints nothing and exits 0.
Type `find crates -name '*.rs' -type f -exec sh scripts/no-comments.sh {} + ; echo "exit: $?"` Sleep 300ms Enter Sleep 3s
# noos's help is unchanged.
Type "noos --help" Sleep 300ms Enter Sleep 3s

Hide
Type `rm -rf "$D"` Enter
