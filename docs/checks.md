# Checks

These must pass before a PR merges. CI runs them on every PR, through
`scripts/checks.sh`.

```sh
cargo fmt --check				# checks Rust formatting
cargo clippy --all-targets --locked -- -D warnings	# lints Rust
sh scripts/no-clippy-allow.sh			# fails on code that silences a clippy lint
sh scripts/no-comments-in-crates.sh		# fails on a comment in the crates
jscpd					# fails on duplicated code, as .jscpd.json says
cargo deny check				# checks dependencies' advisories, licenses and sources
cargo machete crates				# checks for unused dependencies
rumdl check .					# lints Markdown
shellcheck install.sh scripts/*.sh		# lints shell scripts
dist generate --check				# checks release.yml is generated
cargo test --workspace --locked			# runs all tests
sh scripts/test-install.sh			# tests install.sh against stubs
sh scripts/test-checks.sh			# tests checks.sh against stubs
sh scripts/test-gate-inputs.sh		# tests the Gate workflow's inputs
sh scripts/test-flaky.sh			# tests the Flaky workflow's scripts
sh scripts/test-no-clippy-allow.sh		# tests no-clippy-allow.sh
sh scripts/test-rust-files.sh		# tests rust-files.sh and no-comments-in-crates.sh
```

`cargo deny check` fails on a dependency with a security advisory, a yanked
version, a license outside `deny.toml`'s list, or a source other than
crates.io. Advisories are published without any change to noos, so it can fail
a PR that didn't touch dependencies, and the Advisories workflow checks `main`
daily. Update the crate with `cargo update -p <crate>`. Only if noos isn't
affected, add the advisory's ID to `ignore` in `deny.toml`, with the reason.

`cargo machete crates` fails when a noos crate declares a dependency its code
doesn't use, and names both. When the dependency is used in a way it can't see,
such as only inside a macro, list it in that crate's `Cargo.toml`, with the
reason beside it:

```toml
[package.metadata.cargo-machete]
ignored = ["<crate>"]  # <why the check can't see it used>
```

Clippy also runs in CI on macOS and Windows, as `Clippy (macos)` and
`Clippy (windows)`, because code built only on one platform isn't linted on
the others. Both must pass, like `Lint and test`.

Run them all with `sh scripts/checks.sh`, which runs every check even after a
failure and ends with `checks: <N> passed, <M> failed`. To keep parallel runs
apart and build output out of the checkout, run them in a container instead:

```sh
docker compose run --rm gate                  # all checks
docker compose run --rm gate cargo test --workspace --locked   # one command
docker compose -p <name> run --rm gate        # a checkout's own build output
```

The container has the tools pinned in mise.toml, mounts the checkout
read-only, and keeps build output in a volume per project name, with one
cargo registry shared by all. It may use 4 CPUs, or `GATE_CPUS`.

To run the tests on platforms you can't run yourself, start the Gate workflow
for a pushed commit. It runs `cargo test --workspace --locked` in a job per
platform, named `test (<platform>)`, and the platforms default to
`linux,macos`:

```sh
gh workflow run gate.yml -f sha=<commit> -f platforms=linux,macos,windows
```

Each job's last step is named for how the tests went: `Tests: success` or
`Tests: failure`. To check that new tests fail before the change they test,
add `-f expect=fail`. Then each job passes whether its tests failed or not, the
run's name ends with `expect-fail`, and the step's name says which it was. A
run that fails is one that went wrong some other way, such as a checkout or
the Rust setup failing, so GitHub notifies you only about those. A job that
failed before its tests ran has no such step. A build error in `cargo test`
counts as the tests failing.

## Self-hosted runners

By default the Gate workflow runs on GitHub's runners. With
`-f runners=self-hosted`, it runs macOS and Windows on the owner's own
machines instead, which don't queue for hours as GitHub's Apple Silicon runners
can. Linux stays on GitHub's runners. The jobs go to runners with these labels:

- macOS: `self-hosted`, `noos-gate`, `macOS` and `ARM64`, a macOS virtual
  machine on the owner's Apple Silicon laptop, which runs only while that laptop
  is on.
- Windows: `self-hosted`, `noos-gate`, `Windows` and `X64`, a spare Windows
  laptop whose runner is an administrator, as GitHub's are, since some tests
  create Windows users.

The Flaky workflow can run its macOS job on the same Mac runner, with
`-f runners=self-hosted`; its Linux and Windows jobs stay on GitHub's runners,
and so does its nightly run.

