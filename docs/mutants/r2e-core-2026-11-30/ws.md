# r2e-core mutation lot 4 — WebSocket / SSE (2026-11-30)

Scope: `src/web/ws.rs`, `src/web/sse.rs`, `src/builder/ws_sessions.rs` — the 42
mutants still missed by the 2026-11-25 run.

| | before | after |
|---|---|---|
| caught | 0 | 40 |
| missed | 42 | 2 |

## Tests added

- `tests/http/ws.rs`
  - `broadcast_surface`: `WsBroadcaster::send` / `send_json` / `send_from` /
    `send_json_from` (sender excluded, others reached), distinct `client_id`s,
    `is_empty` around a pending message, `WsRooms::is_empty`, and a reap with
    one subscribed room among two empty ones (the 1-of-2 shape could not tell
    `>` from `==`).
  - `stream_surface` (live socket): negotiated `protocol()` / none,
    `shutdown_token()` absent / identical to the given token,
    `send_json` + `send_binary`, `next_text` / `next_json` skipping binary
    frames, decoding, JSON error, end on close, oversized message reported as
    `WsError::Recv`, `on_each` echo + stop on close, `run_ws_handler` hook
    order, `Sink::close` sending a close frame.
- `tests/http/sse.rs`: `SseBroadcaster::len` / `is_empty`, `SseTopic::capacity`
  / `subscriber_count`, `SseRooms::is_empty`, asymmetric reap.
- `tests/runtime/ws_shutdown.rs`: a served app arms `WsSessions`, shutdown
  disarms it.

## Remaining (equivalent)

- `delete match arm Ok(Message::Close(_)) in WsStream::next_text` (ws.rs:536)
- `delete match arm Ok(Message::Close(_)) in WsStream::next_json` (ws.rs:553)

Without the arm the loop `continue`s into `next()`, and the underlying stream
always yields `None` after a close frame, so the method still returns `None`.
The arm is kept for readability.
