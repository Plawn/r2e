# Changelog — r2e-scheduler

All notable changes to `r2e-scheduler` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-scheduler-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.14.0] - 2026-12-27

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.16.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-executor` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.14.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-test` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.15.0/r2e-test/CHANGELOG.md)).

## [0.13.0] - 2026-12-16

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.13.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-test` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.14.0/r2e-test/CHANGELOG.md)).

## [0.12.1] - 2026-11-29

### Changed

- Crate README and crate-level rustdoc refreshed in the documentation audit (#171). No code change.

## [0.12.0] - 2026-11-24

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-test` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.13.0/r2e-test/CHANGELOG.md)).
- Built against `r2e-executor` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.12.0/r2e-executor/CHANGELOG.md)).

## [0.11.0] - 2026-11-22

### Added

- `r2e_scheduler::testing` (feature `testing`): `SchedulerTestExt` gives
  `TestApp` an `app.scheduler()` handle. `run("job").await` fires one tick of a
  scheduled job on the executor pool and returns once it has finished — the
  `skip_if` predicate is honoured (`TickOutcome::Skipped`), `ScheduledJobInfo`
  stats move as under the driver, and a panicking job panics the test.
  `jobs()` / `job(name)` read the stats. A test boot still starts no driver:
  nothing ticks on a timer.

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.11.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-test` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.12.0/r2e-test/CHANGELOG.md)).

## [0.10.0] - 2026-11-10

### Added

- `ScheduleConfig` now derives `Clone`, `Debug`, `PartialEq` and `Eq`, so a
  `#[config("…")] cadence: ScheduleConfig` field can be handed to
  `#[scheduled(schedule = "method")]` by value (#1181).

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.10.0/r2e-executor/CHANGELOG.md)).

## [0.9.0] - 2026-10-31

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.9.0/r2e-executor/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Changed

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.8.0/r2e-executor/CHANGELOG.md)).

## [0.7.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.7.0/r2e-executor/CHANGELOG.md)).