Only the Gate and Flaky workflows may use them, and only the owner starts them,
for a commit the owner or noos-worker made. A self-hosted runner runs whatever
code its job checks out, on the owner's machine, with that machine's network
and secrets. So no workflow a pull request starts may use one: a stranger's
pull request would run its code there. The Flaky workflow is as safe there as
the Gate workflow: it runs only on demand or on its nightly schedule, never for
a pull request, and its nightly run tests `main`'s head on GitHub's runners.
`sh scripts/test-gate-inputs.sh` fails if any other workflow names one. Start a
self-hosted run only for a commit you trust.

## Code rules

CONTRIBUTING.md's [code rules](../CONTRIBUTING.md#code) each have a check:

```sh
cargo clippy --all-targets --locked -- -D warnings	# pedantic lints
sh scripts/no-clippy-allow.sh			# no clippy lint silenced
sh scripts/no-comments-in-crates.sh		# no comments
jscpd						# no duplicated code
git diff origin/main... > change.diff	# your change, then:
cargo mutants --in-diff change.diff	# mutants caught
```

Every rule's check but the last is in `scripts/checks.sh`, so every PR's CI
holds every crate to it. The pedantic lints are in the workspace's lints and
`noos-sys`'s, with `missing_errors_doc` and `missing_panics_doc` left out, so
the usual clippy check holds them, and `scripts/no-clippy-allow.sh` fails on any
`#[allow]` or `#[expect]` that would switch one off.

`cargo mutants --in-diff` mutates only the code a change touches, and runs the
tests of each mutated crate for every mutant, so it takes minutes to an hour.
It isn't in `scripts/checks.sh`: noos-worker runs it on Linux in its gate, on
each change it makes, and sends each mutant no test caught back to the
implementer. Run it yourself on your change before you mark a PR ready.

## Flaky tests

A test that fails and then passes with no change is a bug, not bad luck.
Re-running a check may unblock a PR, but the test gets a bug report with the
failed run's log. No test retries itself, or is ignored or removed, to hide
it.

The Flaky workflow finds them. Every night it runs the whole suite 10 times on
`main`, on Linux, macOS and Windows, and lists every test that failed in its
jobs' summaries, as `<test> failed in <K> of <N> runs`. A job in which a test
failed fails, and keeps each run's output as an artifact. Run it for any
commit, up to 50 times:

```sh
gh workflow run flaky.yml -f sha=<commit> -f runs=20
```

A test that fails by chance is fixed in three steps:

1. Find the cause: what happens, in what order, for the test to fail, such as
   another settings file read after the test's own, or an older message
   arriving after a newer one. "The machine was busy" isn't a cause.
2. Write a test that makes that cause happen and runs the flaky test's steps
   under it. On `main`, it fails every run, with the failure the flaky test
   showed. If it passes even once, the cause isn't found yet.
3. Fix the cause. The same test then passes every run, and stays in the suite.

A test that makes a failure more likely, by loading the machine or waiting
longer, isn't a reproduction: the cause has to be made to happen. When only
noos itself can make it happen, such as by holding back one message, a
test-only hook may do it: an environment variable named `NOOS_TEST_*`, which
only tests set.

To check a reproduction, run only it, by its exact name, on the platforms it's
for, and see it fail every run; then pass every run with the fix:

```sh
gh workflow run flaky.yml -f sha=<commit> -f runs=10 -f platforms=macos \
  -f tests="dns_lookups::a_port_in_use_is_not_answering_until_it_is_free"
```

`tests` takes test names separated by spaces, and `platforms` a
comma-separated list of `linux`, `macos` and `windows`. With `tests`, every job
keeps its runs' output as an artifact, so each failure's message can be read.

## Unsafe code

noos's crates forbid `unsafe` code, all but `noos-sys`: `unsafe` in them fails
to compile, and no `allow` can turn that off. Code that needs an operating
system call that std and tokio don't wrap safely uses a dependency when the
dependency is widely used, does only that job, and adds less code than it
replaces, or is already in the dependency tree. Otherwise the call goes in
`noos-sys`, behind a safe function, as small as possible, with a `// SAFETY:`
comment saying why it's sound and a test. Calls only tests make go in its
`testing` module, which the noos binary never has.

Only the maintainer changes `noos-sys`, so that every `unsafe` call is one they
decided on.
