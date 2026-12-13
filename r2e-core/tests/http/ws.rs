use r2e_core::http::ws::Message;
use r2e_core::web::ws::{WsBroadcaster, WsRooms};

#[r2e_core::test]
async fn broadcaster_send_recv() {
    let broadcaster = WsBroadcaster::new(16);
    let mut rx = broadcaster.subscribe();
    broadcaster.send_text("hello");
    let msg = rx.recv().await.unwrap();
    match &*msg {
        Message::Text(t) => assert_eq!(t.to_string(), "hello"),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[r2e_core::test]
async fn broadcaster_excludes_sender() {
    let broadcaster = WsBroadcaster::new(16);
    let mut rx = broadcaster.subscribe();
    let sender_id = rx.client_id();

    // Send from the same client id — should be skipped
    broadcaster.send_text_from(sender_id, "self-msg");

    // Send from a different client id — should be received
    broadcaster.send_text_from(sender_id + 999, "other-msg");

    let msg = rx.recv().await.unwrap();
    match &*msg {
        Message::Text(t) => assert_eq!(t.to_string(), "other-msg"),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[r2e_core::test]
async fn rooms_get_or_create() {
    let rooms: WsRooms = WsRooms::new(16);
    let _b1 = rooms.room("chat".to_string());
    let _b2 = rooms.room("chat".to_string());
    // Both should work (same room reused internally)
    assert_eq!(rooms.room_count(), 1);
}

#[r2e_core::test]
async fn rooms_remove() {
    let rooms: WsRooms = WsRooms::new(16);
    let _b = rooms.room("chat".to_string());
    assert_eq!(rooms.room_count(), 1);
    rooms.remove("chat");
    assert_eq!(rooms.room_count(), 0);
    // Creating again should work
    let _b2 = rooms.room("chat".to_string());
    assert_eq!(rooms.room_count(), 1);
}

#[r2e_core::test]
async fn rooms_reap_empty_drops_subscriberless_rooms() {
    let rooms: WsRooms = WsRooms::new(16);
    // Room with a live subscriber (kept alive across the reap).
    let kept_broadcaster = rooms.room("kept".to_string());
    let _rx = kept_broadcaster.subscribe();
    // Room with no subscriber (will be reaped).
    let _abandoned = rooms.room("abandoned".to_string());

    assert_eq!(rooms.room_count(), 2);
    let reaped = rooms.reap_empty();
    assert_eq!(reaped, 1);
    assert_eq!(rooms.room_count(), 1);
}

#[r2e_core::test]
async fn rooms_typed_key() {
    #[derive(Clone, Debug, Eq, Hash, PartialEq)]
    struct ChatRoomId(u64);

    let rooms: WsRooms<ChatRoomId> = WsRooms::new(8);
    let _b = rooms.room(ChatRoomId(1));
    assert_eq!(rooms.room_count(), 1);
    rooms.remove(&ChatRoomId(1));
    assert_eq!(rooms.room_count(), 0);
}

// ── WsStream batching: feed / flush / close over a live socket ───────────

mod batching {
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use r2e_core::http::ws::{Message, WebSocketUpgrade};
    use r2e_core::http::Routes;
    use r2e_core::web::ws::{WsError, WsStream};
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    type ClientStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// Serve one `/ws` route whose handler drives `WsStream` through `f`, and
    /// return a connected client. Server errors surface via `tx`.
    async fn connect<F, Fut>(
        f: F,
    ) -> (
        ClientStream,
        tokio::sync::oneshot::Receiver<Result<(), WsError>>,
    )
    where
        F: Fn(WsStream) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), WsError>> + Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
        let router = Routes::new().route(
            "/ws",
            r2e_core::http::routing::get(move |_: (), req: r2e_core::http::Request| {
                let f = f.clone();
                let tx = tx.clone();
                async move {
                    use r2e_core::http::extract::FromRequestParts;
                    let (mut parts, _) = req.into_parts();
                    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
                        .await
                        .map_err(r2e_core::http::response::IntoResponse::into_response)?;
                    Ok::<_, r2e_core::http::Response>(upgrade.on_upgrade(
                        move |socket| async move {
                            let result = f(WsStream::new(socket)).await;
                            if let Some(tx) = tx.lock().unwrap().take() {
                                let _ = tx.send(result);
                            }
                        },
                    ))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        r2e_core::rt::spawn(async move {
            r2e_core::http::server::serve(
                listener,
                router,
                std::future::pending::<()>(),
                Default::default(),
            )
            .await
            .unwrap();
        });
        let (client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .expect("client connect");
        (client, rx)
    }

    async fn recv(client: &mut ClientStream) -> ClientMessage {
        tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("stream ended")
            .expect("protocol error")
    }

    async fn recv_text(client: &mut ClientStream) -> String {
        match recv(client).await {
            ClientMessage::Text(t) => t.to_string(),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    async fn recv_binary(client: &mut ClientStream) -> Vec<u8> {
        match recv(client).await {
            ClientMessage::Binary(b) => b.to_vec(),
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    /// `true` when nothing arrives within `dur` (negative assertion).
    async fn silent_for(client: &mut ClientStream, dur: Duration) -> bool {
        tokio::time::timeout(dur, client.next()).await.is_err()
    }

    #[r2e_core::test]
    async fn feed_then_flush_preserves_order() {
        let (mut client, done) = connect(|mut ws| async move {
            for i in 0..8 {
                ws.feed_text(format!("frame-{i}")).await?;
            }
            ws.flush().await?;
            // Keep the connection open until the client has read everything.
            let _ = ws.next().await;
            Ok(())
        })
        .await;

        for i in 0..8 {
            assert_eq!(recv_text(&mut client).await, format!("frame-{i}"));
        }
        client.close(None).await.unwrap();
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn feed_does_not_write_until_flush() {
        let (mut client, _done) = connect(|mut ws| async move {
            ws.feed_text("queued").await?;
            // Hold the frame in the sink; only flush once the client asks.
            let _ = ws.next().await;
            ws.flush().await?;
            let _ = ws.next().await;
            Ok(())
        })
        .await;

        assert!(
            silent_for(&mut client, Duration::from_millis(200)).await,
            "a fed frame must not reach the wire before flush()"
        );
        client.send(ClientMessage::Text("go".into())).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "queued");
        client.close(None).await.unwrap();
    }

    #[r2e_core::test]
    async fn feed_binary_keeps_bytes_intact_across_16_frames_256kib() {
        // Acceptance criterion: 16 frames / 256 KiB, one flush, payload unchanged.
        const FRAMES: usize = 16;
        const FRAME_LEN: usize = 16 * 1024;
        let payloads: Vec<bytes::Bytes> = (0..FRAMES)
            .map(|i| {
                let mut v = vec![0u8; FRAME_LEN];
                for (j, b) in v.iter_mut().enumerate() {
                    *b = ((i * 31 + j * 7) % 256) as u8;
                }
                bytes::Bytes::from(v)
            })
            .collect();
        let expected = payloads.clone();

        let (mut client, done) = connect(move |mut ws| {
            let payloads = payloads.clone();
            async move {
                for p in payloads {
                    ws.feed_binary(p).await?;
                }
                ws.flush().await?;
                let _ = ws.next().await;
                Ok(())
            }
        })
        .await;

        for want in &expected {
            let got = recv_binary(&mut client).await;
            assert_eq!(got.len(), FRAME_LEN);
            assert_eq!(&got[..], &want[..]);
        }
        client.close(None).await.unwrap();
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn send_is_immediately_visible() {
        let (mut client, _done) = connect(|mut ws| async move {
            ws.send_text("now").await?;
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "now");
        client.close(None).await.unwrap();
    }

    #[r2e_core::test]
    async fn send_after_feed_flushes_the_queue_in_order() {
        let (mut client, _done) = connect(|mut ws| async move {
            ws.feed_text("a").await?;
            ws.feed_text("b").await?;
            ws.send_text("c").await?; // flushes a, b, c
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "a");
        assert_eq!(recv_text(&mut client).await, "b");
        assert_eq!(recv_text(&mut client).await, "c");
        client.close(None).await.unwrap();
    }

    #[r2e_core::test]
    async fn flush_with_nothing_queued_is_ok() {
        let (mut client, done) = connect(|mut ws| async move {
            ws.flush().await?;
            ws.flush().await?;
            ws.send_text("after-empty-flush").await?;
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "after-empty-flush");
        client.close(None).await.unwrap();
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn close_flushes_pending_frames_then_closes() {
        let (mut client, done) = connect(|mut ws| async move {
            ws.feed_text("last-words").await?;
            ws.close().await?;
            Ok(())
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "last-words");
        assert!(
            matches!(recv(&mut client).await, ClientMessage::Close(_)),
            "close() must send the close handshake after the queued frame"
        );
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn feed_after_close_is_an_error() {
        let (_client, done) = connect(|mut ws| async move {
            ws.close().await?;
            let after = ws.feed_text("too late").await;
            let flushed = ws.flush().await;
            match (after, flushed) {
                (Err(WsError::Send(_)), _) | (Ok(()), Err(WsError::Send(_))) => Ok(()),
                other => panic!("expected a Send error after close, got {other:?}"),
            }
        })
        .await;
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn send_error_after_peer_disconnect_is_propagated() {
        let (client, done) = connect(|mut ws| async move {
            // Wait for the peer to go away, then try to write.
            while ws.next().await.is_some() {}
            let mut last = Ok(());
            for _ in 0..8 {
                last = ws.send_text("into the void").await;
                if last.is_err() {
                    break;
                }
            }
            match last {
                Err(WsError::Send(_)) => Ok(()),
                Ok(()) => panic!("writes to a dead peer never failed"),
                Err(other) => panic!("unexpected error variant: {other:?}"),
            }
        })
        .await;
        drop(client);
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn sink_impl_send_all_delivers_in_order() {
        let (mut client, done) = connect(|mut ws| async move {
            let items = (0..4).map(|i| Ok::<_, WsError>(Message::Text(format!("s{i}").into())));
            let mut stream = futures_util::stream::iter(items);
            SinkExt::send_all(&mut ws, &mut stream).await?;
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        for i in 0..4 {
            assert_eq!(recv_text(&mut client).await, format!("s{i}"));
        }
        client.close(None).await.unwrap();
        assert!(done.await.unwrap().is_ok());
    }

    #[r2e_core::test]
    async fn feed_honours_backpressure_and_frames_survive_a_slow_reader() {
        // A reader that does not drain for a while: the server keeps feeding
        // and flushing large frames. `feed` must await readiness instead of
        // failing, and every byte must still arrive in order once the reader
        // catches up.
        const FRAMES: usize = 64;
        const FRAME_LEN: usize = 64 * 1024; // 4 MiB total, well past socket buffers
        let (mut client, done) = connect(|mut ws| async move {
            for i in 0..FRAMES {
                let payload = bytes::Bytes::from(vec![i as u8; FRAME_LEN]);
                ws.feed_binary(payload).await?;
                if i % 8 == 7 {
                    ws.flush().await?;
                }
            }
            ws.flush().await?;
            let _ = ws.next().await;
            Ok(())
        })
        .await;

        // Stall the reader so the kernel buffers fill and the sink pushes back.
        tokio::time::sleep(Duration::from_millis(300)).await;

        for i in 0..FRAMES {
            let got = recv_binary(&mut client).await;
            assert_eq!(got.len(), FRAME_LEN, "frame {i} length");
            assert!(got.iter().all(|&b| b == i as u8), "frame {i} content");
        }
        client.close(None).await.unwrap();
        assert!(done.await.unwrap().is_ok());
    }
}

// ── WsStream closing handshake: close / close_with / 1001 / 1009 ─────────
//
// The server side of these tests runs WITHOUT `TCP_NODELAY` (the bare `serve`
// default), which is what makes a missing handshake visible on a loopback:
// with it set, the close frame usually reaches the client before the reset
// does. Both ends write while the server closes — the condition under which a
// socket dropped with unread inbound frames is reset by the kernel.

mod closing {
    use std::time::{Duration, Instant};

    use futures_util::{SinkExt, StreamExt};
    use r2e_core::http::ws::{Message, WebSocket, WebSocketUpgrade};
    use r2e_core::http::Routes;
    use r2e_core::rt::CancelToken;
    use r2e_core::web::ws::{
        WsError, WsStream, CLOSE_GOING_AWAY, CLOSE_HANDSHAKE_TIMEOUT, CLOSE_MESSAGE_TOO_BIG,
        SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT,
    };
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    type ClientStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// How the client learned the session was over.
    #[derive(Debug, PartialEq, Eq)]
    enum Ending {
        /// A close frame, with its code and reason (`None` when it carried none).
        Closed(Option<(u16, String)>),
        /// The stream ended, or failed, before any close frame.
        Lost(String),
    }

    /// Serve one `/ws` route — `limit` is the route's `max_message_size`,
    /// `build` turns the raw socket into the `WsStream` under test — and
    /// return a connected client plus the handler's result.
    async fn connect<B, F, Fut>(
        limit: Option<usize>,
        build: B,
        f: F,
    ) -> (
        ClientStream,
        tokio::sync::oneshot::Receiver<Result<(), WsError>>,
    )
    where
        B: Fn(WebSocket) -> WsStream + Clone + Send + Sync + 'static,
        F: Fn(WsStream) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), WsError>> + Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
        let router = Routes::new().route(
            "/ws",
            r2e_core::http::routing::get(move |_: (), req: r2e_core::http::Request| {
                let f = f.clone();
                let build = build.clone();
                let tx = tx.clone();
                async move {
                    use r2e_core::http::extract::FromRequestParts;
                    let (mut parts, _) = req.into_parts();
                    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
                        .await
                        .map_err(r2e_core::http::response::IntoResponse::into_response)?;
                    let upgrade = r2e_core::web::ws::__limit_upgrade(upgrade, limit, None);
                    Ok::<_, r2e_core::http::Response>(upgrade.on_upgrade(
                        move |socket| async move {
                            let result = f(build(socket)).await;
                            if let Some(tx) = tx.lock().unwrap().take() {
                                let _ = tx.send(result);
                            }
                        },
                    ))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        r2e_core::rt::spawn(async move {
            r2e_core::http::server::serve(
                listener,
                router,
                std::future::pending::<()>(),
                Default::default(),
            )
            .await
            .unwrap();
        });
        let (client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .expect("client connect");
        (client, rx)
    }

    /// Drive a client that writes one frame per millisecond for as long as the
    /// socket accepts them, and report how the session ended on its read side.
    async fn chatter_until_the_end(client: ClientStream) -> Ending {
        let (mut sink, mut stream) = client.split();
        let writer = r2e_core::rt::spawn(async move {
            while sink.send(ClientMessage::text("client frame")).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        let ending = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match stream.next().await {
                    Some(Ok(ClientMessage::Close(frame))) => {
                        return Ending::Closed(
                            frame.map(|f| (u16::from(f.code), f.reason.to_string())),
                        );
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Ending::Lost(e.to_string()),
                    None => return Ending::Lost("stream ended".into()),
                }
            }
        })
        .await
        .expect("the session never ended");
        writer.abort();
        ending
    }

    /// The handler's result. A handler that panicked never reports one, so
    /// this is bounded: the test fails instead of hanging.
    async fn finished(
        done: tokio::sync::oneshot::Receiver<Result<(), WsError>>,
    ) -> Result<(), WsError> {
        tokio::time::timeout(Duration::from_secs(10), done)
            .await
            .expect("the handler never finished (it panicked or hung)")
            .expect("the handler was dropped before finishing")
    }

    /// The server writes without reading, so the client's frames pile up
    /// unread, then ends the session through `end`.
    async fn write_then<E, Fut>(mut ws: WsStream, end: E) -> Result<(), WsError>
    where
        E: FnOnce(WsStream) -> Fut,
        Fut: std::future::Future<Output = Result<(), WsError>>,
    {
        // Let the client's frames start piling up unread, then write a burst
        // right before closing: without `TCP_NODELAY` the close frame queues
        // behind those unacknowledged segments, and a socket dropped at that
        // point discards it along with the reset.
        tokio::time::sleep(Duration::from_millis(20)).await;
        for i in 0..20 {
            ws.send_text(format!("server frame {i}")).await?;
        }
        end(ws).await
    }

    const ROUNDS: usize = 30;

    #[r2e_core::test]
    async fn close_with_reaches_a_peer_that_is_still_writing() {
        for round in 0..ROUNDS {
            let (client, done) = connect(None, WsStream::new, |ws| {
                write_then(ws, |mut ws| async move {
                    ws.close_with(4001, "ticket expired").await
                })
            })
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((4001, "ticket expired".into()))),
                "round {round}: the close frame must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    /// A reason past the 123 bytes a close frame can hold is truncated on a
    /// UTF-8 boundary (#1528) — it used to make the frame unsendable, so the
    /// peer saw no close frame at all.
    #[r2e_core::test]
    async fn close_with_truncates_an_oversized_reason_on_a_char_boundary() {
        // 100 two-byte chars = 200 bytes; 123 falls inside a char, so the
        // reason comes out as the first 61 chars (122 bytes).
        let (client, done) = connect(None, WsStream::new, |mut ws| async move {
            ws.close_with(4002, "é".repeat(100)).await
        })
        .await;
        assert_eq!(
            chatter_until_the_end(client).await,
            Ending::Closed(Some((4002, "é".repeat(61)))),
        );
        assert!(finished(done).await.is_ok());

        // ASCII: cut at exactly 123 bytes.
        let (client, done) = connect(None, WsStream::new, |mut ws| async move {
            ws.close_with(4003, "x".repeat(500)).await
        })
        .await;
        assert_eq!(
            chatter_until_the_end(client).await,
            Ending::Closed(Some((4003, "x".repeat(123)))),
        );
        assert!(finished(done).await.is_ok());

        // At the bound: untouched.
        let (client, done) = connect(None, WsStream::new, |mut ws| async move {
            ws.close_with(4004, "y".repeat(123)).await
        })
        .await;
        assert_eq!(
            chatter_until_the_end(client).await,
            Ending::Closed(Some((4004, "y".repeat(123)))),
        );
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn close_reaches_a_peer_that_is_still_writing() {
        for round in 0..ROUNDS {
            let (client, done) = connect(None, WsStream::new, |ws| {
                write_then(ws, |mut ws| async move { ws.close().await })
            })
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(None),
                "round {round}: the close frame must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    #[r2e_core::test]
    async fn going_away_reaches_a_peer_that_is_still_writing() {
        for round in 0..ROUNDS {
            let token = CancelToken::new();
            let fired = token.clone();
            let (client, done) = connect(
                None,
                move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
                move |ws| {
                    let fired = fired.clone();
                    write_then(ws, |mut ws| async move {
                        fired.cancel();
                        assert!(ws.next().await.is_none(), "shutdown ends the stream");
                        assert!(ws.next().await.is_none(), "and it stays ended");
                        Ok(())
                    })
                },
            )
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((CLOSE_GOING_AWAY, "server shutting down".into()))),
                "round {round}: the 1001 must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    #[r2e_core::test]
    async fn close_returns_as_soon_as_the_peer_answers() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            let started = Instant::now();
            ws.close_with(1000, "done").await?;
            assert!(
                started.elapsed() < CLOSE_HANDSHAKE_TIMEOUT / 2,
                "an answering peer must end the wait, took {:?}",
                started.elapsed()
            );
            assert!(
                ws.next().await.is_none(),
                "a closed stream reports end-of-stream"
            );
            Ok(())
        })
        .await;
        // Reading the close frame queues the client's answer; the next poll
        // flushes it.
        while let Some(Ok(_)) = client.next().await {}
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn close_gives_up_on_a_silent_peer_after_the_handshake_timeout() {
        // The client never reads, so it never answers the close frame.
        let (_client, done) = connect(None, WsStream::new, |mut ws| async move {
            let started = Instant::now();
            ws.close().await?;
            let waited = started.elapsed();
            assert!(
                waited >= CLOSE_HANDSHAKE_TIMEOUT && waited < CLOSE_HANDSHAKE_TIMEOUT * 3,
                "expected about {CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
            );
            Ok(())
        })
        .await;
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn going_away_gives_up_on_a_silent_peer_after_the_shutdown_timeout() {
        let token = CancelToken::new();
        token.cancel();
        let (_client, done) = connect(
            None,
            move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
            |mut ws| async move {
                let started = Instant::now();
                assert!(ws.next().await.is_none());
                let waited = started.elapsed();
                assert!(
                    waited >= SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT && waited < CLOSE_HANDSHAKE_TIMEOUT,
                    "expected about {SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
                );
                Ok(())
            },
        )
        .await;
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn oversized_message_is_refused_with_1009() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            match ws.next().await {
                Some(Err(WsError::Recv(_))) => {}
                other => panic!("expected a receive error, got {other:?}"),
            }
            assert!(
                ws.next().await.is_none(),
                "the stream is over after the refusal"
            );
            Ok(())
        })
        .await;
        client
            .send(ClientMessage::binary(vec![7u8; 4096]))
            .await
            .unwrap();
        let frame = loop {
            match tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .expect("timed out waiting for the close frame")
            {
                Some(Ok(ClientMessage::Close(frame))) => break frame.expect("a coded close frame"),
                Some(Ok(_)) => {}
                other => panic!("expected a 1009 close frame, got {other:?}"),
            }
        };
        assert_eq!(u16::from(frame.code), CLOSE_MESSAGE_TOO_BIG);
        assert_eq!(frame.reason.to_string(), "message too big");
        assert!(finished(done).await.is_ok());
    }

    /// Send one oversized binary message and return the close frame the
    /// server answers with, as `(code, reason)`.
    async fn close_frame_after_oversized(client: &mut ClientStream, len: usize) -> (u16, String) {
        client
            .send(ClientMessage::binary(vec![7u8; len]))
            .await
            .unwrap();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), client.next())
                .await
                .expect("timed out waiting for the close frame")
            {
                Some(Ok(ClientMessage::Close(frame))) => {
                    let frame = frame.expect("a coded close frame");
                    return (u16::from(frame.code), frame.reason.to_string());
                }
                Some(Ok(_)) => {}
                other => panic!("expected a close frame, got {other:?}"),
            }
        }
    }

    /// #1529: the session words the `1009` reason itself, from the size that
    /// broke the bound and the bound.
    #[r2e_core::test]
    async fn too_big_reason_states_the_limit_and_the_size() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            ws.set_too_big_reason(|m| format!("{} bytes sent, {} allowed", m.size, m.limit));
            assert!(matches!(ws.next().await, Some(Err(WsError::Recv(_)))));
            assert!(ws.next().await.is_none());
            Ok(())
        })
        .await;
        assert_eq!(
            close_frame_after_oversized(&mut client, 4096).await,
            (CLOSE_MESSAGE_TOO_BIG, "4096 bytes sent, 1024 allowed".to_string())
        );
        assert!(finished(done).await.is_ok());
    }

    /// The wording is replaceable, and the last one set wins.
    #[r2e_core::test]
    async fn too_big_reason_set_twice_keeps_the_last() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            ws.set_too_big_reason(|_| "first".to_string());
            ws.set_too_big_reason(|_| "update too large for this room".to_string());
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        assert_eq!(
            close_frame_after_oversized(&mut client, 4096).await,
            (CLOSE_MESSAGE_TOO_BIG, "update too large for this room".to_string())
        );
        assert!(finished(done).await.is_ok());
    }

    /// The 123-byte bound of #1528 applies to a hook's reason too: an
    /// unbounded one would make the close frame unsendable.
    #[r2e_core::test]
    async fn too_big_reason_is_bounded_to_123_bytes() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            ws.set_too_big_reason(|_| "é".repeat(100));
            let _ = ws.next().await;
            Ok(())
        })
        .await;
        assert_eq!(
            close_frame_after_oversized(&mut client, 4096).await,
            (CLOSE_MESSAGE_TOO_BIG, "é".repeat(61))
        );
        assert!(finished(done).await.is_ok());
    }

    /// A message within the bound never calls the hook.
    #[r2e_core::test]
    async fn too_big_reason_is_not_called_within_the_limit() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            ws.set_too_big_reason(|_| panic!("the hook must not run for an accepted message"));
            match ws.next().await {
                Some(Ok(Message::Binary(bytes))) => assert_eq!(bytes.len(), 1024),
                other => panic!("expected the binary message, got {other:?}"),
            }
            Ok(())
        })
        .await;
        client
            .send(ClientMessage::binary(vec![7u8; 1024]))
            .await
            .unwrap();
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn message_within_the_limit_is_not_refused() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            match ws.next().await {
                Some(Ok(Message::Binary(bytes))) => assert_eq!(bytes.len(), 1024),
                other => panic!("expected the binary message, got {other:?}"),
            }
            Ok(())
        })
        .await;
        client
            .send(ClientMessage::binary(vec![7u8; 1024]))
            .await
            .unwrap();
        assert!(finished(done).await.is_ok());
    }

    // ── split(): the two halves keep what the stream enforces (#1504) ──

    /// The reader feeds a queue from its own task while the writer drains it:
    /// every client frame comes back, in order.
    #[r2e_core::test]
    async fn split_halves_read_and_write_from_two_tasks() {
        const FRAMES: usize = 50;
        let (client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
            let pump = r2e_core::rt::spawn(async move {
                while let Some(text) = rx.recv().await {
                    writer.send_text(format!("echo:{text}")).await?;
                }
                Ok::<_, WsError>(())
            });
            while let Some(text) = reader.next_text().await {
                if tx.send(text?).await.is_err() {
                    break;
                }
            }
            drop(tx);
            pump.await.expect("the writer task panicked")
        })
        .await;
        let (mut sink, mut stream) = client.split();
        let sender = r2e_core::rt::spawn(async move {
            for i in 0..FRAMES {
                sink.send(ClientMessage::text(format!("m{i}"))).await.unwrap();
            }
            sink
        });
        for i in 0..FRAMES {
            let frame = tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("timed out waiting for an echo")
                .expect("stream ended")
                .expect("protocol error");
            assert_eq!(frame, ClientMessage::text(format!("echo:m{i}")));
        }
        let mut sink = sender.await.unwrap();
        sink.close().await.unwrap();
        assert!(finished(done).await.is_ok());
    }

    /// Shutdown, read half in use: it writes the 1001 and ends, and the write
    /// half — idle until then — fails with `Closed` instead of writing.
    #[r2e_core::test]
    async fn split_going_away_reaches_a_peer_that_is_still_writing() {
        for round in 0..ROUNDS {
            let token = CancelToken::new();
            let fired = token.clone();
            let (client, done) = connect(
                None,
                move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
                move |ws| {
                    let fired = fired.clone();
                    write_then(ws, |ws| async move {
                        let (mut writer, mut reader) = ws.split();
                        assert!(writer.shutdown_token().is_some());
                        assert!(reader.shutdown_token().is_some());
                        fired.cancel();
                        assert!(reader.next().await.is_none(), "shutdown ends the stream");
                        assert!(reader.next().await.is_none(), "and it stays ended");
                        assert!(
                            matches!(writer.send_text("late").await, Err(WsError::Closed)),
                            "the write half is closed with the session"
                        );
                        Ok(())
                    })
                },
            )
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((CLOSE_GOING_AWAY, "server shutting down".into()))),
                "round {round}: the 1001 must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    /// Shutdown, read half gone: the write half writes the 1001 itself, and
    /// reads the peer's answer since nobody else will.
    #[r2e_core::test]
    async fn split_going_away_is_written_by_the_writer_when_the_reader_is_gone() {
        for round in 0..ROUNDS {
            let token = CancelToken::new();
            let fired = token.clone();
            let (client, done) = connect(
                None,
                move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
                move |ws| {
                    let fired = fired.clone();
                    write_then(ws, |ws| async move {
                        let (mut writer, reader) = ws.split();
                        drop(reader);
                        writer.send_text("before shutdown").await?;
                        fired.cancel();
                        assert!(matches!(
                            writer.send_text("after shutdown").await,
                            Err(WsError::Closed)
                        ));
                        assert!(matches!(writer.flush().await, Err(WsError::Closed)));
                        Ok(())
                    })
                },
            )
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((CLOSE_GOING_AWAY, "server shutting down".into()))),
                "round {round}: the 1001 must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    /// A write parked on a peer that does not read is released when the read
    /// half closes the session — it must not wait for a wake-up the read
    /// half's own close frame took.
    #[r2e_core::test]
    async fn split_writer_parked_on_the_socket_is_released_by_shutdown() {
        let token = CancelToken::new();
        let fired = token.clone();
        // The client never reads: the server's writes fill the socket.
        let (_client, done) = connect(
            None,
            move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
            move |ws| {
                let fired = fired.clone();
                async move {
                    let (mut writer, mut reader) = ws.split();
                    let pump = r2e_core::rt::spawn(async move {
                        loop {
                            if let Err(error) = writer.send_binary(vec![0u8; 64 * 1024]).await {
                                return error;
                            }
                        }
                    });
                    // Long enough for the pump to park on a full socket.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    fired.cancel();
                    assert!(reader.next().await.is_none());
                    let error = tokio::time::timeout(Duration::from_secs(5), pump)
                        .await
                        .expect("the parked write was never released")
                        .expect("the writer task panicked");
                    assert!(matches!(error, WsError::Closed), "got {error}");
                    Ok(())
                }
            },
        )
        .await;
        assert!(finished(done).await.is_ok());
    }

    /// Same, with no shutdown token to release it: the read half refuses an
    /// oversized message while the write half is parked on a full socket.
    #[r2e_core::test]
    async fn split_writer_parked_on_the_socket_is_released_by_a_1009() {
        // The client writes but never reads: the server's writes fill the socket.
        let (mut client, done) = connect(Some(1024), WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            let pump = r2e_core::rt::spawn(async move {
                loop {
                    if let Err(error) = writer.send_binary(vec![0u8; 64 * 1024]).await {
                        return error;
                    }
                }
            });
            assert!(matches!(reader.next().await, Some(Err(WsError::Recv(_)))));
            let error = tokio::time::timeout(Duration::from_secs(5), pump)
                .await
                .expect("the parked write was never released")
                .expect("the writer task panicked");
            assert!(matches!(error, WsError::Closed), "got {error}");
            Ok(())
        })
        .await;
        // Long enough for the pump to park on a full socket.
        tokio::time::sleep(Duration::from_millis(300)).await;
        client
            .send(ClientMessage::binary(vec![7u8; 4096]))
            .await
            .unwrap();
        assert!(finished(done).await.is_ok());
    }

    /// The size bound holds across the halves: the read half answers 1009 —
    /// with the wording set before the split — and the write half is closed.
    #[r2e_core::test]
    async fn split_oversized_message_is_refused_with_1009() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
            ws.set_too_big_reason(|m| format!("{} bytes sent, {} allowed", m.size, m.limit));
            let (mut writer, mut reader) = ws.split();
            match reader.next().await {
                Some(Err(WsError::Recv(_))) => {}
                other => panic!("expected a receive error, got {other:?}"),
            }
            assert!(reader.next().await.is_none(), "the stream is over after the refusal");
            assert!(matches!(writer.send_text("late").await, Err(WsError::Closed)));
            Ok(())
        })
        .await;
        assert_eq!(
            close_frame_after_oversized(&mut client, 4096).await,
            (CLOSE_MESSAGE_TOO_BIG, "4096 bytes sent, 1024 allowed".to_string())
        );
        assert!(finished(done).await.is_ok());
    }

    /// The wording can also be set on the read half, and is bounded there too.
    #[r2e_core::test]
    async fn split_reader_words_and_bounds_the_1009_reason() {
        let (mut client, done) = connect(Some(1024), WsStream::new, |ws| async move {
            let (_writer, mut reader) = ws.split();
            reader.set_too_big_reason(|_| "é".repeat(100));
            let _ = reader.next().await;
            Ok(())
        })
        .await;
        assert_eq!(
            close_frame_after_oversized(&mut client, 4096).await,
            (CLOSE_MESSAGE_TOO_BIG, "é".repeat(61))
        );
        assert!(finished(done).await.is_ok());
    }

    /// `WsWriter::close_with` runs the closing handshake through the read
    /// half: the code and the (bounded) reason reach a peer that is still
    /// writing, the reader loop ends on its own, later writes fail.
    ///
    /// Nothing has been read when the close starts — `write_then` never
    /// reads, and `join!` polls the close first — so the client's frames are
    /// unread input that only the read half's drain can keep from turning
    /// the dropped socket into a reset.
    #[r2e_core::test]
    async fn split_close_with_reaches_a_peer_that_is_still_writing() {
        for round in 0..ROUNDS {
            let (client, done) = connect(None, WsStream::new, |ws| {
                write_then(ws, |ws| async move {
                    let (mut writer, mut reader) = ws.split();
                    let (closed, yielded) = tokio::join!(
                        writer.close_with(4001, "é".repeat(100)),
                        async {
                            let mut yielded = 0;
                            while reader.next().await.is_some() {
                                yielded += 1;
                            }
                            yielded
                        }
                    );
                    closed?;
                    assert_eq!(yielded, 0, "what arrives after the close is discarded");
                    assert!(matches!(writer.send_text("late").await, Err(WsError::Closed)));
                    assert!(matches!(writer.close().await, Err(WsError::Closed)));
                    Ok(())
                })
            })
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((4001, "é".repeat(61)))),
                "round {round}: the close frame must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    /// With the read half dropped, the write half reads the peer's answer
    /// itself, so the close frame still survives a writing peer.
    #[r2e_core::test]
    async fn split_close_reaches_a_writing_peer_when_the_reader_is_gone() {
        for round in 0..ROUNDS {
            let (client, done) = connect(None, WsStream::new, |ws| {
                write_then(ws, |ws| async move {
                    let (mut writer, reader) = ws.split();
                    drop(reader);
                    let started = Instant::now();
                    writer.close_with(4001, "ticket expired").await?;
                    assert!(
                        started.elapsed() < CLOSE_HANDSHAKE_TIMEOUT,
                        "the write half must read the peer's answer itself, not wait \
                         out the timeout: took {:?}",
                        started.elapsed()
                    );
                    Ok(())
                })
            })
            .await;
            assert_eq!(
                chatter_until_the_end(client).await,
                Ending::Closed(Some((4001, "ticket expired".into()))),
                "round {round}: the close frame must survive a writing peer"
            );
            assert!(finished(done).await.is_ok());
        }
    }

    /// A read half that is alive but not polled cannot hold `close` longer
    /// than the handshake timeout.
    #[r2e_core::test]
    async fn split_close_gives_up_on_an_unpolled_reader_after_the_handshake_timeout() {
        let (_client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, _reader) = ws.split();
            let started = Instant::now();
            writer.close().await?;
            let waited = started.elapsed();
            assert!(
                waited >= CLOSE_HANDSHAKE_TIMEOUT && waited < CLOSE_HANDSHAKE_TIMEOUT * 3,
                "expected about {CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
            );
            Ok(())
        })
        .await;
        assert!(finished(done).await.is_ok());
    }

    /// A stream closed before the split gives two closed halves.
    #[r2e_core::test]
    async fn split_after_close_gives_closed_halves() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            ws.close_with(1000, "done").await?;
            let (mut writer, mut reader) = ws.split();
            assert!(reader.next().await.is_none());
            assert!(matches!(writer.send_text("late").await, Err(WsError::Closed)));
            Ok(())
        })
        .await;
        while let Some(Ok(_)) = client.next().await {}
        assert!(finished(done).await.is_ok());
    }

    // ── split(): the peer closes ──

    /// The client closes with `1000 "bye"` and returns the close frame the
    /// server answers with — or how the connection ended instead.
    async fn close_from_the_peer(client: &mut ClientStream) -> Result<(u16, String), String> {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame as ClientCloseFrame;
        client
            .send(ClientMessage::Close(Some(ClientCloseFrame {
                code: 1000.into(),
                reason: "bye".into(),
            })))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match client.next().await {
                    Some(Ok(ClientMessage::Close(frame))) => {
                        let frame = frame.expect("a coded close frame");
                        return Ok((u16::from(frame.code), frame.reason.to_string()));
                    }
                    Some(Ok(_)) => {}
                    other => return Err(format!("{other:?}")),
                }
            }
        })
        .await
        .expect("timed out waiting for the answer to the close frame")
    }

    /// The reference: the unsplit stream answers the peer's close frame.
    #[r2e_core::test]
    async fn peer_close_is_answered() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            while let Some(Ok(_)) = ws.next().await {}
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    /// #1651: the loops that stop on the peer's close frame instead of
    /// reading on to the end of the stream — `on_each`, `run_ws_handler`,
    /// `next_text` / `next_json` (which report `None` for it) — must not drop
    /// the socket with the answer only queued: the client would see a reset
    /// (`1006` in a browser) instead of the closing handshake.
    #[r2e_core::test]
    async fn on_each_answers_the_peer_close() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            ws.on_each(|_| async { None }).await;
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    struct Silent;

    impl r2e_core::web::ws::WsHandler for Silent {
        async fn on_message(&mut self, _: &mut WsStream, _: Message) {}
    }

    #[r2e_core::test]
    async fn run_ws_handler_answers_the_peer_close() {
        let (mut client, done) = connect(None, WsStream::new, |ws| async move {
            r2e_core::web::ws::run_ws_handler(ws, Silent).await;
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn next_text_answers_the_peer_close() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            assert!(ws.next_text().await.is_none());
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn next_json_answers_the_peer_close() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            assert!(ws.next_json::<serde_json::Value>().await.is_none());
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    /// `WsStream::next` flushes the answer before yielding the peer's close
    /// frame: the session may then sit on the socket without reading — here
    /// for longer than the client waits — and the client still has its
    /// answer. The next call reports end-of-stream.
    #[r2e_core::test]
    async fn next_yields_the_peer_close_once_answered() {
        let (mut client, done) = connect(None, WsStream::new, |mut ws| async move {
            match ws.next().await {
                Some(Ok(Message::Close(_))) => {}
                other => panic!("expected the peer's close frame, got {other:?}"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(ws.next().await.is_none());
            Ok(())
        })
        .await;
        let answered = tokio::time::timeout(
            Duration::from_secs(1),
            close_from_the_peer(&mut client),
        )
        .await
        .expect("the close frame was not answered while the session held the socket");
        assert_eq!(answered, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    /// So does the read half: the answer is only queued when the close frame
    /// is read, and must be written before the halves are dropped — the
    /// client would see a reset (`1006` in a browser) otherwise.
    #[r2e_core::test]
    async fn split_peer_close_is_answered() {
        let (mut client, done) = connect(None, WsStream::new, |ws| async move {
            let (_writer, mut reader) = ws.split();
            match reader.next().await {
                Some(Ok(Message::Close(_))) => {}
                other => panic!("expected the peer's close frame, got {other:?}"),
            }
            assert!(reader.next().await.is_none());
            Ok(())
        })
        .await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    /// A session the peer closed is closed for the write half too.
    #[r2e_core::test]
    async fn split_writer_fails_with_closed_after_the_peer_closed() {
        let (mut client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            while let Some(Ok(_)) = reader.next().await {}
            let sent = writer.send_text("late").await;
            assert!(matches!(sent, Err(WsError::Closed)), "got {sent:?}");
            let closed = writer.close_with(4001, "late").await;
            assert!(matches!(closed, Err(WsError::Closed)), "got {closed:?}");
            Ok(())
        })
        .await;
        let _ = close_from_the_peer(&mut client).await;
        assert!(finished(done).await.is_ok());
    }

    // ── split(): the writer's close is bounded ──

    /// Fill the socket of a peer that never reads, until a write parks.
    async fn fill_the_socket(writer: &mut r2e_core::web::ws::WsWriter) -> Result<(), WsError> {
        loop {
            match tokio::time::timeout(
                Duration::from_millis(200),
                writer.send_binary(vec![0u8; 64 * 1024]),
            )
            .await
            {
                Ok(sent) => sent?,
                Err(_) => return Ok(()),
            }
        }
    }

    /// A `close*` parked on a full socket when the app shuts down: `with_code`
    /// picks `close_with` or `close`. It must return within the shutdown
    /// handshake budget of the token firing — not sit there until
    /// `shutdown_grace_period` — and report that the frame was not written.
    async fn parked_close_is_released_by_shutdown(with_code: bool) {
        let token = CancelToken::new();
        let fired = token.clone();
        let (_client, done) = connect(
            None,
            move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
            move |ws| {
                let fired = fired.clone();
                async move {
                    let (mut writer, mut reader) = ws.split();
                    fill_the_socket(&mut writer).await?;
                    let closing = r2e_core::rt::spawn(async move {
                        if with_code {
                            writer.close_with(4001, "bye").await
                        } else {
                            writer.close().await
                        }
                    });
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let started = Instant::now();
                    fired.cancel();
                    assert!(reader.next().await.is_none());
                    let closed = tokio::time::timeout(Duration::from_secs(3), closing)
                        .await
                        .expect("a close parked on a full socket outlived shutdown")
                        .expect("the closing task panicked");
                    assert!(matches!(closed, Err(WsError::Closed)), "got {closed:?}");
                    assert!(
                        started.elapsed() < CLOSE_HANDSHAKE_TIMEOUT / 2,
                        "shutdown must cut the close short, took {:?}",
                        started.elapsed()
                    );
                    Ok(())
                }
            },
        )
        .await;
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn split_close_with_parked_on_a_full_socket_is_released_by_shutdown() {
        parked_close_is_released_by_shutdown(true).await;
    }

    #[r2e_core::test]
    async fn split_close_parked_on_a_full_socket_is_released_by_shutdown() {
        parked_close_is_released_by_shutdown(false).await;
    }

    /// No shutdown at all: a peer that never reads still cannot park `close*`
    /// past the handshake timeout, which covers the write and the wait.
    #[r2e_core::test]
    async fn split_close_parked_on_a_full_socket_gives_up_after_the_handshake_timeout() {
        let (_client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, _reader) = ws.split();
            fill_the_socket(&mut writer).await?;
            let started = Instant::now();
            let closed = writer.close_with(4001, "bye").await;
            let waited = started.elapsed();
            assert!(matches!(closed, Err(WsError::Closed)), "got {closed:?}");
            assert!(
                waited >= CLOSE_HANDSHAKE_TIMEOUT && waited < CLOSE_HANDSHAKE_TIMEOUT * 3,
                "expected about {CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
            );
            Ok(())
        })
        .await;
        assert!(finished(done).await.is_ok());
    }

    // ── the unsplit close is bounded the same way (#1651) ──

    /// [`fill_the_socket`] for the unsplit stream.
    async fn fill_the_unsplit_socket(ws: &mut WsStream) -> Result<(), WsError> {
        loop {
            match tokio::time::timeout(
                Duration::from_millis(200),
                ws.send_binary(vec![0u8; 64 * 1024]),
            )
            .await
            {
                Ok(sent) => sent?,
                Err(_) => return Ok(()),
            }
        }
    }

    async fn unsplit_close(ws: &mut WsStream, with_code: bool) -> Result<(), WsError> {
        if with_code {
            ws.close_with(4001, "bye").await
        } else {
            ws.close().await
        }
    }

    /// No shutdown: a peer that never reads cannot park `close*` past the
    /// handshake timeout, which covers the write and the wait; the frame was
    /// not written, so the call fails with `Closed`, like `WsWriter::close*`.
    #[r2e_core::test]
    async fn close_parked_on_a_full_socket_gives_up_after_the_handshake_timeout() {
        for with_code in [true, false] {
            let (_client, done) = connect(None, WsStream::new, move |mut ws| async move {
                fill_the_unsplit_socket(&mut ws).await?;
                let started = Instant::now();
                let closed = tokio::time::timeout(
                    CLOSE_HANDSHAKE_TIMEOUT * 3,
                    unsplit_close(&mut ws, with_code),
                )
                .await
                .expect("a close parked on a full socket was never released");
                let waited = started.elapsed();
                assert!(matches!(closed, Err(WsError::Closed)), "got {closed:?}");
                assert!(
                    waited >= CLOSE_HANDSHAKE_TIMEOUT,
                    "expected about {CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
                );
                assert!(ws.next().await.is_none(), "the session counts as closed");
                Ok(())
            })
            .await;
            assert!(finished(done).await.is_ok(), "with_code = {with_code}");
        }
    }

    /// A `close*` parked on a full socket when the app shuts down returns
    /// within the shutdown handshake budget of the token firing.
    async fn unsplit_parked_close_is_released_by_shutdown(with_code: bool) {
        let token = CancelToken::new();
        let fired = token.clone();
        let (_client, done) = connect(
            None,
            move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
            move |mut ws| {
                let fired = fired.clone();
                async move {
                    fill_the_unsplit_socket(&mut ws).await?;
                    let firing = r2e_core::rt::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        fired.cancel();
                        Instant::now()
                    });
                    let closed = tokio::time::timeout(
                        Duration::from_secs(3),
                        unsplit_close(&mut ws, with_code),
                    )
                    .await
                    .expect("a close parked on a full socket outlived shutdown");
                    let fired_at = firing.await.expect("the firing task panicked");
                    assert!(matches!(closed, Err(WsError::Closed)), "got {closed:?}");
                    assert!(
                        fired_at.elapsed() < CLOSE_HANDSHAKE_TIMEOUT / 2,
                        "shutdown must cut the close short, took {:?}",
                        fired_at.elapsed()
                    );
                    Ok(())
                }
            },
        )
        .await;
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn close_with_parked_on_a_full_socket_is_released_by_shutdown() {
        unsplit_parked_close_is_released_by_shutdown(true).await;
    }

    #[r2e_core::test]
    async fn close_parked_on_a_full_socket_is_released_by_shutdown() {
        unsplit_parked_close_is_released_by_shutdown(false).await;
    }

    // ── the peer's close crossing a `WsWriter::close*` (#1655) ──

    fn spin(micros: u64) {
        let until = Instant::now() + Duration::from_micros(micros);
        while Instant::now() < until {
            std::hint::spin_loop();
        }
    }

    /// One round: the write half closes (`with_code` picks `close_with`) and
    /// the client sends its own close frame `gap` microseconds before
    /// (`peer_first`) or after. With `streaming`, the write half was sending
    /// frames until then. Returns what the client saw and what `close*` said.
    async fn crossing_close_round(
        with_code: bool,
        streaming: bool,
        peer_first: bool,
        gap: u64,
    ) -> (Ending, String) {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame as ClientCloseFrame;
        let go = std::sync::Arc::new(tokio::sync::Notify::new());
        let fire = go.clone();
        let said = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let say = said.clone();
        let (client, done) = connect(None, WsStream::new, move |ws| {
            let go = go.clone();
            let say = say.clone();
            async move {
                let (mut writer, mut reader) = ws.split();
                let reading = r2e_core::rt::spawn(async move {
                    while let Some(Ok(message)) = reader.next().await {
                        if matches!(message, Message::Close(_)) {
                            break;
                        }
                    }
                });
                let wait = go.notified();
                tokio::pin!(wait);
                while streaming {
                    tokio::select! {
                        biased;
                        _ = &mut wait => break,
                        sent = writer.send_binary(vec![0u8; 64 * 1024]) => {
                            if sent.is_err() { break; }
                        }
                    }
                }
                if !streaming {
                    wait.await;
                }
                let closed = if with_code {
                    writer.close_with(4001, "server").await
                } else {
                    writer.close().await
                };
                *say.lock().unwrap() = match closed {
                    Ok(()) => "Ok".to_string(),
                    Err(error) => error.to_string(),
                };
                let _ = reading.await;
                Ok(())
            }
        })
        .await;
        let (mut sink, stream) = client.split();
        let reading = r2e_core::rt::spawn(read_to_the_end(stream));
        tokio::time::sleep(Duration::from_millis(if streaming { 30 } else { 5 })).await;
        let close = ClientMessage::Close(Some(ClientCloseFrame {
            code: 1000.into(),
            reason: "client".into(),
        }));
        if peer_first {
            let _ = sink.send(close).await;
            spin(gap);
            fire.notify_one();
        } else {
            fire.notify_one();
            spin(gap);
            // Refused by the client's own socket when the server's close
            // frame was read first: nothing crossed, the handshake is the
            // server's.
            let _ = sink.send(close).await;
        }
        let ending = reading.await.unwrap();
        // The client is gone: a server still waiting for an answer sees the
        // end of the stream instead of sitting out its budget.
        drop(sink);
        assert!(finished(done).await.is_ok());
        let said = said.lock().unwrap().clone();
        (ending, said)
    }

    async fn crossing_close(with_code: bool, streaming: bool) {
        let mut tally = std::collections::BTreeMap::<String, usize>::new();
        let mut lost = 0;
        let mut rounds = 0;
        for peer_first in [true, false] {
            for gap in (0..400u64).step_by(4) {
                let (ending, said) = crossing_close_round(with_code, streaming, peer_first, gap).await;
                rounds += 1;
                if matches!(ending, Ending::Lost(_)) {
                    lost += 1;
                }
                *tally.entry(format!("{ending:?} / close* -> {said}")).or_default() += 1;
            }
        }
        assert_eq!(lost, 0, "no closing handshake in {lost}/{rounds} rounds: {tally:#?}");
    }

    #[r2e_core::test]
    async fn crossing_peer_close_and_writer_close_with_idle() {
        crossing_close(true, false).await;
    }

    #[r2e_core::test]
    async fn crossing_peer_close_and_writer_close_idle() {
        crossing_close(false, false).await;
    }

    #[r2e_core::test]
    async fn crossing_peer_close_and_writer_close_with_streaming() {
        crossing_close(true, true).await;
    }

    #[r2e_core::test]
    async fn crossing_peer_close_and_writer_close_streaming() {
        crossing_close(false, true).await;
    }

    // ── the answer reaches a socket that is busy, not dead (#1655) ──

    /// Read on the client until the session ends; the client never stops
    /// reading.
    async fn read_to_the_end(
        mut stream: futures_util::stream::SplitStream<ClientStream>,
    ) -> Ending {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match stream.next().await {
                    Some(Ok(ClientMessage::Close(frame))) => {
                        return Ending::Closed(
                            frame.map(|f| (u16::from(f.code), f.reason.to_string())),
                        );
                    }
                    Some(Ok(_)) => {
                        // A client that works on what it receives: slower
                        // than a server writing flat out, as any real link is.
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Some(Err(e)) => return Ending::Lost(e.to_string()),
                    None => return Ending::Lost("stream ended".into()),
                }
            }
        })
        .await
        .expect("the session never ended")
    }

    /// A split session whose write half streams frames as fast as the socket
    /// takes them, to a client that reads all along. `frame` is what the
    /// client sends in the middle of it.
    ///
    /// Returns how the client saw the session end, and what the write half
    /// ended on when that was not `WsError::Closed`.
    async fn streaming_writer_round(
        limit: Option<usize>,
        frame: ClientMessage,
    ) -> (Ending, Option<String>) {
        let (client, done) = connect(limit, WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            let pump = r2e_core::rt::spawn(async move {
                loop {
                    match writer.send_binary(vec![0u8; 64 * 1024]).await {
                        Ok(()) => {}
                        Err(error) => return error,
                    }
                }
            });
            while let Some(Ok(message)) = reader.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
            }
            // Every writer call fails with `Closed` once the session is closed.
            match pump.await.expect("the writer task panicked") {
                WsError::Closed => Ok(()),
                other => Err(other),
            }
        })
        .await;
        let (mut sink, stream) = client.split();
        let reading = r2e_core::rt::spawn(read_to_the_end(stream));
        tokio::time::sleep(Duration::from_millis(50)).await;
        sink.send(frame).await.unwrap();
        let ending = reading.await.unwrap();
        (ending, finished(done).await.err().map(|error| error.to_string()))
    }

    /// The `1009` frame must reach a client that is reading, even while the
    /// write half is streaming: the socket is busy, not dead.
    #[r2e_core::test]
    async fn split_oversized_message_is_refused_with_1009_while_the_writer_streams() {
        let mut lost = Vec::new();
        for round in 0..ROUNDS {
            let (ending, _) =
                streaming_writer_round(Some(1024), ClientMessage::binary(vec![7u8; 4096])).await;
            if ending != Ending::Closed(Some((CLOSE_MESSAGE_TOO_BIG, "message too big".into()))) {
                lost.push((round, ending));
            }
        }
        assert!(lost.is_empty(), "1009 lost in {}/{ROUNDS} rounds: {lost:?}", lost.len());
    }

    /// Same for the answer to the peer's close frame.
    #[r2e_core::test]
    async fn split_peer_close_is_answered_while_the_writer_streams() {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame as ClientCloseFrame;
        let mut lost = Vec::new();
        for round in 0..ROUNDS {
            let close = ClientMessage::Close(Some(ClientCloseFrame {
                code: 1000.into(),
                reason: "bye".into(),
            }));
            let (ending, _) = streaming_writer_round(None, close).await;
            if ending != Ending::Closed(Some((1000, "bye".into()))) {
                lost.push((round, ending));
            }
        }
        assert!(lost.is_empty(), "answer lost in {}/{ROUNDS} rounds: {lost:?}", lost.len());
    }

    /// Once the read half has refused an oversized message, the write half
    /// fails with `Closed` — not with the socket's own "sending after closing".
    #[r2e_core::test]
    async fn split_streaming_writer_fails_with_closed_after_a_1009() {
        let mut wrong = Vec::new();
        for round in 0..ROUNDS {
            let (_, writer) =
                streaming_writer_round(Some(1024), ClientMessage::binary(vec![7u8; 4096])).await;
            if let Some(error) = writer {
                wrong.push((round, error));
            }
        }
        assert!(wrong.is_empty(), "not `Closed` in {}/{ROUNDS} rounds: {wrong:?}", wrong.len());
    }

    /// The unsplit stream, an echo loop, a client that pipelines `n` small
    /// messages and one oversized message in one write, and reads all along.
    /// The echoes spend the task's cooperative budget; a write attempted with
    /// none left is `Pending` on a socket that is neither full nor slow.
    #[r2e_core::test]
    async fn pipelined_oversized_message_is_refused_with_1009() {
        let mut lost = Vec::new();
        for n in 100..160usize {
            let (client, done) = connect(Some(1024), WsStream::new, |mut ws| async move {
                while let Some(Ok(message)) = ws.next().await {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                    ws.send(message).await?;
                }
                Ok(())
            })
            .await;
            let (mut sink, stream) = client.split();
            let reading = r2e_core::rt::spawn(read_to_the_end(stream));
            for _ in 0..n {
                sink.feed(ClientMessage::text("x")).await.unwrap();
            }
            sink.feed(ClientMessage::binary(vec![7u8; 4096])).await.unwrap();
            sink.flush().await.unwrap();
            let ending = reading.await.unwrap();
            assert!(finished(done).await.is_ok());
            if ending != Ending::Closed(Some((CLOSE_MESSAGE_TOO_BIG, "message too big".into()))) {
                lost.push((n, ending));
            }
        }
        assert!(lost.is_empty(), "1009 lost for bursts of: {lost:?}");
    }

    /// The same burst ending on the client's close frame (the unsplit path of #1651).
    #[r2e_core::test]
    async fn pipelined_peer_close_is_answered() {
        let mut lost = Vec::new();
        for n in 100..160usize {
            let (client, done) = connect(None, WsStream::new, |mut ws| async move {
                while let Some(Ok(message)) = ws.next().await {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                    ws.send(message).await?;
                }
                Ok(())
            })
            .await;
            let (mut sink, stream) = client.split();
            let reading = r2e_core::rt::spawn(read_to_the_end(stream));
            for _ in 0..n {
                sink.feed(ClientMessage::text("x")).await.unwrap();
            }
            sink.feed(ClientMessage::Close(None)).await.unwrap();
            sink.flush().await.unwrap();
            let ending = reading.await.unwrap();
            assert!(finished(done).await.is_ok());
            if ending != Ending::Closed(None) {
                lost.push((n, ending));
            }
        }
        assert!(lost.is_empty(), "answer lost for bursts of: {lost:?}");
    }

    // ── the peer's close, cancellation, flooding (#1651) ──

    async fn send_peer_close(client: &mut ClientStream) {
        use tokio_tungstenite::tungstenite::protocol::CloseFrame as ClientCloseFrame;
        client
            .send(ClientMessage::Close(Some(ClientCloseFrame {
                code: 1000.into(),
                reason: "bye".into(),
            })))
            .await
            .unwrap();
    }

    /// `next()` stays cancel-safe: a call dropped in a `select!` loses
    /// nothing, the following one yields the peer's close frame — once.
    #[r2e_core::test]
    async fn cancelled_next_keeps_the_peer_close_frame() {
        let cancelled = std::sync::Arc::new(tokio::sync::Notify::new());
        let go = cancelled.clone();
        let (mut client, done) = connect(None, WsStream::new, move |mut ws| {
            let cancelled = cancelled.clone();
            async move {
                tokio::select! {
                    m = ws.next() => panic!("the peer sent nothing yet, got {m:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
                cancelled.notify_one();
                assert!(matches!(ws.next().await, Some(Ok(Message::Close(Some(_))))));
                assert!(ws.next().await.is_none());
                Ok(())
            }
        })
        .await;
        go.notified().await;
        assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
        assert!(finished(done).await.is_ok());
    }

    /// Shutdown fires while the read half waits to write the answer to the
    /// peer's close on a full socket: the wait is cut to the shutdown budget.
    #[r2e_core::test]
    async fn split_peer_close_answer_is_cut_by_shutdown() {
        let token = CancelToken::new();
        let fired = token.clone();
        let (mut client, done) = connect(
            None,
            move |socket| WsStream::with_shutdown(socket, Some(token.clone())),
            move |ws| {
                let fired = fired.clone();
                async move {
                    let (mut writer, mut reader) = ws.split();
                    fill_the_socket(&mut writer).await?;
                    let started = Instant::now();
                    r2e_core::rt::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        fired.cancel();
                    });
                    let got = reader.next().await;
                    let waited = started.elapsed();
                    assert!(matches!(got, Some(Ok(Message::Close(_)))), "got {got:?}");
                    assert!(
                        waited < Duration::from_millis(100) + SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT * 2,
                        "held {waited:?} after shutdown fired"
                    );
                    Ok(())
                }
            },
        )
        .await;
        send_peer_close(&mut client).await;
        assert!(finished(done).await.is_ok());
    }

    type Received = Option<Result<Message, WsError>>;

    /// #1655: on a socket too full to take a close frame, `frame` is already
    /// inbound when `WsReader::next` is raced against a timer: the call is
    /// cancelled in its wait, and what it read is yielded once, then `None`.
    async fn split_next_cancelled_on_a_full_socket(
        limit: Option<usize>,
        frame: ClientMessage,
        expected: fn(&Received) -> bool,
    ) {
        let filled = std::sync::Arc::new(tokio::sync::Notify::new());
        let go = filled.clone();
        let (mut client, done) = connect(limit, WsStream::new, move |ws| {
            let filled = filled.clone();
            async move {
                let (mut writer, mut reader) = ws.split();
                fill_the_socket(&mut writer).await?;
                filled.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let got = tokio::select! {
                    got = reader.next() => got,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => reader.next().await,
                };
                assert!(expected(&got), "got {got:?}");
                assert!(reader.next().await.is_none());
                Ok(())
            }
        })
        .await;
        go.notified().await;
        client.send(frame).await.unwrap();
        assert!(finished(done).await.is_ok());
    }

    #[r2e_core::test]
    async fn split_cancelled_next_keeps_the_peer_close_frame() {
        split_next_cancelled_on_a_full_socket(None, ClientMessage::Close(None), |got| {
            matches!(got, Some(Ok(Message::Close(_))))
        })
        .await;
    }

    #[r2e_core::test]
    async fn split_cancelled_next_keeps_the_too_big_error() {
        let oversized = ClientMessage::binary(vec![7u8; 4096]);
        split_next_cancelled_on_a_full_socket(Some(1024), oversized, |got| {
            matches!(got, Some(Err(WsError::Recv(_))))
        })
        .await;
    }

    /// The same on the unsplit stream, for the receive error of a `1009`.
    #[r2e_core::test]
    async fn cancelled_next_keeps_the_too_big_error() {
        let filled = std::sync::Arc::new(tokio::sync::Notify::new());
        let go = filled.clone();
        let (mut client, done) = connect(Some(1024), WsStream::new, move |mut ws| {
            let filled = filled.clone();
            async move {
                fill_the_unsplit_socket(&mut ws).await?;
                filled.notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let got = tokio::select! {
                    got = ws.next() => got,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => ws.next().await,
                };
                assert!(matches!(got, Some(Err(WsError::Recv(_)))), "got {got:?}");
                assert!(ws.next().await.is_none());
                Ok(())
            }
        })
        .await;
        go.notified().await;
        client.send(ClientMessage::binary(vec![7u8; 4096])).await.unwrap();
        assert!(finished(done).await.is_ok());
    }

    /// The frame is written but never answered (the client does not read):
    /// `close_with` gives `Ok(())` after the budget.
    #[r2e_core::test]
    async fn written_but_unanswered_close_is_ok() {
        for with_code in [true, false] {
            let (_client, done) = connect(None, WsStream::new, move |mut ws| async move {
                let started = Instant::now();
                let closed = unsplit_close(&mut ws, with_code).await;
                assert!(closed.is_ok(), "got {closed:?}");
                assert!(started.elapsed() >= CLOSE_HANDSHAKE_TIMEOUT);
                Ok(())
            })
            .await;
            assert!(finished(done).await.is_ok());
        }
    }

    /// A peer that floods the socket and never reads (so never answers our
    /// close frame): the budget must still end `close*`.
    #[r2e_core::test]
    async fn flooding_peer_cannot_starve_the_close_budget() {
        for with_code in [true, false] {
            let (client, done) = connect(None, WsStream::new, move |mut ws| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let started = Instant::now();
                let closed = tokio::time::timeout(
                    Duration::from_secs(5),
                    unsplit_close(&mut ws, with_code),
                )
                .await;
                let waited = started.elapsed();
                assert!(closed.is_ok(), "close* starved by a flooding peer: {waited:?}");
                assert!(waited < CLOSE_HANDSHAKE_TIMEOUT * 2, "waited {waited:?}");
                Ok(())
            })
            .await;
            let mut client = client;
            let flood = r2e_core::rt::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let mut frame = vec![0x82u8, 0x80 | 126, 0xFF, 0xFF, 0, 0, 0, 0];
                frame.extend(std::iter::repeat_n(0u8, 0xFFFF));
                let mut buf = Vec::new();
                for _ in 0..64 { buf.extend_from_slice(&frame); }
                let raw = match client.get_mut() {
                    tokio_tungstenite::MaybeTlsStream::Plain(s) => s,
                    _ => unreachable!(),
                };
                while raw.write_all(&buf).await.is_ok() {}
            });
            let result = finished(done).await;
            flood.abort();
            assert!(result.is_ok(), "with_code = {with_code}");
        }
    }

    /// After the peer's close was yielded, `close()` is a no-op and
    /// `close_with` fails with a `Send` error (the socket is terminated).
    #[r2e_core::test]
    async fn close_after_peer_close() {
        for with_code in [true, false] {
            let (mut client, done) = connect(None, WsStream::new, move |mut ws| async move {
                assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
                let closed = unsplit_close(&mut ws, with_code).await;
                if with_code {
                    assert!(matches!(closed, Err(WsError::Send(_))), "got {closed:?}");
                } else {
                    assert!(closed.is_ok(), "got {closed:?}");
                }
                Ok(())
            })
            .await;
            assert_eq!(close_from_the_peer(&mut client).await, Ok((1000, "bye".into())));
            assert!(finished(done).await.is_ok());
        }
    }

    /// The read half is parked on a silent peer when the write half closes:
    /// it is released by the close itself, discards what arrives afterwards,
    /// and gives up on the peer's answer after the handshake timeout.
    #[r2e_core::test]
    async fn split_reader_parked_on_a_silent_peer_is_released_by_the_writer_closing() {
        let (mut client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            let reading = r2e_core::rt::spawn(async move {
                let ended = reader.next().await;
                assert!(ended.is_none(), "a frame after the close was yielded: {ended:?}");
            });
            // Let the reader park on the socket.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let started = Instant::now();
            writer.close_with(4001, "done").await?;
            tokio::time::timeout(Duration::from_secs(1), reading)
                .await
                .expect("the parked reader was never released")
                .expect("the reader task panicked");
            let waited = started.elapsed();
            assert!(
                waited >= CLOSE_HANDSHAKE_TIMEOUT && waited < CLOSE_HANDSHAKE_TIMEOUT * 3,
                "expected about {CLOSE_HANDSHAKE_TIMEOUT:?}, waited {waited:?}"
            );
            Ok(())
        })
        .await;
        // The client never reads, so it never answers the close frame; what it
        // sends once the session is closing must not reach the handler.
        tokio::time::sleep(Duration::from_millis(300)).await;
        client.send(ClientMessage::text("late")).await.unwrap();
        assert!(finished(done).await.is_ok());
    }

    /// A receive error ends the session for the write half too: a writer
    /// parked on a peer that no longer reads is released with `Closed` when
    /// the reader hits a protocol error, so the handler can join its pump.
    #[r2e_core::test]
    async fn split_writer_parked_on_the_socket_is_released_by_a_receive_error() {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
        use tokio_tungstenite::tungstenite::protocol::frame::Frame;

        let (mut client, done) = connect(None, WsStream::new, |ws| async move {
            let (mut writer, mut reader) = ws.split();
            let pump = r2e_core::rt::spawn(async move {
                loop {
                    if let Err(error) = writer.send_binary(vec![0u8; 64 * 1024]).await {
                        return error;
                    }
                }
            });
            let got = reader.next().await;
            assert!(matches!(got, Some(Err(WsError::Recv(_)))), "got {got:?}");
            assert!(reader.next().await.is_none());
            let released = tokio::time::timeout(Duration::from_secs(3), pump).await;
            let error = released
                .expect("parked writer never released after a receive error")
                .unwrap();
            assert!(matches!(error, WsError::Closed), "got {error:?}");
            Ok(())
        })
        .await;
        // Let the writer fill the socket: the client never reads.
        tokio::time::sleep(Duration::from_millis(300)).await;
        // A text frame that is not UTF-8: a protocol error on the read side.
        let invalid = Frame::message(vec![0xffu8, 0xfe, 0xfd], OpCode::Data(Data::Text), true);
        client.send(ClientMessage::Frame(invalid)).await.unwrap();
        assert!(finished(done).await.is_ok());
    }
}

