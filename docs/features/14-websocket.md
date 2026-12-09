# Feature 14 — WebSocket

## TL;DR

Native WebSocket endpoints in controllers — enable the `ws` feature (types live in `r2e-core`). Annotate a method `#[ws("/path")]` and take a `WsStream` param; the HTTP upgrade is handled for you, with typed helpers for text/JSON/binary. Broadcast to all clients with an injected `WsBroadcaster` (`Clone + Send + Sync`), or use `WsRooms` for named on-demand rooms; `WsHandler` gives a structured `on_connect` / `on_message` / `on_close` lifecycle.


## Goal

Provide native WebSocket support within R2E controllers. The `#[ws]` attribute transforms a controller method into a WebSocket endpoint with automatic HTTP upgrade handling. The `WsStream`, `WsBroadcaster`, and `WsRooms` types offer an ergonomic API for sending, receiving, and broadcasting messages.

## Key Concepts

### WsStream

`WsStream` wraps Axum's `WebSocket` with typed helpers for common operations (text, JSON, binary). You never directly handle the upgrade mechanics.

### WsBroadcaster

`WsBroadcaster` broadcasts messages to all connected WebSocket clients. It is `Clone + Send + Sync` and can be injected via `#[inject]`.

### WsRooms

`WsRooms` manages named broadcast rooms. Each room is a distinct `WsBroadcaster`, created on demand.

### WsHandler

A lifecycle trait (`on_connect`, `on_message`, `on_close`) for structured WebSocket connection management.

## Usage

### 1. Configuration

WebSocket types live in `r2e-core` but are gated behind the `ws` feature. Enable it:

```toml
[dependencies]
r2e = { version = "0.3", features = ["ws"] }
```

```rust
use r2e::prelude::*;
use r2e::web::ws::WsStream;
```

### 2. Basic WebSocket Endpoint

Annotate a controller method with `#[ws("/path")]` and accept a `WsStream` parameter:

```rust
#[controller(path = "/ws")]
pub struct EchoController;

#[routes]
impl EchoController {
    #[ws("/echo")]
    async fn echo(&self, mut ws: WsStream) {
        ws.send_text("Welcome!").await.ok();
        ws.on_each(|msg| async move { Some(msg) }).await;
    }
}
```

The generated handler accepts a `WebSocketUpgrade`, calls `on_upgrade`, wraps the raw socket in a `WsStream`, and invokes the method. The upgrade is entirely transparent.

### Additional Extractors

WebSocket methods support the same Axum extractors as HTTP handlers. They are placed before the `WsStream` parameter:

```rust
#[ws("/{room}")]
async fn join(
    &self,
    Path(room): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    mut ws: WsStream,
) {
    let username = params.get("username").cloned().unwrap_or_default();
    ws.send_text(format!("Hello {username}, welcome to {room}")).await.ok();
    // ...
}
```

### 3. WsStream API

#### Sending Messages

| Method | Description |
|--------|-------------|
| `send(msg)` | Send a raw `Message` |
| `send_text(text)` | Send a text message |
| `send_json(&data)` | Serialize `data` to JSON and send as text |
| `send_binary(bytes)` | Send a binary message |

All send methods are async and return `Result<(), WsError>`.

```rust
ws.send_text("hello").await?;
ws.send_json(&MyPayload { value: 42 }).await?;
ws.send_binary(vec![0x01, 0x02]).await?;
```

#### Batching: `feed*` + `flush`

Every `send*` call queues **one** frame and flushes it to the socket right
away — the frame is on the wire when the future resolves. For bulk transport
(proxies, file streaming, many small frames), queue several frames with
`feed*` and push them in one write with `flush`:

| Method | Description |
|--------|-------------|
| `feed(msg)` | Queue a raw `Message` **without** flushing (awaits sink readiness / backpressure) |
| `feed_text(text)` | Queue a text message without flushing |
| `feed_binary(bytes)` | Queue a binary message without flushing — `Bytes` payload, no copy |
| `flush()` | Write every queued frame; a no-op when nothing is queued |
| `close()` | Flush, send a close frame, then wait for the peer's (bounded) |
| `close_with(code, reason)` | Same, with an application close code (`4000`–`4999`) and a reason |

