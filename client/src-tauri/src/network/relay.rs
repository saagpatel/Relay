// Relay transport — wraps a WebSocket connection for relayed file transfer.
//
// When direct QUIC fails (NAT, firewalls), both peers fall back to relaying
// through the signaling server. This module provides the same send/recv
// interface as QUIC streams but over WebSocket binary frames.
//
// Wire format: same as QUIC — 4-byte big-endian length prefix + sealed frame
// (network/secure.rs). The relay only ever sees ciphertext.

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tracing::debug;

use crate::error::{AppError, AppResult};

/// The underlying WebSocket stream type (same as signaling).
pub type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(crate) type RelaySend<'a> = SplitSink<&'a mut WsStream, Message>;
pub(crate) type RelayRecv<'a> = SplitStream<&'a mut WsStream>;

/// A relay stream wrapping a WebSocket for peer-to-peer message exchange.
pub struct RelayStream {
    ws: WsStream,
}

impl RelayStream {
    /// Wrap an existing WebSocket connection as a relay stream.
    pub fn new(ws: WsStream) -> Self {
        Self { ws }
    }

    /// Borrow the two directions separately, to use them at the same time.
    pub(crate) fn halves(&mut self) -> (RelaySend<'_>, RelayRecv<'_>) {
        (&mut self.ws).split()
    }

    /// Send one sealed frame as a binary WebSocket message.
    pub async fn send_frame(&mut self, payload: Vec<u8>) -> AppResult<()> {
        send_to(&mut self.ws, payload).await
    }

    /// Receive one sealed frame from a binary WebSocket message.
    pub async fn recv_frame(&mut self) -> AppResult<Vec<u8>> {
        recv_from(&mut self.ws).await
    }

    /// Close the relay WebSocket connection.
    pub async fn close(&mut self) -> AppResult<()> {
        self.ws.close(None).await.ok();
        Ok(())
    }
}

pub(crate) async fn send_to(
    sink: &mut (impl Sink<Message, Error = WsError> + Unpin),
    payload: Vec<u8>,
) -> AppResult<()> {
    let len =
        u32::try_from(payload.len()).map_err(|_| AppError::Transfer("frame too large".into()))?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&payload);

    sink.send(Message::Binary(frame.into()))
        .await
        .map_err(|e| lost("send", e))
}

pub(crate) async fn recv_from(
    stream: &mut (impl Stream<Item = Result<Message, WsError>> + Unpin),
) -> AppResult<Vec<u8>> {
    loop {
        let raw = stream
            .next()
            .await
            .ok_or(AppError::ConnectionLost)?
            .map_err(|e| lost("recv", e))?;

        match raw {
            Message::Binary(data) => {
                if data.len() < 4 {
                    return Err(AppError::Transfer(
                        "relay message too short (< 4 bytes)".into(),
                    ));
                }

                let len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
                if len > crate::protocol::messages::MAX_FRAME_BYTES {
                    return Err(AppError::Transfer(format!(
                        "relay message too large: {len} bytes"
                    )));
                }

                if data.len() != 4 + len {
                    return Err(AppError::Transfer(format!(
                        "relay message length mismatch: header says {len}, got {} payload bytes",
                        data.len() - 4
                    )));
                }

                return Ok(data[4..].to_vec());
            }
            Message::Close(_) => return Err(AppError::ConnectionLost),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {
                continue;
            }
            Message::Text(_) => {
                // During relay mode, we might get a JSON error from the server
                debug!("relay: ignoring text message");
                continue;
            }
        }
    }
}

/// For the log: what went wrong, without words of the server or a library.
pub(crate) fn kind(error: &WsError) -> String {
    match error {
        WsError::Io(e) => e.kind().to_string(),
        WsError::ConnectionClosed | WsError::AlreadyClosed => "closed".into(),
        WsError::Http(answer) => format!("HTTP status {}", answer.status().as_u16()),
        _ => "WebSocket error".into(),
    }
}

/// The connection is gone. The log keeps the kind of the error; people get one clear line.
fn lost(step: &str, e: WsError) -> AppError {
    debug!("relay {step}: {}", kind(&e));
    AppError::ConnectionLost
}
