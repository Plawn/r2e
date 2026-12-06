# Lot Q1 — r2e-cache, r2e-openapi, r2e-static, r2e-utils

Baseline: run 46878474115 (2026-12-02).

| Crate | Before | After |
|---|---|---|
| r2e-cache | 6 | 3 equivalent |
| r2e-openapi | 1 | 0 |
| r2e-static | 8 | 1 equivalent |
| r2e-utils | 10 | 2 equivalent |
| **Total** | **25** | **6, all equivalent** |

**One production bug found and fixed:** `EmbeddedFrontendBuilder::base_path("/")`
answered 404 for every path except `/` (see r2e-static below).

Checked locally, on every mutant of the touched files rather than just the
baseline list:
- `r2e-cache/src/lib.rs`: 3 missed, 14 caught.
- `sanitize_schema`: 3 caught.
- `r2e-static/src/lib.rs`: 1 missed, 31 caught.
- `r2e-utils/src/interceptors.rs`: 2 missed, 17 caught.

CI verification uses the labels `mutants:r2e-cache`, `mutants:r2e-openapi`,
`mutants:r2e-static` and `mutants:r2e-utils`.

## r2e-cache

`TtlCache` has no way to count its entries, so `evict_expired` could be
replaced by `()` without any test noticing. A `#[doc(hidden)] pub fn
entry_count` now exposes the raw size, expired entries included.

| Mutant(s) | Test |
|---|---|
| `lib.rs:97` `evict_expired` → `()` | `evict_expired_drops_expired_entries_without_a_read` (zero TTL) |
| `lib.rs:98` `<` → `==`, `>` | `evict_expired_keeps_live_entries` |

### Equivalent (3)

These are `TtlCache::get` (`lib.rs:70`), `evict_expired` (`:98`) and
`InMemoryStore::get` (`:175`, which was `:168` before `entry_count` was
added). The mutation is `inserted.elapsed() < ttl` → `<=`. The two
comparisons differ only when the elapsed time equals the TTL to the
nanosecond, which a test can neither arrange nor observe.

## r2e-openapi

| Mutant | Test |
|---|---|
| `builder.rs:24` delete the `Value::Array` arm of `sanitize_schema` | `spec::defs_references_inside_arrays_are_rewritten` (`anyOf` of `#/$defs/…` refs) |

## r2e-static

**Bug:** `base_path` trimmed trailing slashes only when the path was longer
than one character, so `"/"` stayed as the prefix. The fallback then stripped
`/` from `/style.css` and got `style.css`, which neither is empty nor starts
with `/`, so the request was refused with a 404. A test asserting the
behaviour was the only way to kill the `p.len() > 1` → `>=` mutant, and that
test failed on the original code. `base_path` now trims slashes on both ends,
and an empty result means no base path. The `len()` comparison is gone, and
so are its three mutants (`lib.rs:312` `>` → `<`, `==`, `>=`). The fix has a
`Fixed` entry in `r2e-static/CHANGELOG.md`.

| Mutant(s) | Test |
|---|---|
| `lib.rs:312` (code rewritten; the new code's mutants are caught) | `base_path_is_normalized` (`/docs/`, `docs`, `/docs//`, `/`, `""`) |
| `lib.rs:53` `bytes_to_hex` → `"xyzzy"`, `String::new()` | `etag_is_the_hex_sha256_of_the_file` |
| `lib.rs:522` `into_routes` → `Default` | `into_routes_serves_files_when_nested` |
| `lib.rs:569` segment-boundary guard → `true` | `base_path_matches_whole_segments_only` (`/docsx/…` is a 404, not the SPA fallback) |

### Equivalent (1)

- `lib.rs:100`, `s.contains(',') || file_size == 0` → `&&`. Both halves of
  the guard are redundant with the parsing that follows. A comma always ends
  up inside a number that `u64::from_str` refuses, whichever branch handles
  the header. For an empty file every branch refuses on its own: `n >
  file_size` holds for a suffix range, and `start >= file_size` holds for
  the other two forms. The guard is an early exit and changes no result.

## r2e-utils

Nothing asserted what `Logged` and `Timed` log, so their logging could be
removed entirely. The tests now install a minimal `tracing::Subscriber`
written in the test file (no `tracing-subscriber` dev-dependency). It is
installed per thread with `set_default`, so the async tests run on a
`current_thread` runtime.

| Mutant(s) | Test |
|---|---|
| `interceptors.rs:18` `log_at_level` → `()` | `log_at_level_emits_at_each_level` |
| `interceptors.rs:30` `log_args_at_level` → `()` | `logged_logs_entry_and_exit_at_its_level`, `timed_logs_the_elapsed_time` |
| `interceptors.rs:182` threshold guard → `true` / `false`, `<=` → `>` | `timed_logs_only_above_its_threshold` (silent under 60 s, logged over 0 ms after a 5 ms call) |
| `interceptors.rs:254` `full_key` → `"xyzzy"`, `String::new()` | `cache_keys_are_per_method_without_a_group` |
| `interceptors.rs:255` delete `!` (empty group filter) | `cache_keys_are_per_method_without_a_group` (`group("")` is no group), `cache_keys_use_the_group_prefix` |

### Equivalent (2)

- `interceptors.rs:55` `Logged::info` → `Default::default()` and `:129`
  `Timed::info` → `Default::default()`. `Default` delegates to `new()`,
  which builds exactly what `info()` builds: `Info`, and no threshold for
  `Timed`.