// ─── requested_protocols ───

fn offered(lines: &[&str]) -> Vec<String> {
    let mut headers = r2e_core::http::HeaderMap::new();
    for line in lines {
        headers.append(
            r2e_core::http::header::SEC_WEBSOCKET_PROTOCOL,
            line.parse().unwrap(),
        );
    }
    r2e_core::web::ws::requested_protocols(&headers)
        .map(str::to_string)
        .collect()
}

#[test]
fn requested_protocols_splits_and_trims_the_offer() {
    assert_eq!(
        offered(&["collab.v1, app.ticket.abc ,collab.v2"]),
        ["collab.v1", "app.ticket.abc", "collab.v2"]
    );
}

#[test]
fn requested_protocols_reads_every_header_line_in_order() {
    assert_eq!(offered(&["a, b", "c"]), ["a", "b", "c"]);
}

#[test]
fn requested_protocols_is_empty_without_the_header() {
    assert!(offered(&[]).is_empty());
    assert!(offered(&[" , "]).is_empty());
}

// ── WsBroadcaster / WsRooms: send variants, ids, emptiness ───────────────

mod broadcast_surface {
    use std::time::Duration;

    use r2e_core::http::ws::Message;
    use r2e_core::web::ws::{WsBroadcastReceiver, WsBroadcaster, WsRooms};

