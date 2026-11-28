<!-- rumdl-disable-file MD041 -->
<!--
Read CONTRIBUTING.md first. Open this PR as a draft as soon as you start work.
-->

## Summary

<!--
1-3 sentences: what this PR changes and why.
-->

Closes #<!-- issue number -->

## Demo

<!--
Show the happy path working: record a committed tape in demos/ with VHS,
publish the GIF on the demos branch, and embed it here. See "Demos" in
CONTRIBUTING.md.
-->

![<name>](https://raw.githubusercontent.com/redrossa/noos/demos/pr-<number>/<name>.gif) <!-- rumdl-disable-line MD013 -->

## Acceptance criteria

<!--
Copy every criterion from the issue exactly as written. Map each one to the
tests that prove it. Every row needs at least one passing test.
-->

| Criterion | Tests |
|---|---|
| <!-- criterion from the issue --> | <!-- `crate::module::test_name` --> |

Passing CI run: <!-- link -->

## Checklist

- [ ] The summary is 1-3 sentences and explains what changed and why.
- [ ] The PR closes exactly one issue, linked above.
- [ ] The issue's scope is unchanged, and the criteria above match it exactly.
- [ ] Every criterion maps to at least one passing test.
- [ ] Tests were written first and failed before the implementation.
- [ ] The demo GIF, recorded from a tape in `demos/`, shows the happy path.
- [ ] All [checks](https://github.com/redrossa/noos/blob/main/CONTRIBUTING.md#checks) pass.
- [ ] The PR title follows Conventional Commits.
