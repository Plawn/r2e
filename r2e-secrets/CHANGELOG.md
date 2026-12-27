# Changelog

All notable changes to `r2e-secrets` are documented here.

## [Unreleased]

## [0.2.0] - 2026-12-27

### Added

- Initial release of `r2e-secrets`:
  - Core engine (`default-features = false`, zero HTTP dependencies):
    `SecretFetcher`, `SecretCache`, `PollingConfig`, and `PollingSecretEngine`
    implementing `r2e_core::SecretSource` with TTL caching, cache-bypassing
    on-demand `refresh()` and `refresh_batch()`, jittered polling with capped
    exponential backoff on errors, deleted-secret detection, atomic `set_many`
    rotation, and `is_stale()` / `mark_healthy()` propagation.
  - `http` feature: `HttpAuth`, `TokenExchanger` / `TokenManager` (proactive
    single-flight renewal + transparent `401` retry), `load_ca_cert_pem`,
    URL-redacted transport errors (`without_url()`), and the generic
    `HttpJsonSecretProvider` (`bulk` and RFC 3986-encoded `per-key` JSON modes,
    `enabled: false`, `ca-cert-path`).
  - `infisical` feature: `InfisicalSecretProvider` & `InfisicalConfig` for
    Infisical API v3 (Universal Auth or static token, `enabled: false`,
    `recursive`, `ca-cert-path`, single-call batch fetch, single-secret
    on-demand refresh, YAML-driven configuration).

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).

