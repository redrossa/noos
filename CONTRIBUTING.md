# Contributing

Every change starts as a feature issue and lands as one pull request (PR).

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

1. Open a feature request issue.
2. Claim it: open a draft PR that says `Closes #<issue>`.
3. Write failing tests for each acceptance criterion, then make them pass.
4. Mark the PR ready for review once every criterion maps to a passing test.
5. Squash merge the PR. This closes the issue.

## Feature requests

Use the feature request issue template. The aim is to describe what changes
can the user observe. No implementation details should be in the body. It has
two parts:

- **User story:** one sentence in the form `As a [user persona], I want
  [goal], so that [reason].`
- **Acceptance criteria:** a bullet list of short, testable behaviors. Cover
  every use case: the happy path, edge cases, invalid input, and failures.

A feature is done when every criterion maps to a passing test.

Link related features under **Relationships** in the issue sidebar:

- **Blocked by:** predecessors, features that must be done first.
- **Blocking:** successors, features that build on this one.

## Claiming and scope

An issue is claimed as soon as any PR, or draft, links it. Open a
draft PR when you start work, so others can see the issue is taken.

Once claimed, the issue's scope is frozen, i.e. its user story and acceptance
criteria must never change. Relationships are not scope and may still be
edited. If a claimed issue turns out wrong, close it and open new issues instead.

## Pull requests

Use the pull request template. A PR closes exactly one issue, in full.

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
Anyone can re-record it from the tape.

1. Write `demos/<name>.tape`, which runs the change's happy path. Start from
   `demos/net.tape`, which shows how to run nodes on a local-only network and
   clean up after them.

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
For example: `feat/join-invite`, `docs/dev-guidelines`.

## Commits and merging

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org):
`<type>(<optional scope>)<optional !>: <description>`. The subject is at most
72 characters, with no trailing period. A `commit-msg` hook enforces this.

PRs are squash merged, so all commits become one commit on `main`, and the PR
title becomes the subject. Therefore, the PR title must follow Conventional
Commits too. A CI job checks it with the same rules as the hook.

## Checks

These must pass before a PR merges. CI runs them on every PR.

```sh
cargo fmt --check				# checks Rust formatting
cargo clippy --all-targets -- -D warnings	# lints Rust
rumdl check .					# lints Markdown
shellcheck install.sh scripts/test-install.sh	# lints shell scripts
dist generate --check				# checks release.yml is generated
cargo test					# runs all tests
sh scripts/test-install.sh			# tests install.sh against stubs
```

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
