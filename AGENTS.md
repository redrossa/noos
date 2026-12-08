# Agent Rules

## Tooling

- ALWAYS pin dev tools in mise.toml with `mise use <tool>@<version>`
- NEVER install dev tools globally
- ALWAYS run project commands through mise (`mise x -- cargo ...`)

## Developing

- ALWAYS follow the issue, pull request, branch, and commit workflow in
  [CONTRIBUTING.md](CONTRIBUTING.md)
- ALWAYS match crate folders with package names, prefixed with `noos-`
- ALWAYS define shared settings once in the workspace and taken with
  `.workspace = true`
- ALWAYS pin shared dependencies in `[workspace.dependencies]`, each crate
  refers to them with `dep.workspace = true`
- ALWAYS check the Ideas discussions before proposing a feature, and name the
  matching one in the issue's Discussion field, as in
  [CONTRIBUTING.md](CONTRIBUTING.md#ideas)
- ALWAYS write failing tests and interfaces first before passing
  implementations in small iterative steps
- NEVER write `unsafe` code, and NEVER change `crates/noos-sys`. When a change
  needs an operating system call that nothing wraps safely, stop and say so.
  See [Unsafe code](CONTRIBUTING.md#unsafe-code)

## Conversing

- ALWAYS use concise, clear, simple language. Define unavoidable jargon before
  using it.
- ALWAYS explain non-trivial designs and problems as: problem, concrete example
  or short trace, then solution. State why the solution is necessary and
  distinguish it from optional complexity.
- PREFER concrete behavior and small illustrations over abstract summaries,
  dense terminology, or unexplained lists of changes
- ALWAYS answer the user questions first before making edits or running
  implementation changes