    async fn next(rx: &mut WsBroadcastReceiver) -> Message {
        let msg = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for a broadcast")
            .expect("broadcaster closed");
        (*msg).clone()
    }

    fn text(msg: &Message) -> String {
        match msg {
            Message::Text(t) => t.to_string(),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[r2e_core::test]
    async fn send_delivers_the_raw_message() {
        let broadcaster = WsBroadcaster::new(16);
        let mut rx = broadcaster.subscribe();
        broadcaster.send(Message::Binary(vec![1u8, 2, 3].into()));
        match next(&mut rx).await {
            Message::Binary(b) => assert_eq!(b.to_vec(), vec![1, 2, 3]),
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    #[r2e_core::test]
    async fn send_json_delivers_the_serialized_payload() {
        let broadcaster = WsBroadcaster::new(16);
        let mut rx = broadcaster.subscribe();
        broadcaster
            .send_json(&serde_json::json!({ "k": 1 }))
            .unwrap();
        assert_eq!(text(&next(&mut rx).await), r#"{"k":1}"#);
    }

    #[r2e_core::test]
    async fn send_from_skips_the_sender_and_reaches_the_others() {
        let broadcaster = WsBroadcaster::new(16);
        let mut rx = broadcaster.subscribe();
        let me = rx.client_id();
        broadcaster.send_from(me, Message::Text("mine".into()));
        broadcaster.send_from(me + 1, Message::Text("theirs".into()));
        assert_eq!(text(&next(&mut rx).await), "theirs");
    }

    #[r2e_core::test]
    async fn send_json_from_skips_the_sender_and_reaches_the_others() {
        let broadcaster = WsBroadcaster::new(16);
        let mut rx = broadcaster.subscribe();
        let me = rx.client_id();
        broadcaster
            .send_json_from(me, &serde_json::json!({ "from": "me" }))
            .unwrap();
        broadcaster
            .send_json_from(me + 1, &serde_json::json!({ "from": "them" }))
            .unwrap();
        assert_eq!(text(&next(&mut rx).await), r#"{"from":"them"}"#);
    }

    #[r2e_core::test]
    async fn every_subscriber_gets_its_own_client_id() {
        let broadcaster = WsBroadcaster::new(16);
        let first = broadcaster.subscribe();
        let second = broadcaster.subscribe();
        assert_ne!(first.client_id(), second.client_id());
    }

    #[r2e_core::test]
    async fn is_empty_tracks_messages_pending_for_a_subscriber() {
        let broadcaster = WsBroadcaster::new(16);
        let mut rx = broadcaster.subscribe();
        assert!(broadcaster.is_empty());
        broadcaster.send_text("pending");
        assert!(!broadcaster.is_empty());
        next(&mut rx).await;
        assert!(broadcaster.is_empty());
    }

    #[r2e_core::test]
    async fn rooms_is_empty_until_a_room_exists() {
        let rooms: WsRooms = WsRooms::new(16);
        assert!(rooms.is_empty());
        let _room = rooms.room("chat".to_string());
        assert!(!rooms.is_empty());
    }

    #[r2e_core::test]
    async fn rooms_reap_empty_keeps_only_the_rooms_with_subscribers() {
        let rooms: WsRooms = WsRooms::new(16);
        let kept = rooms.room("kept".to_string());
        let _rx = kept.subscribe();
        let _a = rooms.room("a".to_string());
        let _b = rooms.room("b".to_string());

        assert_eq!(rooms.reap_empty(), 2);
        assert_eq!(rooms.room_count(), 1);
        // The survivor is the subscribed room: re-fetching it reuses the
        // existing broadcaster rather than creating a new one.
        assert_eq!(rooms.room("kept".to_string()).subscriber_count(), 1);
    }
}

// ── WsStream helpers over a live socket ──────────────────────────────────

mod stream_surface {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use r2e_core::http::ws::{Message, WebSocketUpgrade};
    use r2e_core::http::Routes;
    use r2e_core::rt::CancelToken;
    use r2e_core::web::ws::{run_ws_handler, WsError, WsHandler, WsStream};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    type ClientStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    type Done = tokio::sync::oneshot::Receiver<Result<(), WsError>>;

    /// How the `/ws` route is set up.
    #[derive(Clone, Default)]
    struct Setup {
        /// Subprotocols the route supports.
        supported: Vec<&'static str>,
        /// The route's `max_message_size`.
        limit: Option<usize>,
        /// The shutdown token handed to `WsStream::with_shutdown`.
        shutdown: Option<CancelToken>,
        /// The subprotocol the client offers.
        offer: Option<&'static str>,
    }

    async fn connect<F, Fut>(setup: Setup, f: F) -> (ClientStream, Done)
    where
        F: Fn(WsStream) -> Fut + Clone + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), WsError>> + Send + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let route_setup = setup.clone();
        let router = Routes::new().route(
            "/ws",
            r2e_core::http::routing::get(move |_: (), req: r2e_core::http::Request| {
                let f = f.clone();
                let tx = tx.clone();
                let setup = route_setup.clone();
                async move {
                    use r2e_core::http::extract::FromRequestParts;
                    let (mut parts, _) = req.into_parts();
                    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
                        .await
                        .map_err(r2e_core::http::response::IntoResponse::into_response)?;
                    let upgrade = r2e_core::web::ws::__limit_upgrade(upgrade, setup.limit, None)
                        .protocols(setup.supported.clone());
                    Ok::<_, r2e_core::http::Response>(upgrade.on_upgrade(
                        move |socket| async move {
                            let ws = WsStream::with_shutdown(socket, setup.shutdown.clone());
                            let result = f(ws).await;
                            if let Some(tx) = tx.lock().unwrap().take() {
                                let _ = tx.send(result);
                            }
                        },
                    ))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        r2e_core::rt::spawn(async move {
            r2e_core::http::server::serve(
                listener,
                router,
                std::future::pending::<()>(),
                Default::default(),
            )
            .await
            .unwrap();
        });
        let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
        if let Some(offer) = setup.offer {
            request
                .headers_mut()
                .insert("Sec-WebSocket-Protocol", offer.parse().unwrap());
        }
        let (client, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("client connect");
        (client, rx)
    }

    async fn recv(client: &mut ClientStream) -> ClientMessage {
        tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("stream ended")
            .expect("protocol error")
    }

    async fn recv_text(client: &mut ClientStream) -> String {
        match recv(client).await {
            ClientMessage::Text(t) => t.to_string(),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// The handler's result; a handler that panicked (failed assertion)
    /// drops the sender, which fails the test here.
    async fn finished(done: Done) -> Result<(), WsError> {
        tokio::time::timeout(Duration::from_secs(10), done)
            .await
            .expect("the handler never finished")
            .expect("the handler panicked")
    }

    fn describe(protocol: Option<&str>) -> String {
        match protocol {
            Some(p) => format!("protocol={p}"),
            None => "protocol=<none>".to_string(),
        }
    }

    #[r2e_core::test]
    async fn protocol_reports_the_negotiated_subprotocol() {
        let setup = Setup {
            supported: vec!["chat.v1"],
            offer: Some("chat.v1"),
            ..Setup::default()
        };
        let (mut client, done) = connect(setup, |mut ws: WsStream| async move {
            let line = describe(ws.protocol());
            ws.send_text(line).await
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "protocol=chat.v1");
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn protocol_is_none_without_a_negotiated_subprotocol() {
        let setup = Setup {
            supported: vec!["chat.v1"],
            ..Setup::default()
        };
        let (mut client, done) = connect(setup, |mut ws: WsStream| async move {
            let line = describe(ws.protocol());
            ws.send_text(line).await
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "protocol=<none>");
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn shutdown_token_is_none_without_one() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            let line = format!("token={}", ws.shutdown_token().is_some());
            ws.send_text(line).await
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "token=false");
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn shutdown_token_is_the_one_given_at_construction() {
        let token = CancelToken::new();
        let setup = Setup {
            shutdown: Some(token.clone()),
            ..Setup::default()
        };
        let observed = token.clone();
        let (mut client, done) = connect(setup, move |mut ws: WsStream| {
            let observed = observed.clone();
            async move {
                let before = ws.shutdown_token().map(|t| t.is_cancelled());
                observed.cancel();
                let after = ws.shutdown_token().map(|t| t.is_cancelled());
                ws.send_text(format!("{before:?}->{after:?}")).await
            }
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "Some(false)->Some(true)");
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn send_json_and_send_binary_reach_the_client() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            ws.send_json(&serde_json::json!({ "a": 1 })).await?;
            ws.send_binary(vec![7u8, 8, 9]).await
        })
        .await;
        assert_eq!(recv_text(&mut client).await, r#"{"a":1}"#);
        match recv(&mut client).await {
            ClientMessage::Binary(b) => assert_eq!(b.to_vec(), vec![7, 8, 9]),
            other => panic!("expected Binary, got {other:?}"),
        }
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn next_text_skips_binary_frames_and_ends_on_close() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            let first = ws.next_text().await.expect("a text message")?;
            ws.send_text(format!("got:{first}")).await?;
            assert!(ws.next_text().await.is_none(), "close must end next_text");
            Ok(())
        })
        .await;
        client.send(ClientMessage::binary(vec![1u8])).await.unwrap();
        client.send(ClientMessage::text("hello")).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "got:hello");
        client.close(None).await.unwrap();
        finished(done).await.unwrap();
    }

    #[derive(serde::Deserialize)]
    struct Payload {
        n: u32,
    }

    #[r2e_core::test]
    async fn next_json_skips_binary_frames_decodes_text_and_ends_on_close() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            let payload: Payload = ws.next_json().await.expect("a json message")?;
            ws.send_text(format!("n={}", payload.n)).await?;
            let bad = ws.next_json::<Payload>().await.expect("a second message");
            assert!(matches!(bad, Err(WsError::Json(_))), "not JSON");
            ws.send_text("bad-json").await?;
            assert!(
                ws.next_json::<Payload>().await.is_none(),
                "close must end next_json"
            );
            Ok(())
        })
        .await;
        client.send(ClientMessage::binary(vec![1u8])).await.unwrap();
        client.send(ClientMessage::text(r#"{"n":7}"#)).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "n=7");
        client.send(ClientMessage::text("not json")).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "bad-json");
        client.close(None).await.unwrap();
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn next_text_reports_an_oversized_message_as_an_error() {
        let setup = Setup {
            limit: Some(16),
            ..Setup::default()
        };
        let (mut client, done) = connect(setup, |mut ws: WsStream| async move {
            match ws.next_text().await {
                Some(Err(WsError::Recv(_))) => Ok(()),
                Some(Err(e)) => panic!("expected a receive error, got {e}"),
                Some(Ok(t)) => panic!("expected a receive error, got text {t:?}"),
                None => panic!("expected a receive error, got end-of-stream"),
            }
        })
        .await;
        let _ = client.send(ClientMessage::text("x".repeat(64))).await;
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn next_json_reports_an_oversized_message_as_an_error() {
        let setup = Setup {
            limit: Some(16),
            ..Setup::default()
        };
        let (mut client, done) = connect(setup, |mut ws: WsStream| async move {
            match ws.next_json::<Payload>().await {
                Some(Err(WsError::Recv(_))) => Ok(()),
                Some(Err(e)) => panic!("expected a receive error, got {e}"),
                Some(Ok(_)) => panic!("expected a receive error, got a payload"),
                None => panic!("expected a receive error, got end-of-stream"),
            }
        })
        .await;
        let _ = client
            .send(ClientMessage::text(format!(r#"{{"n":1,"pad":"{}"}}"#, "x".repeat(64))))
            .await;
        finished(done).await.unwrap();
    }

    #[r2e_core::test]
    async fn on_each_replies_through_the_handler_and_stops_on_close() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            ws.on_each(|msg| async move {
                match msg {
                    Message::Text(t) => Some(Message::Text(format!("echo:{t}").into())),
                    _ => None,
                }
            })
            .await;
            Ok(())
        })
        .await;
        client.send(ClientMessage::text("a")).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "echo:a");
        client.send(ClientMessage::binary(vec![0u8])).await.unwrap();
        client.send(ClientMessage::text("b")).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "echo:b");
        client.close(None).await.unwrap();
        finished(done).await.unwrap();
    }

    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl WsHandler for Recorder {
        async fn on_connect(&mut self, ws: &mut WsStream) {
            self.0.lock().unwrap().push("connect".into());
            ws.send_text("welcome").await.unwrap();
        }

        async fn on_message(&mut self, ws: &mut WsStream, msg: Message) {
            if let Message::Text(t) = msg {
                self.0.lock().unwrap().push(format!("message:{t}"));
                ws.send_text(format!("echo:{t}")).await.unwrap();
            }
        }

        async fn on_close(&mut self) {
            self.0.lock().unwrap().push("close".into());
        }
    }

    #[r2e_core::test]
    async fn run_ws_handler_drives_connect_messages_and_close_in_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let handler_log = log.clone();
        let (mut client, done) = connect(Setup::default(), move |ws: WsStream| {
            let log = handler_log.clone();
            async move {
                run_ws_handler(ws, Recorder(log)).await;
                Ok(())
            }
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "welcome");
        client.send(ClientMessage::text("x")).await.unwrap();
        assert_eq!(recv_text(&mut client).await, "echo:x");
        client.close(None).await.unwrap();
        finished(done).await.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["connect".to_string(), "message:x".into(), "close".into()]
        );
    }

    #[r2e_core::test]
    async fn sink_close_sends_a_close_frame() {
        let (mut client, done) = connect(Setup::default(), |mut ws: WsStream| async move {
            ws.send_text("bye").await?;
            SinkExt::close(&mut ws).await?;
            // Keep the socket alive: only the close frame may end the session
            // on the client side, not a dropped connection.
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(())
        })
        .await;
        assert_eq!(recv_text(&mut client).await, "bye");
        assert!(
            matches!(recv(&mut client).await, ClientMessage::Close(_)),
            "the sink must close with a close frame"
        );
        finished(done).await.unwrap();
    }
}
