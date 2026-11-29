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

On Windows, download `noos-cli-x86_64-pc-windows-msvc.zip` from the latest
release, for example with gh, and unpack it. The folder in it holds
`noos.exe`: put that folder on your `PATH`.

```powershell
gh release download --repo redrossa/noos --pattern noos-cli-x86_64-pc-windows-msvc.zip
Expand-Archive noos-cli-x86_64-pc-windows-msvc.zip -DestinationPath .
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex
```

## Developing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).
