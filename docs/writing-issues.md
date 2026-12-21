# Writing issues

## Feature requests

Use the feature request issue template. The aim is to describe what changes
can the user observe. No implementation details should be in the body. It has
two parts, and an optional **Discussion** field (see [Ideas](../CONTRIBUTING.md#ideas)):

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
  acceptance criterion, so the [spec conventions](spec-conventions.md) apply to
  it: two people fixing the bug must build the same behavior.

A bug is fixed when a test that reproduces it fails without the fix and passes
with it.

For a test that fails by chance, the steps link the runs in which it failed and
quote each failure's message word for word, as the test printed it. Its
expected behavior asks for a test that makes the failure's cause happen, which
fails every run on `main` with that message and passes every run with the fix,
as "Flaky tests" in [checks](checks.md) describes, besides the Flaky
workflow's runs of the test itself.

Record the video like a PR's demo (see [Demos](demos.md)), from a tape that runs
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
