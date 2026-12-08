---
topic: sse
features: core
tokens: ~1600
requires: core-concepts
---

## SSE (Server-Sent Events)

### TL;DR

- Mark the method `#[sse("/path")]` and return a `Stream<Item = Result<SseEvent, Infallible>>`. Keep-alive is on by default; `#[sse("/path", keep_alive = 15)]` sets the interval in seconds, `keep_alive = false` disables it.
- Inject `SseBroadcaster` and return `self.sse_broadcaster.subscribe()`; the broadcaster is an ordinary bean — `.provide(SseBroadcaster::new(128))`.
- `SseTopic<E>` is the typed per-event topic fed by the EventBus→SSE bridge.
- One stream per entity (per-run logs, per-user feeds): inject `SseRooms<K>` and `subscribe(key)`; call `remove(&key)` / `reap_empty()` so rooms do not grow unbounded.
- A slow subscriber silently drops events by default; `subscribe_lagged("lagged")` emits a synthetic event carrying the dropped count instead.
- Streams from `#[sse]` are wrapped in `take_until(shutdown)` automatically — nothing to write or inject; a stream that must outlive the drain cannot use `#[sse]`.
- To refuse before the stream opens (400/404/403…), return `Result<impl Stream<…>, E>` from the `#[sse]` method: `Err(e)` is answered as `e`'s normal response, `Ok(stream)` is streamed as usual. Do NOT fall back to `#[get]` + `Sse<…>` for that — it loses the shutdown wrapper and the declared keep-alive.
- The shutdown token fires AFTER `on_drain` hooks return: never wait for `#[sse]` streams to end inside `on_drain` (it hangs); end them yourself with your own `CancelToken` bean if the hook needs them gone.

```rust
use std::convert::Infallible;
use r2e::http::response::SseEvent;
use r2e::web::sse::SseBroadcaster;

#[controller(path = "/sse")]
pub struct SseController {
    #[inject] sse_broadcaster: SseBroadcaster,
    #[inject] user_events: SseTopic<UserCreatedEvent>,   // typed topic (see events bridge)
}

#[routes]
impl SseController {
    #[sse("/events")]
    async fn events(&self) -> impl futures_core::Stream<Item = Result<SseEvent, Infallible>> {
        self.sse_broadcaster.subscribe()
    }
}
# fn main() {}
```

Provide the broadcaster: `.provide(SseBroadcaster::new(128))`.

**`#[sse]` streams end at shutdown, by default.** The generated route wraps the
stream in `take_until(shutdown)` using the app's `rt::ShutdownToken` (resolved
once per route at registration, not per request), so an idle subscriber does not
hold the HTTP drain open until `drain_timeout` expires. Nothing to write in the
handler and nothing to inject; a stream that must outlive the drain has to be
served outside `#[sse]`.

That token is cancelled only after the `on_drain` hooks and the plugins' stop
hooks have returned. During `on_drain` the streams are still open (send a last
event from there if you want one), and a hook that waits for them to finish on
their own never returns — `on_drain` has no timeout. A hook that needs the
streams gone ends them itself: provide your own `r2e::rt::CancelToken` in a
newtype bean, `take_until(token.clone().cancelled_owned())` in the handler
(`futures_util::StreamExt`), and `cancel()` it from the hook.

### Refusing before the stream opens

An `#[sse]` method may return `Result<S, E>`: validate first, answer a typed
error, open the stream only on `Ok`.

```rust
use std::convert::Infallible;
use r2e::http::response::SseEvent;
use r2e::web::sse::SseRooms;

#[controller(path = "/runs")]
pub struct RunEventsController {
    #[inject] logs: SseRooms<u64>,
}

#[routes]
impl RunEventsController {
    #[sse("/{id}/events")]
    async fn events(
        &self,
        Path(id): Path<String>,
    ) -> Result<impl futures_core::Stream<Item = Result<SseEvent, Infallible>>, HttpError> {
        let id: u64 = id
            .parse()
            .map_err(|_| HttpError::bad_request("unreadable run id"))?;
        if id == 0 {
            return Err(HttpError::not_found("no such run"));
        }
        Ok(self.logs.subscribe(id))
    }
}
# fn main() {}
```

- `Err(e)` → `e`'s own response (`404 {"error":"no such run"}`), not an event
  stream. `E` is anything a verb route can return as an error: `HttpError`, a
  `#[derive(ApiError)]` enum, any `IntoHttpResponse` type.
- `Ok(stream)` → same as a bare stream: `Sse`, the declared `keep_alive`, the
  shutdown wrapper.
- `E` is the route's error envelope exactly as on `#[get]`: with an envelope
  `E`, framework rejections (bad `Path`/`Query`, identity, guards) render
  through it and OpenAPI documents it (llm/error-handling.md).
- Spell the type `Result<S, E>` with both arguments; an alias (`JsonResult<S>`,
  a crate-local `Result<S>`) is not recognised and fails to compile.

### Sending, lag, rooms

All of these are in the prelude (`r2e::web::sse::*`).

| API | Purpose |
|-----|---------|
| `SseBroadcaster::new(cap)` | App-scoped broadcast channel (a bean); `subscriber_count()`, `capacity()` |
| `.send(data)` / `.send_event(name, data)` | Broadcast a data-only / named event; `Err` when nobody is subscribed |
| `.subscribe()` | `SseSubscription` (a `Stream<Item = Result<SseEvent, Infallible>>`); lagged events skipped silently |
| `.subscribe_lagged(name)` | Emit `event: <name>` with `data: <dropped count>` when the subscriber lags |
| `.subscribe_with(LagPolicy::Silent \| LagPolicy::Synthetic(name))` | The general form of the two above |
| `SseTopic<E>::new(cap)` | Typed topic: `publish(&e)` serializes `E`; `with_event_name(..)`, `subscribe*` as above |
| `SseRooms<K>::new(cap)` | Per-key broadcasters, created lazily: `room(key)` (the `SseBroadcaster`), `subscribe(key)` / `subscribe_lagged(key, name)` / `subscribe_with(key, policy)`, `remove(&key)`, `reap_empty() -> usize`, `room_count()` |

```rust
use std::convert::Infallible;
use r2e::http::response::SseEvent;
use r2e::web::sse::SseRooms;

#[controller(path = "/runs")]
pub struct RunLogController {
    #[inject] logs: SseRooms<String>,   // .provide(SseRooms::<String>::new(256))
}

#[routes]
impl RunLogController {
    #[sse("/{id}/logs", keep_alive = 15)]
    async fn logs(
        &self,
        Path(id): Path<String>,
    ) -> impl futures_core::Stream<Item = Result<SseEvent, Infallible>> {
        self.logs.subscribe_lagged(id, "lagged")
    }
}

// Producer side (a bean or a background job):
fn log_line(logs: &SseRooms<String>, run: &str, line: &str) {
    let _ = logs.room(run.to_string()).send_event("log", line);
}
# fn main() {}
```
