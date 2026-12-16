# The Windows installer test that used to fail by chance, run three times over with every other
# installer case beside it, which make and delete their own registry keys under
# HKCU\Software at the same time. Each run shows it ok, with the tests of the setup that now
# makes those keys by name, and the whole module passing.
#
# Record on Windows, in PowerShell, from the repo root:
#   vhs demos/windows-registry-keys.tape

Output demos/windows-registry-keys.gif

Set Shell "pwsh"
Set FontSize 16
Set Width 1400
Set Height 720
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 20ms

# Build the tests off camera, so the recording shows the runs alone.
Hide
Type `cargo test -p noos-cli --test cli --no-run 2>$null` Enter
Wait@20m
Type `$shown = '^test (install::windows::(checksum_matches_ignoring_case_and_what_follows_it|fake_keys_\w+) |result)'` Enter
Type `function installer { cargo test -p noos-cli --test cli install::windows:: 2>$null | Select-String $shown }` Enter
Type `function prompt { "> " }; Clear-Host` Enter
Sleep 1s
Show

Type `foreach ($run in 1..3) { "run $run"; installer }; "$(1 + 2) runs done"` Sleep 300ms Enter
# Each run takes a while: wait for the last one to finish.
Wait+Screen@30m /3 runs done/
Sleep 4s
