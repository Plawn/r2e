# Lot R1: r2e-tracing

The baseline (re-measure run 46878474115) had **37 missed**. After this lot, **5 are left: 4
equivalent and 1 unobservable through `install`**.
Local run on the branch: 203 mutants, 169 caught, 29 unviable, 5 missed. This lot only adds tests.

Every scenario keeps its own target, because the forwarder is the process-global
subscriber. The new checks extend the existing targets.

## Killed

| Mutant(s) | Test |
|---|---|
| `Render::record_u64/i128/u128/f64/error` → `()` | `boot_flush`: a buffered event with `u64`, `i128`, `u128`, `f64`, `bool` and `&dyn Error` fields, flushed raw |
| `flush_boot_logs_to` `>` → `<` | `boot_flush`: 1030 buffered events flush 1024 lines plus the "6 boot log lines dropped" WARN |
| `BootLogs::drop` → `()`, `!` deleted | `boot_flush`: dropping a live handle while buffering empties the buffer |
| `RESERVED_BASE` `<<` → `>>`, `is_reserved` → `true`, `new_span` guard → `true` | `boot`: a `Spans` spy layer sees a post-install child (reserved parent alive) with contextual parent, and a post-install child of a real explicit parent with that parent |
| `Forwarder::record/record_follows_from/enter/exit` → `()`, every `delete !` | `boot`: post-install `record`, `follows_from` and `in_scope` reach the spy; `enter`, `record` and `follows_from` on the reserved span reach nothing (forwarding one panics in `Registry`) |
| `close_reserved` → `true`/`false`, `-=` → `+=`/`/=`, `>` → `>=`; `Forwarder::try_close` → `true`/`false` | `boot`: `Dispatch::clone_span` plus `try_close` on the reserved span and on a real one: `false` while a handle is open, `true` on the last |
| `Forwarder::max_level_hint` → `None` | `boot`: `LevelFilter::current()` is the installed stack's `DEBUG` |
| `DISABLED` guard → `false` in `register_callsite` / `max_level_hint` / `enabled` | `boot_disabled`: after a discard, `LevelFilter::current()` is `OFF`, `Dispatch::enabled` is `false` and `register_callsite` is `never`, each checked on its own (through the macros the three hide each other) |
| `MessageField::record_str` → `()`, `==` → `!=` | `install`: `Suppress` drops `message = "drop me"` (a `&str` message) but keeps an event whose *other* string field has that value |

## Remaining

| Mutant | Class | Why |
|---|---|---|
| `boot.rs:268` `\|\|` → `&&` in `is_reserved` | equivalent | The range check is a fast path in front of an exact map lookup, so membership doesn't change. |
| `boot.rs:268` `+` → `*` in `is_reserved` | equivalent | Same fast path: the bound only gets wider, and the map lookup still decides. |
| `boot.rs:562:22` `live && …` → `live \|\| …` in `BootLogs::drop` | equivalent | An inert handle means a foreign subscriber won, so the buffer is empty and the flush writes nothing. |
| `boot.rs:562:48` `… && !DISABLED` → `\|\|` in `BootLogs::drop` | equivalent | It only adds flushes after the install or a discard. Then the buffer has been taken or cleared, and `DROPPED` is 0, so nothing is written. |
| `Forwarder::on_register_dispatch` → `()` | unobservable through `install` | `take_over` passes the global dispatch on to the target. But the only stack `install` builds puts contributed layers in a `Vec<BoxedLayer>`, and tracing-subscriber 0.3.23's `Vec` layer doesn't forward `on_register_dispatch`. `EnvFilter` and `Registry` ignore it. **Finding:** a contributed layer that relies on `on_register_dispatch` never receives it. That is a limit of the `Vec` impl, not of the forwarder. |
