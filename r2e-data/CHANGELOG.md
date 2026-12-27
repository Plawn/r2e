# Changelog

All notable changes to `r2e-data` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-27

### Added

- Shared datasource primitives (`DataSourceTag`, `DefaultDataSource`, `datasource_tag!`, `DataSourceConfig`, `RotatingPoolCore`, `datasource_health_name`, and optional `tenant::DsnLookup`) shared by `r2e-data-sqlx` and `r2e-data-diesel`.

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-tenant` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.14.0/r2e-tenant/CHANGELOG.md)).

