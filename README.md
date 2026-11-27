# Noös - Private distributed harness for personal assistant agents

Noös (pronounced noo-os) runs on your existing devices, as nodes, and meshes
them into one private network. A *network* is the set of nodes that trust each
other, and a node is in at most one of them. Each node collects your activities
to build a digital twin of you. The goal is to make personal assistant agents
more effective by being highly tailored to your identity and habits. Absolutely
no data is shared with external entities; you own your own compute and data! We
highly encourage you to use Noös with locally run models.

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

## License

MIT, see [LICENSE](LICENSE).
