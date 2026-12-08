# Releasing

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
