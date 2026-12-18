# The issue's steps to reproduce, now passing: `cargo test --workspace --locked`, as the gate runs
# it on the self-hosted Windows runner, with the whole workspace's tests running beside the three
# services tests that used to fail there by chance. The screen shows only those three tests'
# lines, all ok, and cargo's exit code, 0.
#
# Record on Windows, in PowerShell, from the repo root:
#   vhs demos/services-membership-tests.tape

Output demos/services-membership-tests.gif

Set Shell "pwsh"
Set FontSize 16
Set Width 1400
Set Height 480
# Each command waits for the prompt that follows it.
Set WaitPattern />\s*$/
Set TypingSpeed 20ms

# Off camera: cargo uses the Rust that mise.toml pins, through rustup, and builds the tests
# first, so the recording shows the run alone.
Hide
Type `$env:RUSTUP_TOOLCHAIN = (Select-String -Path mise.toml -Pattern '^rust = \{ version = "([^"]+)"').Matches[0].Groups[1].Value` Enter
Type `cargo test --workspace --locked --no-run 2>$null | Out-Null; function prompt { "> " }; Clear-Host` Enter
Wait@30m
Type `$three = '^test (connect::by_name_tries_each_previous_release_member_in_turn|services::forward_by_name_tries_each_previous_release_member_in_turn|services::a_member_that_leaves_is_no_longer_listed) '` Enter
Type `Clear-Host` Enter
Sleep 1s
Show

Type `cargo test --workspace --locked 2>$null | Select-String -Pattern $three; "cargo test exited $LASTEXITCODE"` Sleep 300ms Enter
# The whole workspace takes minutes: skip the wait, which shows nothing new, and show the result.
Hide
Wait+Screen@30m /cargo test exited \d+/
Show
Sleep 5s
