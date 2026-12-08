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
