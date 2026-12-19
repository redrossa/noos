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

Before pushing, run the [checks](docs/checks.md).

## Workflow

1. Open an issue: a feature request or a bug report.
2. Claim it: open a draft PR that says `Closes #<issue>`.
3. Write failing tests for each acceptance criterion, then make them pass. For
   a bug, the first failing test reproduces it.
4. Mark the PR ready for review once every criterion maps to a passing test.
5. Squash merge the PR. This closes the issue.

## Code

The checks hold every change to these rules (see
[Checks](docs/checks.md#code-rules)):

- **No comments.** Names, types and small functions say what code does, and
  the commit or PR says why it changed. The only comment allowed is
  `// SAFETY:` on `unsafe` code in `noos-sys`. That includes doc comments: the
  CLI's help text goes in `clap` attributes, such as `#[command(about = "...")]`
  and `#[arg(help = "...")]`, not in `///`.
- **No duplicated code,** in sources or in tests, as `jscpd` finds it. Code two
  places need goes in one function or module they share.
- **Clippy's pedantic lints,** with no `#[allow]` or `#[expect]` of a clippy
  lint. So no function is longer than `too_many_lines` allows: split it.
- **Tests that catch mutations.** Each mutant `cargo mutants --in-diff` makes of
  a change, such as a flipped comparison or a function returning a default,
  must fail a test.

## Guides

- [Writing issues](docs/writing-issues.md): the feature request and bug
  report templates, and recording a bug's video.
- [Spec conventions](docs/spec-conventions.md): the behavior every feature
  follows unless its issue says otherwise.
- [Checks](docs/checks.md): the checks every PR passes, the code rules,
  flaky tests, and unsafe code.
- [Demos](docs/demos.md): recording the terminal demo every PR shows.
- [Releasing](docs/releasing.md): how a merged release PR becomes a release.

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
`release-plz-*` branch. It closes no issue. See [Releasing](docs/releasing.md).

Several PRs may claim the same issue, but only as competing solutions. Each one
must satisfy every criterion. The first to merge closes the issue, and the
others are closed.

PRs never split an issue into parts. For example, if one PR covers criteria
1-2 and another covers 3-4, the issue is too big or too vague. Split it into
smaller issues and link them with relationships.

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
