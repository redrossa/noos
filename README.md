# Noös - Private distributed harness for personal assistant agents

Noös (pronounced noo-os) runs on your existing devices, as nodes, and meshes
them into one private network. A *network* is the set of nodes that trust each
other, and a node is in at most one of them. Each node collects your activities
to build a digital twin of you. The goal is to make personal assistant agents
more effective by being highly tailored to your identity and habits. Absolutely
no data is shared with external entities; you own your own compute and data! We
highly encourage you to use Noös with locally run models.

## Install

Install with [gh](https://cli.github.com).

```sh
gh api repos/redrossa/noos/contents/install.sh \
  -H "Accept: application/vnd.github.raw" | sh
```

Without gh, use a fine-grained GitHub token with **Contents: read** on
`redrossa/noos`, in `GITHUB_TOKEN`.

```sh
curl -fsSL -H "Authorization: Bearer $GITHUB_TOKEN" \
  -H "Accept: application/vnd.github.raw" \
  https://api.github.com/repos/redrossa/noos/contents/install.sh | sh
```

## Development

Install dev tools with [mise](https://mise.jdx.dev/getting-started.html).

```sh
mise trust
mise install
lefthook install	# installs git hooks
```

Then, build and run the CLI.

```sh
cargo run -p noos-cli -- --help
cargo run -p noos-cli -- net
```

Run standard checks.

```sh
cargo fmt --check				# checks formatting with rustfmt
cargo clippy --all-targets -- -D warnings	# runs linter with Clippy
cargo test					# runs all tests
```

## Releasing

1. Bump `version` under `[workspace.package]` in the workspace `Cargo.toml`.
2. Commit the change, with `Cargo.lock`.
3. The maintainer tags the commit `vX.Y.Z` and pushes the tag, for example
   `git tag v0.1.0 && git push origin v0.1.0`.
4. dist's workflow (`.github/workflows/release.yml`) builds the four targets
   and publishes the GitHub release with the archives and their checksums.

Each build job first checks that the tag is exactly `vX.Y.Z` and fails
otherwise. After changing `dist-workspace.toml` or `.github/build-setup.yml`,
run `mise x -- dist generate` to generate `.github/workflows/release.yml`, and
commit the result. CI fails when they no longer match.

## License

MIT, see [LICENSE](LICENSE).
