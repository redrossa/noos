# Noös

[![CI][ci-badge]][ci]
[![Release][release-badge]][releases]
[![License: MIT][license-badge]](LICENSE)

Private distributed harness for personal assistant agents

---

Noös (pronounced noo-os) runs on your existing devices, as nodes, and meshes
them into one private network. A *network* is the set of nodes that trust each
other, and a node is in at most one of them. Each node collects your activities
to build a digital twin of you. The goal is to make personal assistant agents
more effective by being highly tailored to your identity and habits. Absolutely
no data is shared with external entities; you own your own compute and data! We
highly encourage you to use Noös with locally run models.

## Getting started

### Install

On Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/redrossa/noos/main/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/redrossa/noos/main/install.ps1 | iex
```

### Quick start

On each device, start its node:

```sh
noos start
```

On the first device, make an invite, and use it on the second:

```sh
noos invite         # Device 1
noos join <invite>  # Device 2 with code from device 1
```

See all devices in your private network:

```sh
noos net
```

## Ideas

See what noos is for today and where it's heading in
[Uses of noos](https://github.com/redrossa/noos/discussions/89), and share
ideas in [Ideas](https://github.com/redrossa/noos/discussions/categories/ideas).

## Developing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

MIT, see [LICENSE](LICENSE).

[ci-badge]: https://github.com/redrossa/noos/actions/workflows/ci.yml/badge.svg?branch=main
[ci]: https://github.com/redrossa/noos/actions/workflows/ci.yml
[release-badge]: https://img.shields.io/github/v/release/redrossa/noos
[releases]: https://github.com/redrossa/noos/releases
[license-badge]: https://img.shields.io/github/license/redrossa/noos
