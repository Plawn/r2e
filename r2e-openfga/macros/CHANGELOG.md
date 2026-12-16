# Changelog — r2e-openfga-macros

All notable changes to `r2e-openfga-macros` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-openfga-macros-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../../CHANGELOG.md).

## [Unreleased]

## [0.6.2] - 2026-12-16

### Fixed

- New hidden entry point `__r2e_openfga_model_with_crate!((<path>) …)`, used
  by `r2e_openfga::model!` to pass `$crate` instead of resolving the runtime
  from the caller's manifest, which picked a dev-only `r2e-openfga` over the
  facade the lib actually sees (#1648). Calling `r2e_openfga_macros::model!`
  directly still resolves through the manifest, unchanged.

## [0.6.1] - 2026-11-29

### Changed

- Crate README and crate-level rustdoc refreshed in the documentation audit (#171). No code change.

