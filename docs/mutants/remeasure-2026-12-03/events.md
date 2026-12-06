# Lot V1 — r2e-events

Baseline (remeasure 2026-12-03, `cargo mutants -p r2e-events`): 210 mutants,
**60 missed**, 7 timeouts. After this lot (local run, same command): **9 missed**,
156 caught, 38 unviable, 7 timeouts. Tests only, plus `r2e-core/test-util` as a
dev-dependency for the paused-clock reconnect tests.

## Killed

| Area | Tests | Mutants |
|---|---|---|
| `backend/watermark.rs` | `backend_watermark.rs`: ack after nack, nack of a never-received offset, lowest nack wins in either order, nack drops acks above the pin and keeps those below, `clear` resets every partition | `on_receive` `>=`, `on_nack` → (), `on_nack` `<` → `==`/`>`, `clear` → () |
| `backend/state.rs` | `backend_state.rs`: shutdown flag, consecutive handler ids, ensured topics, `cancel_all_pollers`, JSON registration (first-subscriber flag + decode), `configure_handler` with/without hint, exponential retry timing, completion forwarder | `check_shutdown`, `next_handler_id`, `register_poller_cancel`, `is_topic_ensured`/`set_topic_ensured`, `register_handler`, filter `!`, `configure_handler` (+ both `==`), `invoke_with_retry` `*`, `cancel_all_pollers`, `spawn_completion_forwarder` |
| `backend/topic.rs` | explicit topics win over the type name, uniform `instance_id` popcount | `register`, `register_by_type_id`, `get`, `instance_id` `^` → `|`/`&` |
| `backend/metadata_codec.rs` | `event_id.rs`: timestamp decoded, foreign headers ignored | `HEADER_TIMESTAMP` arm, user-prefix guard |
| `backend/pending.rs` | `pending.rs`: guard id, non-empty map, bounded `complete_reply` | `is_empty`, `PendingGuard::id` |
| `backend/reconnect.rs` | `reconnect.rs` on a paused clock: doubling backoff, short run keeps doubling, healthy run resets to 1 s | `>` → `<`/`==`, both `*` → `/` |
| `lib.rs` / `backend/mod.rs` | `event_id.rs`: process id prefixes event ids, `RequestOptions::with_metadata`, default `Event::topic`, `EmitReceipt::confirm` error | `generate_process_id`, both `process_id`, `with_metadata`, `Event::topic`, `confirm` |
| `local.rs` | `event_bus.rs`: `concurrency_limit` while a handler runs | `+` → `-`, `active_handlers` → 0 |

## Remaining (9) — all equivalent / unreachable

| Mutant | Why it survives |
|---|---|
| `lib.rs:272` `\|` → `^` in `compose_event_id` | Process id is shifted left 64 bits, the counter fills the low 64: the operands never share a bit, so `\|` = `^`. |
| `local.rs:189` guard `!entries.is_empty()` → true | An emptied entry list (after unsubscribe) just builds metadata and spawns nothing; the only effect is one allocation. |
| `local.rs:193` delete inner `!` in the filter | `LocalEventBus` never sets a filter (`filter: None` at subscription, no `configure_handler` override): unreachable. |
| `local.rs:466` `>` → `>=` in `shutdown` | With zero in flight the wait loop returns on its first check: same result. |
| `reconnect.rs:48` `>` → `>=` | Differs only when the attempt lasts exactly `backoff * 4` (std `Instant`, nanosecond resolution). |
| `state.rs:589` `&&` → `\|\|` (`has_dlq`) | Only decides whether the payload is pre-copied; the DLQ publish still needs both a topic and a publisher. Allocation only. |
| `watermark.rs:107` `>` → `>=` in `on_ack` retain | Keeps the just-committed offset in `pending_acked`; the `stored` guard returns `None` for it afterwards. Memory only. |
| `watermark.rs:125` `<` → `<=` | Equal offset re-sets `min_nacked` to the same value. |
| `watermark.rs:129` `<` → `<=` | Keeps an acked offset equal to the pin; commits only read `range(..pin)`, so it is never reported. Memory only. |

## Timeouts (7) — by construction

`local.rs:83` (`InFlightGuard::drop` → (), `==` → `!=`), `local.rs:153` (`wait_idle` `==` → `!=`),
`pending.rs:65/83` (`complete`/`complete_reply` → ()), `reconnect.rs:43` (`||` → `&&`, delete `!`):
each turns a wait or the reconnect loop into a hang. The new tests bound the waits they add with
`rt::timeout`, but older tests that await without a bound still hang first. A timeout counts as
detected, not missed.
