# Changelog — r2e-cache

All notable changes to `r2e-cache` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-cache-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.6.3] - 2026-12-27

### Added

- `InMemoryStore::with_max_entries` / `shared_with_max_entries`: optional capacity bound
  (expired entries are swept first, then a bounded batch is evicted), and
  `InMemoryStore::evict_expired` (#239).
- Synchronous fast paths on `CacheStore` (`try_get_sync`, `try_set_sync`,
  `try_remove_sync`, `try_remove_by_prefix_sync`), with defaults that fall back to the
  async methods: existing backends need no change (#239).

## [0.6.2] - 2026-12-16

### Changed

- No functional change: mutation-testing lot Q1 (#202) added tests and a
  `#[doc(hidden)]` `TtlCache::entry_count` they read. Re-released so the
  registry carries what the repository ships.

## [0.6.1] - 2026-11-29

### Changed

- Crate README and crate-level rustdoc refreshed in the documentation audit (#171). No code change.

