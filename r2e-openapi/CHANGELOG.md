# Changelog — r2e-openapi

All notable changes to `r2e-openapi` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-openapi-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.14.0] - 2026-12-27

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).

## [0.13.0] - 2026-12-16

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).

## [0.12.1] - 2026-11-29

### Changed

- Crate README refreshed in the documentation audit (#171). No code change.

## [0.12.0] - 2026-11-24

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).

## [0.11.0] - 2026-11-22

### Changed

- A parameter is documented with `ParamInfo::schema` when the route metadata
  carries one (#1441), and with `{ "type": param_type }` otherwise. Specs
  generated from `#[derive(Params)]` / `Path<T>` therefore publish enum values
  and numeric bounds, and primitive parameters gain their `format` (`int64`,
  `uint32`, …) and `minimum: 0` for unsigned integers.

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).

## [0.10.1] - 2026-11-17

### Fixed

- Specs built from `#[routes]` metadata follow the `r2e-macros` fixes of
  #1272: a tuple `Path<(A, B)>` documents one path parameter per placeholder,
  and the success status defaults to 200 for every verb (a `DELETE` returning
  `Json<T>` is documented with its body instead of a body-less 204). No change
  to the builder itself.

## [0.10.0] - 2026-11-10

### Added

- `OpenApiPlugin` is on the typed-config contract (#1288): `type Config =
  OpenApiPluginConfig`, prefix `openapi` — `title`, `version`, `description`,
  `docs-ui`, plus `openapi.enabled` (`false` mounts neither `/openapi.json`
  nor `/docs`). `OpenApiPlugin::default()` is file-driven;
  `OpenApiPlugin::new(config)` keeps title / version / docs-ui explicit and
  lets an unset `description` fall through to the file.

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).

## [0.9.1] - 2026-11-04

### Changed

- Re-pins `r2e-macros` 0.10.0 (#1213 / #1215, a codegen-contract break cut
  with `--no-propagate`): a registry build resolves a single macro crate
  version next to `r2e-core` 0.9.2. No API change.

## [0.9.0] - 2026-10-31

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Changed

- Built against the `Routes` newtype of `r2e-core` / `r2e-http` (breaking
  there: `docs/migration/routes-newtype.md`); this crate's own API is
  unchanged.

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).

## [0.7.2] - 2026-10-24

### Changed

- No library change. The test suite gains the end-to-end check that a
  `#[derive(Params)]` last argument raises no `MissingRequestBody` warning
  (#1170); the crate is re-cut so the published source matches the tagged tree
  (a release leaves nothing behind).

## [0.7.1] - 2026-10-15

### Fixed

- Depends on `r2e-macros` 0.7.0 so a registry build resolves a single macro
  crate version next to `r2e-core` 0.7.1. No API change (#1092).

## [0.7.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).

