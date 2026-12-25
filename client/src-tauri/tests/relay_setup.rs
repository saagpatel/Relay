// While a copy waits for the relay to start, the wait has one fixed limit, and
// a peer that leaves ends it at once. Uses a signaling server stand-in.

use std::future::Future;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use relay_lib::error::AppError;
use relay_lib::network::signaling::SignalingClient;
use relay_lib::transfer::code::TransferCode;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::MaybeTlsStream;

/// A stand-in that reads the relay request, then sends `reply` every 50 ms
/// without ever saying the relay is active.
async fn stand_in(reply: &'static str) -> SignalingClient {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _relay_request = ws.next().await;
        loop {
            if ws.send(Message::Text(reply.into())).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let code = TransferCode::generate(1).to_code_string();
    SignalingClient::connect(&format!("ws://127.0.0.1:{port}"), &code)
        .await
        .unwrap()
}

/// The test's own limit, so that a request whose limit is broken fails here
/// instead of running for ever.
async fn within_3_seconds<T>(request: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), request)
        .await
        .expect("the request ran past its own limit")
}

/// Unrelated messages keep arriving, so every read succeeds. The limit is for
/// the whole exchange and does not start again with each message.
#[tokio::test]
async fn unrelated_messages_do_not_restart_the_relay_setup_limit() {
    let mut client = stand_in(r#"{"type":"cert_fingerprint"}"#).await;
    let result = within_3_seconds(client.request_relay_within(Duration::from_millis(600))).await;
    assert!(
        matches!(result, Err(AppError::ConnectionTimeout)),
        "{result:?}"
    );
}

/// A peer that leaves while we wait ends the wait, without waiting out the limit.
#[tokio::test]
async fn a_peer_that_leaves_ends_the_relay_wait_at_once() {
    let mut client = stand_in(r#"{"type":"peer_disconnected"}"#).await;
    let result = within_3_seconds(client.request_relay_within(Duration::from_secs(30))).await;
    assert!(matches!(result, Err(AppError::WebSocket(_))), "{result:?}");
}

/// Small messages leave at once instead of waiting for an acknowledgement.
#[tokio::test]
async fn the_connection_does_not_hold_small_messages_back() {
    let ws = stand_in(r#"{"type":"relay_request"}"#).await.into_ws();
    let MaybeTlsStream::Plain(tcp) = ws.get_ref() else {
        panic!("a plain connection was expected");
    };
    assert!(tcp.nodelay().unwrap());
}
