# The stub noos.exe the install::windows tests install is now built by cargo, beside noos,
# rather than compiled with PowerShell's Add-Type while they run, which antivirus may quarantine.
# The stubs are plain Rust, so this runs anywhere: cargo builds them for the tests, and the
# tests that check them pass. On Windows, `cargo test -p noos-cli --test cli install::windows`
# runs the installer cases on them, and their last case checks every program they write is a
# copy of one cargo built.
#
# Record from the repo root:
#   mise x -- vhs demos/windows-stub.tape

Output demos/windows-stub.gif

Set Shell "bash"
Set FontSize 18
Set Width 1200
Set Height 560
Set TypingSpeed 35ms
# Each command waits for the prompt that follows it.
Set WaitPattern /\$\s*$/

# The tests built first, so the recording shows them run rather than compile.
Hide
Type `cargo test --locked -p noos-cli --test cli --no-run 2>/dev/null; PS1='$ ' && clear` Enter
Wait@1200s
Sleep 1s
Show

Type "cargo test -q -p noos-cli --test cli install::installer_stub 2>/dev/null" Sleep 300ms Enter
Wait@600s Sleep 3s
Type "ls target/debug | grep '^noos'" Sleep 300ms Enter Sleep 2s
Type "target/debug/noos-test-stub-old --version; target/debug/noos-test-stub-new --version" Sleep 300ms Enter Sleep 4s
