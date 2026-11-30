<!-- rumdl-disable-file MD041 -->
<!--
Read CONTRIBUTING.md first. Open this PR as a draft as soon as you start work.

A feature PR fills Summary, and deletes Root cause and Changes. A bug PR fills
Root cause and Changes, and deletes Summary.
-->

Closes #<!-- issue number -->

## Summary

<!--
A feature: 1-3 sentences on what this PR changes and why.
-->

## Root cause

<!--
A bug: 1-3 sentences on why the bug happened.
-->

## Changes

<!--
A bug: what was changed to fix it, and how that removes the root cause.
-->

## Demo

<!--
A feature: show the happy path working. A bug: run the issue's steps to
reproduce, now showing the expected behavior.

Record a committed tape in demos/ with VHS, publish the GIF on the demos
branch, and embed it here. See "Demos" in CONTRIBUTING.md.
-->

![<name>](https://raw.githubusercontent.com/redrossa/noos/demos/pr-<number>/<name>.gif) <!-- rumdl-disable-line MD013 -->

## Acceptance criteria

<!--
A feature: copy every criterion from the issue exactly as written. A bug: one
row, the issue's expected behavior exactly as written. Map each one to the
tests that prove it. Every row needs at least one passing test.
-->

| Criterion | Tests |
|---|---|
| <!-- criterion from the issue --> | <!-- `crate::module::test_name` --> |

Passing CI run: <!-- link -->

## Checklist

- [ ] For a feature, the summary is 1-3 sentences and explains what changed
  and why. For a bug, the root cause and the changes that fix it are stated.
- [ ] The PR closes exactly one issue, linked above.
- [ ] The issue's scope is unchanged, and the criteria above match it exactly.
- [ ] Every criterion maps to at least one passing test.
- [ ] Tests were written first and failed before the implementation. For a
  bug, they reproduce it.
- [ ] The demo GIF, recorded from a tape in `demos/`, shows the happy path, or
  for a bug, the steps to reproduce now giving the expected behavior.
- [ ] All [checks](https://github.com/redrossa/noos/blob/main/CONTRIBUTING.md#checks) pass.
- [ ] The PR title follows Conventional Commits.
