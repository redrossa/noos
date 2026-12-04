# The install::windows tests pass on a Windows PC whose antivirus removes new unsigned
# programs, as McAfee does: their stub noos.exe is now built by cargo, not compiled while they
# run. The last test checks that every program they run or write is a copy of one cargo built.
#
# Record on Windows, in PowerShell, from the repo root:
#   vhs demos/windows-stub.tape

Output demos/windows-stub.gif

Set Shell "pwsh"
Set FontSize 16
Set Width 1400
Set Height 720
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 30ms

# The tests built first, so the recording shows them run rather than compile.
Hide
Type `function prompt { "> " }; cargo test -p noos-cli --test cli --no-run 2>$null; Clear-Host` Enter
Wait@1200s
Sleep 2s
Show

Type `cargo test -p noos-cli --test cli install::windows -- --quiet` Sleep 300ms Enter
Wait@1800s Sleep 3s
Type `cargo test -p noos-cli --test cli install::windows::cases_write_no_programs_but_copies_of_cargo_built_ones` Sleep 300ms Enter
Wait@600s Sleep 4s
