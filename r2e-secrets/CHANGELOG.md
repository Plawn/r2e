# Changelog

All notable changes to `r2e-secrets` are documented here.

## [Unreleased]

### Added

- Initial release of `r2e-secrets`:
  - Core engine (`default-features = false`, zero HTTP dependencies):
    `SecretFetcher`, `SecretCache`, `PollingConfig`, and `PollingSecretEngine`
    implementing `r2e_core::SecretSource` with TTL caching, cache-bypassing
    on-demand `refresh()`, jittered polling, atomic `set_many` rotation, and
    `is_stale()` / `mark_healthy()` propagation.
  - `http` feature: `HttpAuth`, `TokenExchanger` / `TokenManager` (proactive
    single-flight renewal + transparent `401` retry), `HttpClientConfig`, and
    the generic `HttpJsonSecretProvider` (`bulk` and `per-key` JSON modes).
  - `infisical` feature: `InfisicalSecretProvider` & `InfisicalConfig` for
    Infisical API v3 (Universal Auth or static token, single-call batch fetch,
    single-secret on-demand refresh, YAML-driven configuration).
