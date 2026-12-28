# Changelog — r2e-static

All notable changes to `r2e-static` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-static-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

### Added

- `StaticFiles<E>` — the embedded files as a **bean**. Provide it
  (`.provide(StaticFiles::<Assets>::new())`), inject it in a controller and
  answer with `files.serve(path, &headers)`: the frontend is then an ordinary
  group of routes under the controller's prefix, so `#[guard]`, `#[intercept]`
  and `#[roles]` apply to it. Same lookup, SPA fallback, cache headers,
  ETag/304, range and `.br`/`.gz` negotiation as the plugin;
  `StaticFiles::configured(|files| ..)` takes the builder options. This
  replaces nesting `into_routes()` inside `with_layer_fn` to put a gate around
  a frontend.
- `EmbeddedFrontend::mount(prefix)` — the routes of the frontend under a
  prefix, `<prefix>/` included, without an application fallback.

### Fixed

- `EmbeddedFrontend` with a `base_path` no longer takes the application's
  fallback: it is mounted under the prefix. Requests outside the prefix get
  the application's own 404 (and its error envelope) instead of the plugin's,
  and the app can declare a `#[fallback]` next to it — that combination used
  to panic at boot. Without a `base_path` nothing changes.

## [0.14.0] - 2026-12-27

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).

## [0.13.0] - 2026-12-16

### Fixed

- `EmbeddedFrontendBuilder::base_path("/")` (or `""`) now mounts at the root,
  as if no base path were set. It used to keep `"/"` as the prefix, so the
  strip removed every path's leading slash and all files but `/` answered 404.

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).

## [0.12.0] - 2026-11-24

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).

## [0.11.0] - 2026-11-22

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).

## [0.10.0] - 2026-11-10

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).

## [0.9.0] - 2026-10-31

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Breaking

- `EmbeddedFrontend::into_router()` → `into_routes()`, returning
  `r2e_core::http::Routes` (see `docs/migration/routes-newtype.md`).

### Changed

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).

## [0.7.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).

