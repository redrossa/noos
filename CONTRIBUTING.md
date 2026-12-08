# Contributing

Every change starts as an issue, a feature request or a bug report, and lands
as one pull request (PR).

## Getting started

Install dev tools with [mise](https://mise.jdx.dev/getting-started.html).

```sh
mise trust
mise install
mise x -- lefthook install	# installs git hooks
```

Activate mise in your shell.

- zsh

  ```sh
  echo 'eval "$(~/.local/bin/mise activate zsh)"' >> "${ZDOTDIR:-$HOME}/.zshrc"
  ```

- bash

  ```sh
  echo 'eval "$(~/.local/bin/mise activate bash)"' >> ~/.bashrc
  ```

For other shells, see the [docs](https://mise.jdx.dev/getting-started.html#activate-mise).

Then, build and run the CLI.

```sh
cargo run -p noos-cli -- --help
cargo run -p noos-cli -- net
```

Before pushing, run the [checks](#checks).

## Workflow

1. Open an issue: a feature request or a bug report.
2. Claim it: open a draft PR that says `Closes #<issue>`.
3. Write failing tests for each acceptance criterion, then make them pass. For
   a bug, the first failing test reproduces it.
4. Mark the PR ready for review once every criterion maps to a passing test.
5. Squash merge the PR. This closes the issue.

## Ideas

Ideas that aren't ready to be issues are
[discussions in the Ideas category](https://github.com/redrossa/noos/discussions/categories/ideas).
[Uses of noos](https://github.com/redrossa/noos/discussions/89) is their
overview: what noos is for today, what's coming, and every idea. Discuss
ideas there, not in issues.

1. Before requesting a feature, check the Ideas discussions.
2. A feature request built from an idea names its discussion in the
   **Discussion** field, as `#<number>`. The issue must still stand on its
   own: implementers and reviewers may never read the discussion.
3. When the PR closing that issue merges, close the discussion as resolved,
   with a comment linking the PR, and update the overview to match.

## Feature requests

Use the feature request issue template. The aim is to describe what changes
can the user observe. No implementation details should be in the body. It has
two parts, and an optional **Discussion** field (see [Ideas](#ideas)):

- **User story:** one sentence in the form `As a [user persona], I want
  [goal], so that [reason].`
- **Acceptance criteria:** a bullet list of short, testable behaviors. Cover
  every use case: the happy path, edge cases, invalid input, and failures.

A feature is done when every criterion maps to a passing test.

Link related features under **Relationships** in the issue sidebar:

- **Blocked by:** predecessors, features that must be done first.
- **Blocking:** successors, features that build on this one.

## Bug reports

Use the bug report issue template. It has four parts:

- **Description:** 1-3 sentences on what goes wrong.
- **Steps to reproduce:** a numbered list of steps that shows the bug on
  `main` or the latest release.
- **Video:** a recording of those steps showing the bug.
- **Expected behavior:** what noos should do instead. It is the bug's
  acceptance criterion, so the [spec conventions](#spec-conventions) apply to
  it: two people fixing the bug must build the same behavior.

A bug is fixed when a test that reproduces it fails without the fix and passes
with it.

Record the video like a PR's demo (see [Demos](#demos)), from a tape that runs
the steps, and publish its GIF on the `demos` branch at
`issue-<number>/<name>.gif`:

```sh
printf '{"branch":"demos","message":"%s","content":"%s"}' \
  "chore: add the <name> video of #<number>" \
  "$(base64 < demos/<name>.gif | tr -d '\n')" |
  gh api -X PUT repos/redrossa/noos/contents/issue-<number>/<name>.gif --input -
```

Then embed it in the Video field:

```markdown
![<name>](https://raw.githubusercontent.com/redrossa/noos/demos/issue-<number>/<name>.gif)
```

A screen recording attached to the issue works too.

## Spec conventions

Acceptance criteria are exact specs: two implementers must build the same
observable behavior. These conventions apply to every feature, so an issue
only states what they don't settle. An issue's criteria override a convention
when they say otherwise.

### Output and exit codes

- Results go to stdout. A command with no result prints nothing.
- Errors go to stderr as one line, `noos: <message>`, or
  `noos-install: error: <message>` for the installers. The installers also
  print their progress on stderr, as `noos-install: <message>`. Nothing else is
  printed on stderr, including the output of commands run internally.
- Exit codes are 0 for success, 1 for failure, and 2 for a usage error. Usage
  errors are printed in the CLI's existing usage-error format.
- A new command's `--help` follows the existing commands' layout, and commands
  are listed in alphabetical order.

### Failures

- A command stops at its first failure and prints that failure's error.
- Steps that undo or restore after a failure still run. If one of them also
  fails, its error line follows the first error.
- A failure that "changes nothing" leaves nothing it created behind and
  nothing that existed modified.
- When a step fails after earlier steps changed something, its error says
  what was left and what to run to recover.

### Values from the system

- A value the system can't report is shown as `unknown`. That covers a source
  that is missing, fails, prints nothing, or prints something unparseable.
- A list the system can't report is empty. An item in a list whose shown
  values can't all be read is left out.
- Text from the system, such as names and paths, is shown decoded (escapes
  like `\040` become the characters they stand for), with leading and trailing
  whitespace removed.
- Where a criterion names a system file or tool, such as `df -B1`, it defines
  the value, not how noos must read it.

### Formatting

- Sizes use binary units: the largest of B, KiB, MiB, GiB and TiB in which the
  value is at least 1, with one decimal, halves rounded up. Bytes have no
  decimal.
- Lists are ordered by their shown text, comparing bytes, unless a criterion
  gives an order. Ties are broken by the next shown value. Lengths of text are
  counted in bytes.
- Paths are shown absolute, without `.` or `..` parts, and without a trailing
  separator except on a root such as `/` or `C:\`.

### Environment variables

- An empty environment variable behaves as if it were unset.
- An invalid value fails with `<NAME> is '<value>'; <what it takes>`.
- Variables starting with `NOOS_TEST_` exist only for tests. They are
  documented as such, and an issue may add them so its criteria can be tested.

### Platforms

- An issue specifies behavior on the platforms noos supports on `main` when it
  is written, and doesn't cover other platforms.
- An issue that adds a platform covers how the existing commands behave there.

### Nodes and timing

- Anything one node causes on another happens within 10 seconds of the
  command that causes it exiting, while both nodes run and can reach each
  other.
- A node keeps working with nodes on the previous release, named by its exact
  version such as `0.1.0`: `join`, `net` and `ping` between them behave as
  before.

### Security

Like every convention, an issue's criteria override these rules only where
they say so explicitly.

- A node accepts a connection from another node only when that node is a
  member of its network, except to join with an invite that is still valid.
- A feature that lets a member act on another node, such as running commands
  or reaching its sockets, is off on that node until its owner turns it on.
- Files and sockets noos creates that hold secrets, record what members did,
  or give control of the node can be read, written and connected to only by
  the user the node runs as.
- An address a feature serves on for clients on the same machine, such as a
  TCP address a local program connects to, is a loopback address:
  `127.0.0.1`, `[::1]` or `localhost`. The connections between nodes are not
  covered.
- Secrets, such as tokens and keys, never appear in output, errors or logs.
  An invite code is printed only by `noos invite`, which exists to print it.

### Anything else

- Anything an issue and these conventions leave open follows the closest
  existing noos behavior. Where none exists, the implementer chooses, states
  the choice in the pull request, and tests it.

## Claiming and scope

An issue is claimed as soon as any PR, or draft, links it. Open a
draft PR when you start work, so others can see the issue is taken.

Once claimed, the issue's scope is frozen, i.e. its user story and acceptance
criteria must never change. For a bug report, that is its description, steps
to reproduce and expected behavior. Relationships are not scope and may still be
edited. If a claimed issue turns out wrong, close it and open new issues instead.

## Pull requests

Use the pull request template. A PR closes exactly one issue, in full. A
feature PR has a summary. A bug PR has the root cause and the changes that
fix it instead, and its one acceptance criterion is the issue's expected
behavior.

The only exception is the release PR, which release-plz opens on its own
`release-plz-*` branch. It closes no issue. See [Releasing](#releasing).

Several PRs may claim the same issue, but only as competing solutions. Each one
must satisfy every criterion. The first to merge closes the issue, and the
others are closed.

PRs never split an issue into parts. For example, if one PR covers criteria
1-2 and another covers 3-4, the issue is too big or too vague. Split it into
smaller issues and link them with relationships.

## Demos

Every PR shows its change working in a terminal recording, made with
[VHS](https://github.com/charmbracelet/vhs) from a tape committed with the PR.
Anyone can re-record it from the tape. VHS needs ttyd, which mise installs on
Linux and Windows; on macOS, install it with `brew install ttyd`.

1. Write `demos/<name>.tape`, which runs the change's happy path. For a bug,
   it runs the issue's steps to reproduce, now giving the expected behavior.
   Start from `demos/net.tape`, which shows how to run nodes on a local-only
   network and clean up after them.

2. Build noos, then record the tape from the repo root. It writes
   `demos/<name>.gif`, which git ignores.

   ```sh
   cargo build -p noos-cli
   mise x -- vhs demos/<name>.tape
   ```

3. Publish the GIF on the `demos` branch, at `pr-<number>/<name>.gif`. That
   branch holds only demo media, shares no history with `main`, and is never
   merged. The GIF goes to GitHub's API as JSON on stdin, because it is too
   big for a command-line argument.

   ```sh
   printf '{"branch":"demos","message":"%s","content":"%s"}' \
     "chore: add the <name> demo of #<number>" \
     "$(base64 < demos/<name>.gif | tr -d '\n')" |
     gh api -X PUT repos/redrossa/noos/contents/pr-<number>/<name>.gif --input -
   ```

   To replace a published GIF, add its current `sha` to the JSON, as
   `"sha":"<sha>"`. This prints it:

   ```sh
   gh api -q .sha \
     "repos/redrossa/noos/contents/pr-<number>/<name>.gif?ref=demos"
   ```

4. Embed it in the PR's Demo section:

   ```markdown
   ![<name>](https://raw.githubusercontent.com/redrossa/noos/demos/pr-<number>/<name>.gif)
   ```

## Branches

Name branches `<type>/<short-description>`, using a Conventional Commits type.
For example: `feat/join-invite`, `fix/help-text`, `docs/dev-guidelines`.

## Commits and merging

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org):
`<type>(<optional scope>)<optional !>: <description>`. The subject is at most
72 characters, with no trailing period. A `commit-msg` hook enforces this.

PRs are squash merged, so all commits become one commit on `main`, and the PR
title becomes the subject. Therefore, the PR title must follow Conventional
Commits too. A CI job checks it with the same rules as the hook.

## Checks

These must pass before a PR merges. CI runs them on every PR, through
`scripts/checks.sh`.

```sh
cargo fmt --check				# checks Rust formatting
cargo clippy --all-targets --locked -- -D warnings	# lints Rust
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

## Releasing

Releases are automated with [release-plz](https://release-plz.dev)
(`.github/workflows/release-plz.yml`, configured in `release-plz.toml`) and
dist (`.github/workflows/release.yml`).

1. Every push to `main` opens or updates a release PR named
   `chore: release vX.Y.Z`. It bumps `version` in `Cargo.toml` and
   `Cargo.lock`, and adds the new commits to `CHANGELOG.md`.
2. To release, the maintainer merges the release PR.
3. release-plz tags the merged commit `vX.Y.Z`.
4. dist's workflow builds the four targets and publishes the GitHub release,
   with the archives, their checksums, and the version's `CHANGELOG.md`
   section as release notes.

The next version comes from the commit types since the last tag. Before 1.0, a
breaking change bumps the minor version (`0.1.0` to `0.2.0`), and `feat` or
`fix` bumps the patch version (`0.1.0` to `0.1.1`). Commits that touch neither
crate, like `docs` or `ci`, start no release.

Each build job first checks that the tag is exactly `vX.Y.Z` and fails
otherwise. After changing `dist-workspace.toml` or `.github/build-setup.yml`,
run `mise x -- dist generate` to generate `.github/workflows/release.yml`, and
commit the result. CI fails when they no longer match.
