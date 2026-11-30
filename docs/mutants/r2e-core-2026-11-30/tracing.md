# r2e-core follow-up — lot 3: tracing, HttpTrace, Cors (2026-11-30)

Scope: the 46 mutants of `builtins/cors.rs`, `builtins/http_trace.rs`,
`runtime/http_trace.rs` and `runtime/tracing.rs` left missed by the
2026-11-25 run (`../r2e-core-2026-11-25/missed-candidates.txt`).

Recheck: 52 mutants (the old ones, matched by name, plus every mutant of the
reshaped `install_summary` / `tracing_source` / `install_tracing`):
**50 caught, 2 missed, 0 timeout.**

## What changed

- **Cors** (`tests/http/plugins.rs`): every builder setter is checked against
  the resolved settings; `Cors::custom` is booted with an invalid `cors:`
  section and must install the given layer as-is.
- **HttpTrace builder / presets** (`tests/http/http_trace.rs`): each knob
  contradicts the file and must win end to end (exclusions, request id,
  path/query, captured headers, summary, request event); both preset entry
  points sit below the file.
- **Runtime value types**: `SpanState::get_arc`, `RequestOutcome::latency_ms`,
  `captured_headers` (order, skipped absent header, unrecorded when none is
  present).
- **`runtime/tracing.rs`**: `install_summary` now takes `RUST_LOG` and the
  stdout tty check as parameters (read by the caller), and the provenance
  match moved to `tracing_source`; both are `#[doc(hidden)] pub` and unit
  tested in `tests/runtime/tracing_config.rs` without touching the
  environment. The "layer(s) ignored" DEBUG (`tracing_install`) and WARN
  (`tracing_foreign`) lines are asserted, including silence when nothing was
  contributed.
- **`.cargo/mutants.toml`**: excludes the removed `ensure_tracing_installed` /
  `try_init_tracing_with_config` shims — their bound is unsatisfiable, no code
  can call them.

## Remaining (equivalent)

| Mutant | Why it cannot be killed |
|---|---|
| `HttpTrace::builder` → `Default::default()` | the body *is* `HttpTraceBuilder::default()` |
| `MakeRequestSpan::make_state` → `None` | the default body already returns `None` |
