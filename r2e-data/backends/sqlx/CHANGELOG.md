# Changelog — r2e-data-sqlx

All notable changes to `r2e-data-sqlx` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-data-sqlx-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../../../CHANGELOG.md).

## [Unreleased]

## [0.14.0] - 2026-12-27

### Changed

- The datasource primitives shared with `r2e-data-diesel` (`DataSourceTag`,
  `DefaultDataSource`, `datasource_tag!`, `DataSourceConfig`) now live in the new
  `r2e-data` crate and are re-exported from here under the same names (#242).
- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-data` 0.2.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-v0.2.0/r2e-data/CHANGELOG.md)).
- Built against `r2e-tenant` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.14.0/r2e-tenant/CHANGELOG.md)).

## [0.13.0] - 2026-12-16

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.13.0/r2e-tenant/CHANGELOG.md)).

## [0.12.1] - 2026-11-29

### Changed

- Crate README refreshed in the documentation audit (#171). No code change.

## [0.12.0] - 2026-11-24

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.12.0/r2e-tenant/CHANGELOG.md)).

## [0.11.0] - 2026-11-22

### Added

- Rollback-only pools, for per-test rollback: `DbPool::rollback_only(url)` and
  `rollback_only_pool::<DB>(url)` (a plain `sqlx::Pool<DB>`) hold one
  connection inside a transaction nothing commits. The app's `begin` — and so
  every managed `Tx` / `DbTx` — is a savepoint in it, and the database rolls
  everything back when the pool is dropped. Pinned from a test with
  `TestResource::configure` + `override_bean`.

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.11.0/r2e-tenant/CHANGELOG.md)).

## [0.10.0] - 2026-11-10

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.10.0/r2e-tenant/CHANGELOG.md)).

## [0.9.0] - 2026-10-31

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.9.0/r2e-tenant/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Changed

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.8.0/r2e-tenant/CHANGELOG.md)).

## [0.7.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.7.0/r2e-tenant/CHANGELOG.md)).