```rust
for message in batch {
    ws.feed(message).await?;
}
ws.flush().await?;
```

### Closing a session

End a session with `close()` or `close_with(code, reason)` rather than by returning from the handler:

```rust
ws.close_with(4001, "ticket expired").await?;
```

Both run the **closing handshake**: after the close frame is written, the server keeps reading — and discarding — what the peer sends until the peer's own close frame arrives. This is what makes the close code reach a client that is still writing: a socket dropped with unread inbound frames is reset by the kernel, and a reset can destroy the close frame before the client reads it (it then sees an abnormal `1006` closure instead of your code). After either call, `next()` returns `None`.

One budget covers writing the close frame and waiting for the answer: `CLOSE_HANDSHAKE_TIMEOUT` (1 s), cut to `SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT` (150 ms) from the moment the app starts shutting down — the same budget as `WsWriter::close*` after a `split()`. The call returns `Ok(())` once the frame is written, answered or not; `Err(WsError::Closed)` when the frame could not be written in that time (a peer that stopped reading, whose socket is full); `Err(WsError::Send(_))` when the write failed. The session counts as closed either way.

When the **peer** closes first, `next()` writes the answer the socket queued, then yields the close frame, and returns `None` afterwards. So a loop may stop on `Message::Close` and drop the stream, as `on_each`, `next_text`, `next_json` and `run_ws_handler` do, and the client completes the closing handshake instead of seeing a reset. The write is bounded by the close budget above, as is the write of the `1009` answering an oversized message, on the stream and on the read half of a `split()`. `next()` is cancel-safe for what it yields: a call dropped during that wait (a `select!`) loses neither the close frame nor the receive error — the next call yields it at once — but may leave the answer unwritten. After the close frame, `send*` / `close_with` fail with `WsError::Send` (the socket is terminated, also for `into_inner()`) and `close()` returns `Ok(())`.

The handshake is not run when a close frame is sent by hand (`send(Message::Close(..))`), through the `Sink` impl, or on the raw socket from `into_inner()` — there the frame is written and the socket dropped as soon as the handler returns.

`feed` vs `send`: `send(msg)` is exactly `feed(msg)` + `flush()`. Frames are
delivered in `feed` order; a `send*` after some `feed*` flushes the whole queue.
There is no timer, no background writer and no implicit flush — nothing leaves
the process until you call `flush` (or a `send*`). The framework does **not**
cap what you queue between flushes: **bound the batch yourself** (frames and
bytes — e.g. 16 frames / 256 KiB) to keep memory and latency under control.

`WsStream` also implements `futures::Sink<Message>` (error type `WsError`), so
`SinkExt` combinators such as `send_all` / `forward` work on it directly.

#### Receiving Messages

| Method | Description |
|--------|-------------|
| `next()` | Receive the next raw `Message`, or `None` on close |
| `next_text()` | Receive the next text message, skipping non-text frames |
| `next_json::<T>()` | Receive and deserialize the next text message into `T` |

```rust
// Raw message loop
while let Some(Ok(msg)) = ws.next().await {
    match msg {
        Message::Text(t) => println!("received: {t}"),
        Message::Binary(b) => println!("binary: {} bytes", b.len()),
        Message::Close(_) => break,
        _ => {}
    }
}

// Typed JSON reception
while let Some(Ok(command)) = ws.next_json::<ClientCommand>().await {
    handle_command(command).await;
}
```

#### Message Loop Helper

`on_each` executes a callback for each incoming message until the connection closes. Returning `Some(msg)` sends a response, `None` sends nothing:

```rust
ws.on_each(|msg| async move {
    match msg {
        Message::Text(t) => Some(Message::Text(t.to_uppercase().into())),
        _ => None,
    }
}).await;
```

