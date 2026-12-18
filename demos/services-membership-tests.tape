# The issue's steps to reproduce, now passing: the three services tests that failed by chance on
# the self-hosted Windows runner, run alone by exact name in noos-cli's `cli` tests, five times in
# a row. Each run shows the three tests' lines, all ok, and cargo's exit code, 0. The Flaky
# workflow's runs on the pull request cover the whole suite on every platform.
#
# Record on Windows, in PowerShell, from the repo root:
#   vhs demos/services-membership-tests.tape

Output demos/services-membership-tests.gif

Set Shell "pwsh"
Set FontSize 14
Set Width 1400
Set Height 720
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 20ms

# Off camera: cargo uses the Rust that mise.toml pins, through rustup, and builds the tests
# first, so the recording shows the runs alone.
Hide
Type `$env:RUSTUP_TOOLCHAIN = (Select-String -Path mise.toml -Pattern '^rust = \{ version = "([^"]+)"').Matches[0].Groups[1].Value` Enter
Type `cargo test -p noos-cli --test cli --locked --no-run 2>$null | Out-Null; function prompt { "> " }; Clear-Host` Enter
Wait@30m
Type `$three = 'connect::by_name_tries_each_previous_release_member_in_turn', 'services::forward_by_name_tries_each_previous_release_member_in_turn', 'services::a_member_that_leaves_is_no_longer_listed'` Enter
Type `Clear-Host` Enter
Sleep 1s
Show

Type `foreach ($run in 1..5) { cargo test -p noos-cli --test cli --locked -- --exact @three 2>$null | Select-String -Pattern '^test \S+ \.\.\. '; "run ${run}: cargo test exited $LASTEXITCODE" }` Sleep 300ms Enter
# Each run takes a while: skip the wait, which shows nothing new, and show the result.
Hide
Wait+Screen@15m /run 5: cargo test exited \d+/
Show
Sleep 5s
