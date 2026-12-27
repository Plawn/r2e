# Changelog

All notable changes to `r2e-data` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Shared datasource primitives (`DataSourceTag`, `DefaultDataSource`, `datasource_tag!`, `DataSourceConfig`, `RotatingPoolCore`, `datasource_health_name`, and optional `tenant::DsnLookup`) shared by `r2e-data-sqlx` and `r2e-data-diesel`.