#### Reading and writing concurrently: `split()`

A session that reads and writes at the same time — a reader feeding a session, a writer draining a queue and sending pings — splits the stream into a `WsWriter` and a `WsReader`, each `Send`, to drive from two tasks:

```rust
#[ws("/doc/{id}")]
async fn doc(&self, Path(id): Path<String>, ws: WsStream) {
    let (mut writer, mut reader) = ws.split();
    let mut outbound = self.sessions.subscribe(&id);
    let over = CancelToken::new(); // r2e::rt::CancelToken
    let reader_done = over.clone();

    let pump = r2e::rt::spawn(async move {
        loop {
            r2e::rt::select! {
                // The reader loop ended: peer gone, app shutting down, session closed.
                _ = reader_done.cancelled() => break,
                frame = outbound.recv() => {
                    let Some(frame) = frame else { break };
                    if writer.send_binary(frame).await.is_err() {
                        break; // WsError::Closed once the session is closed
                    }
                }
            }
        }
    });

    while let Some(Ok(msg)) = reader.next().await {
        self.sessions.apply(&id, msg).await;
    }
    over.cancel();       // the subscription does not end with the socket: tell the writer
    let _ = pump.await;  // the handler is the session: it returns once both loops have
}
```

The reader loop is what ends the session: `reader.next()` stops yielding when the peer closes, when the app shuts down and when the session is closed. The writer task waits on its own queue, which none of those closes, so the handler tells it — here with a token; dropping the sending side of a channel the handler owns works as well. Without that, `pump.await` never returns and the session outlives its socket until `shutdown_grace_period` gives up on it.

| Half | Methods |
|------|---------|
| `WsWriter` | `send` / `send_text` / `send_json` / `send_binary`, `feed` / `feed_text` / `feed_binary`, `flush`, `close`, `close_with` |
| `WsReader` | `next`, `next_text`, `next_json`, `set_too_big_reason` |
| both | `protocol`, `shutdown_token`, `shutdown_requested` |

The halves keep everything `WsStream` does on its own, which a raw split after `into_inner()` loses:

- **Shutdown.** Both halves observe the app shutdown token. When it fires the session is closed with `1001 Going Away`, once, by whichever half is used first: `reader.next()` writes the frame, runs the closing handshake and returns `None`; a `writer` call writes it and fails with `WsError::Closed`.
- **Size limits.** `max_message_size` / `max_frame_size` are a property of the socket. The read half answers an oversized message with the `1009` close frame — worded by `set_too_big_reason`, set on the stream before the split or on the reader after — and yields the receive error, then `None`.
- **Closing.** `writer.close()` / `writer.close_with(code, reason)` bound the reason to 123 bytes and run the closing handshake. The peer's answer is read by the read half, which discards what arrives in the meantime and whose `next()` then returns `None`; if the read half was dropped, the write half reads the answer itself. One budget covers writing the close frame and waiting for the answer: `CLOSE_HANDSHAKE_TIMEOUT` (1 s), cut to `SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT` (150 ms) from the moment the app starts shutting down. The call returns `Ok(())` once the frame is written, answered or not, and `Err(WsError::Closed)` when the session was already closed or when the frame could not be written in that time (a peer that stopped reading).
- **The peer closes.** The read half writes the answer, within the close budget, yields the peer's close frame, then returns `None`.
- **One closed session, two ended loops.** Once the session is closed — the app shutting down, an oversized message refused, a `close*` call, or the read half ending (the peer's close frame, a receive error, the end of the stream) — every `WsWriter` call fails with `WsError::Closed`, including one that was parked on a peer that does not read, and `WsReader::next()` returns `None`. A write failure met before the read half has ended (a connection that broke under a send) is still `WsError::Send`.
- **Tracking.** The session is still the `#[ws]` handler: it stays on the tracked lane for as long as the handler runs, so await the tasks you spawn the halves into.

Keep the read half alive and polled for as long as the session lasts: reading is what answers pings and the peer's close frame, and it is the read half that finishes a `writer.close*()`. That is why the halves belong in two tasks. In a single task — the halves as two arms of one `select!` — a `writer.close*()` awaited outside the `select!` leaves the read half alive but unpolled: nothing reads the peer's answer and the call waits out the whole handshake timeout. Drop the read half first there (the write half then does the reading), or keep the stream whole: one task can `select!` over `ws.next()` and its own queue without splitting, as in the broadcaster example below.

The halves do not implement `Sink`; the socket is released when both are dropped.

#### Raw Access

Call `into_inner()` to retrieve the raw Axum `WebSocket` if full control is needed. The raw socket observes no shutdown token and answers nothing on its own (no `1001`, no `1009`, no closing handshake) — prefer `split()` when the goal is to read and write concurrently:

```rust
let raw: WebSocket = ws.into_inner();
```

### 4. WsHandler Trait

For structured management with lifecycle callbacks, implement `WsHandler`:

```rust
use r2e::web::ws::{WsHandler, WsStream};
use r2e::http::ws::Message;

struct ChatHandler {
    username: String,
}

impl WsHandler for ChatHandler {
    async fn on_connect(&mut self, ws: &mut WsStream) {
        ws.send_text(format!("{} connected", self.username)).await.ok();
    }

    async fn on_message(&mut self, ws: &mut WsStream, msg: Message) {
        if let Message::Text(text) = msg {
            let reply = format!("{}: {}", self.username, text);
            ws.send_text(reply).await.ok();
        }
    }

    async fn on_close(&mut self) {
        tracing::info!("{} disconnected", self.username);
    }
}
```

#### WsHandler Lifecycle

| Callback | When | Required |
|----------|------|----------|
| `on_connect` | After WebSocket upgrade completion | No (no-op by default) |
| `on_message` | For each received message (except `Close`) | Yes |
| `on_close` | After the connection is closed | No (no-op by default) |

#### Using WsHandler in a Controller

When a `#[ws]` method has no `WsStream` parameter, the framework expects it to return an `impl WsHandler`:

```rust
#[controller(path = "/ws")]
pub struct ChatController;

#[routes]
impl ChatController {
    #[ws("/chat")]
    fn chat_handler(&self, Query(params): Query<HashMap<String, String>>) -> ChatHandler {
        ChatHandler {
            username: params.get("username").cloned().unwrap_or_default(),
        }
    }
}
```

### 5. WsBroadcaster — Broadcasting to All Clients

#### Creation

```rust
use r2e::web::ws::WsBroadcaster;

let broadcaster = WsBroadcaster::new(128); // channel capacity
```

Provide it to the builder so it becomes an injectable bean — there is no hand-written state struct; the state is an inferred HList and controllers inject beans by type:

```rust
AppBuilder::new()
    .provide(broadcaster)   // WsBroadcaster is now a bean, resolved by type
    // ...
```

Any controller with `#[inject] broadcaster: WsBroadcaster` receives the same instance.

#### Broadcasting Methods

| Method | Description |
|--------|-------------|
| `send(msg)` | Broadcast a raw `Message` to all subscribers |
| `send_text(text)` | Broadcast a text message |
| `send_json(&data)` | Broadcast a serialized JSON message |
| `send_from(sender_id, msg)` | Broadcast excluding the sender |
| `send_text_from(sender_id, text)` | Broadcast text excluding the sender |
| `send_json_from(sender_id, &data)` | Broadcast JSON excluding the sender |

The `_from` variants take a `sender_id` (obtained via `WsBroadcastReceiver::client_id()`) and skip delivery to that client. This avoids echo in chat-like scenarios.

#### Subscription and Relay

Each WebSocket connection subscribes to the broadcaster and receives a `WsBroadcastReceiver`:

```rust
#[ws("/notifications")]
async fn notifications(&self, mut ws: WsStream) {
    let mut rx = self.broadcaster.subscribe();
    let client_id = rx.client_id();

    loop {
        r2e::rt::select! {
            msg = rx.recv() => {
                match msg {
                    Some(msg) => {
                        if ws.send((*msg).clone()).await.is_err() { break; }
                    }
                    None => break,
                }
            }
            incoming = ws.next_text() => {
                match incoming {
                    Some(Ok(text)) => {
                        self.broadcaster.send_text_from(client_id, &text);
                    }
                    _ => break,
                }
            }
        }
    }
}
```

`recv()` returns `Option<Arc<Message>>` (a cheap `Arc` clone shared across subscribers), hence `(*msg).clone()` to forward it over `ws.send`. It automatically skips messages sent by the same client (matching by `sender_id`). If the receiver falls behind, missed messages are silently dropped.

### 6. WsRooms — Room Management

#### Creation

```rust
use r2e::web::ws::WsRooms;

let rooms = WsRooms::new(128); // capacity per room
```

Provide it to the builder so controllers can inject it by type:

```rust
AppBuilder::new()
    .provide(rooms)   // WsRooms is now a bean
    // ...
```

#### Room API

| Method | Description |
|--------|-------------|
| `room(name)` | Get or create a `WsBroadcaster` for the named room |
| `remove(name)` | Remove a room |
| `room_count()` | Number of active rooms |

#### Room-Based Chat Example

Complete controller using `WsRooms` with JSON messages:

```rust
use r2e::prelude::*;
use r2e::web::ws::{WsRooms, WsStream};

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum WsIncoming {
    #[serde(rename = "message")]
    Message { text: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum WsOutgoing {
    #[serde(rename = "message")]
    Message { username: String, text: String, room: String },
    #[serde(rename = "join")]
    Join { username: String, room: String },
    #[serde(rename = "leave")]
    Leave { username: String, room: String },
}

#[controller(path = "/chat")]
pub struct ChatController {
    #[inject]
    ws_rooms: WsRooms,
}

#[routes]
impl ChatController {
    #[ws("/{room}")]
    async fn join_room(
        &self,
        Path(room): Path<String>,
        Query(params): Query<HashMap<String, String>>,
        mut ws: WsStream,
    ) {
        let username = params
            .get("username")
            .cloned()
            .unwrap_or_else(|| "Anonymous".into());

        let broadcaster = self.ws_rooms.room(&room);
        let mut rx = broadcaster.subscribe();
        let client_id = rx.client_id();

        // Announce the arrival
        let _ = broadcaster.send_json(&WsOutgoing::Join {
            username: username.clone(),
            room: room.clone(),
        });

        loop {
            r2e::rt::select! {
                msg = rx.recv() => {
                    match msg {
                        Some(msg) => {
                            if ws.send((*msg).clone()).await.is_err() { break; }
                        }
                        None => break,
                    }
                }
                incoming = ws.next_json::<WsIncoming>() => {
                    match incoming {
                        Some(Ok(WsIncoming::Message { text })) => {
                            let outgoing = WsOutgoing::Message {
                                username: username.clone(),
                                text,
                                room: room.clone(),
                            };
                            let _ = broadcaster.send_json_from(client_id, &outgoing);
                            let _ = ws.send_json(&outgoing).await;
                        }
                        Some(Err(_)) => continue,
                        None => break,
                    }
                }
            }
        }

        // Announce the departure
        let _ = broadcaster.send_json(&WsOutgoing::Leave {
            username,
            room,
        });
    }
}
```

## WsError

WebSocket operations return `WsError` on failure:

| Variant | When |
|---------|------|
| `WsError::Send(r2e::http::Error)` | Failed to send a message |
| `WsError::Recv(r2e::http::Error)` | Failed to receive a message |
| `WsError::Json(serde_json::Error)` | JSON serialization or deserialization error |
| `WsError::Closed` | The connection is closed |

`WsError` implements `Display` and `Error`.

## Guards on WebSocket Endpoints

WebSocket endpoints support the same `#[guard]` attribute as HTTP handlers. Guards run before the upgrade, so a failing guard returns an HTTP error response (the WebSocket connection is never established).

The handshake is judged before anything else: a request that is not a WebSocket upgrade — wrong method, no `Connection: upgrade`, no `Upgrade: websocket`, no `Sec-WebSocket-Key`, a `Sec-WebSocket-Version` other than 13 — is refused (400, in the app's error envelope) before pre-auth guards, the identity extractor and guards run, so an extractor with a side effect (a single-use ticket consumed on read) is never burned on it. A well-formed handshake on a connection that cannot be upgraded (an in-process `TestApp` request) runs the pipeline first and is then refused with 426, so guard and identity refusals stay testable without a live socket.

```text
handshake → pre-auth guards → identity → guards → params → (426 if no upgrade state) → upgrade
```

Example:

```rust
#[ws("/admin")]
#[guard(AdminGuard)]
async fn admin_ws(&self, mut ws: WsStream) {
    // Accessible only if AdminGuard passes
}
```

### Subprotocols

`protocols = [..]` lists the subprotocols a route speaks, most preferred first. The upgrade response echoes the first entry of that list the client offered — and nothing else from the client's `Sec-WebSocket-Protocol` header; the handler reads the selection with `ws.protocol()`:

```rust
#[ws("/open", protocols = ["collab.v2", "collab.v1"])]
async fn open(&self, mut ws: WsStream) {
    match ws.protocol() {
        Some("collab.v2") => { /* ... */ }
        Some(_) => { /* collab.v1 */ }
        None => { /* the client offered none of them */ }
    }
}
```

When the client offers subprotocols and none matches, the server still upgrades, without a `Sec-WebSocket-Protocol` header: browsers then fail the connection themselves. Reject the offer in a guard if you want a server-side refusal.

### Reading the offered subprotocols before the upgrade

A browser cannot set headers on a WebSocket, except `Sec-WebSocket-Protocol` — so a ticket often travels there (`new WebSocket(url, ["collab.v1", "app.ticket.<ticket>"])`). Guards and pre-auth guards see the request headers before the upgrade; `requested_protocols` splits the offer:

```rust
use r2e::web::ws::requested_protocols;

pub struct TicketGate;
impl SelfBuilt for TicketGate {}
impl PreAuthGuard for TicketGate {
    async fn check(&self, ctx: &PreAuthGuardContext<'_>) -> Result<(), Rejection> {
        let ticket = requested_protocols(ctx.headers)
            .find_map(|protocol| protocol.strip_prefix("app.ticket."));
        match ticket {
            Some(ticket) if is_valid(ticket) => Ok(()),
            _ => Err(Rejection::forbidden("ticket refused")),
        }
    }
}

#[ws("/open", protocols = ["collab.v1"])]
#[pre_guard(TicketGate)]
async fn open(&self, mut ws: WsStream) { /* ... */ }
```

The refusal is an ordinary HTTP response rendered by the application's error envelope (`AppBuilder::error_projection::<E>()`); the ticket is never echoed, since only entries of `protocols` can be selected.

### Message and frame size limits

`max_message_size` and `max_frame_size` bound, in bytes, what a session accepts from the client. Both are optional; a route that sets neither keeps the defaults (64 MiB per message, 16 MiB per frame).

Each takes either a `usize` expression, or a string naming a sync method of the same impl block returning `usize` — the way to read the bound from configuration, a bean, or the request (below). The method is called at each upgrade, after guards and identity:

```rust
#[controller(path = "/rt")]
pub struct RealtimeController {
    #[config("collab.max-message-size")]
    collab_max_message_size: usize,
}

#[routes]
impl RealtimeController {
    fn collab_limit(&self) -> usize {
        self.collab_max_message_size
    }

    #[ws("/voice", max_message_size = 64 * 1024)]
    async fn voice(&self, mut ws: WsStream) { /* ... */ }

    #[ws("/collab", protocols = ["collab.v1"], max_message_size = "collab_limit")]
    async fn collab(&self, mut ws: WsStream) { /* ... */ }
}
```

#### A bound that depends on the request

The method can also see the upgrade request. After `&self` it takes any of the route's own parameters **by shared reference**: each parameter `&T` borrows the parameter of type `T` of the `#[ws]` method that names it — a `Path`, a `Query`, a parameter-level `#[inject(identity)]`. They are matched by type, exactly as written, in any order; the route keeps the values for the session.

```rust
#[routes]
impl CollabController {
    /// Bounded by the room of the document the connection joins.
    fn room_limit(&self, Path(doc): &Path<DocId>, user: &AuthenticatedUser) -> usize {
        self.rooms.max_update_size(doc, user.sub())
    }

    #[ws("/doc/{doc}", max_message_size = "room_limit")]
    async fn join(
        &self,
        #[inject(identity)] user: AuthenticatedUser,
        Path(doc): Path<DocId>,
        mut ws: WsStream,
    ) { /* ... */ }
}
```

A controller whose identity is a struct field (`#[inject(identity)] user: ..`) reads it from `self` by marking the method `#[request_helper]`:

```rust
#[request_helper]
fn member_limit(&self, Path(doc): &Path<DocId>) -> usize {
    self.rooms.max_update_size(doc, self.user.sub())
}
```

The method is still sync and still runs once per upgrade, after pre-auth guards, identity, guards and parameter extraction — so a refused request never calls it — and before the handshake is answered. It is a compile error for a parameter not to be a `&T`, to name a type the route does not take (or takes twice), or to ask for the socket (`&WsStream`): there is no socket yet. `max_frame_size = "method"` works the same way.

A message over the bound ends the connection: the server answers with a **`1009` Message Too Big** close frame (`CLOSE_MESSAGE_TOO_BIG`), the read fails (`next()` yields the error, then `None`), and the message never reaches the handler. It is not buffered first — with `max_message_size` set, the frame limit is clamped to it (`min(max_frame_size or 16 MiB, max_message_size)`), so an oversized single-frame message is refused on its frame header, and a fragmented one is cut as soon as the accumulated size passes the bound. `max_frame_size` alone bounds each frame and leaves the message default.

The close frame's reason is `"message too big"` unless the session words it itself with `set_too_big_reason`. The closure runs at most once, when the oversized message arrives, with the size that broke the bound and the bound (`MessageTooBig { size, limit }`, in bytes — `size` is the length the refused frame announced, or what a fragmented message had accumulated):

```rust
#[ws("/collab", max_message_size = "collab_limit")]
async fn collab(&self, mut ws: WsStream) {
    ws.set_too_big_reason(|m| format!("update of {} bytes over the {} allowed", m.size, m.limit));
    while let Some(Ok(msg)) = ws.next().await { /* ... */ }
}
```

A close reason holds at most 123 bytes: a longer one is truncated on a UTF-8 character boundary, as with `close_with`.

The limits apply to what the server reads, not to what the handler sends. In tests, `WsTestClient::assert_closed()` waits for the server to end the connection.

## Summary

| Type | Role |
|------|------|
| `#[ws("/path")]` | Declare a WebSocket endpoint on a controller method |
| `WsStream` | Ergonomic send/receive wrapper with text, JSON, and binary helpers |
| `WsWriter` / `WsReader` | The two halves of `WsStream::split()`, for concurrent read and write |
| `WsHandler` | Lifecycle trait: `on_connect`, `on_message`, `on_close` |
| `WsBroadcaster` | Broadcast messages to all subscribed clients |
| `WsBroadcastReceiver` | Per-client receiver with sender exclusion |
| `WsRooms` | Named room manager, each room backed by a `WsBroadcaster` |
| `WsError` | Error type for WebSocket operations |

## Validation Criteria

Launch the application and connect via WebSocket:

```bash
# With websocat or a WebSocket client
websocat ws://localhost:3000/ws/echo
# → Send a message, receive the echo
```
