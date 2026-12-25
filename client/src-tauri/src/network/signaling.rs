// WebSocket signaling client for peer discovery and key exchange.
//
// Protocol:
// 1. Sender connects to /ws and is allocated a nameplate; receiver connects to
//    /ws/{nameplate}. Only the nameplate reaches the server: the words of the
//    code are the SPAKE2 password and stay on the peers.
// 2. Send "register" with role + local peer info (sender then reads "allocated")
// 3. Wait for "peer_joined" with peer's network info
// 4. Exchange SPAKE2 messages (forwarded by server)
// 5. Key confirmation: exchange cert fingerprints sealed under the
//    direction-specific key for this role (protocol 3.0.0). A reflected or
//    forged message fails to open, so finishing this step proves the peer
//    derived the same SPAKE2 key in the opposite role.
// 6. Send "disconnect" and close

use std::net::{SocketAddr, SocketAddrV4};

use base64::prelude::*;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::value::{to_raw_value, RawValue};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Error as WsError, Message},
};
use tracing::{debug, info, warn};

use crate::crypto::aes_gcm::{ChunkDecryptor, ChunkEncryptor};
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::homes;
use crate::network::relay::kind;
use crate::protocol::version::{is_peer_protocol_compatible, CURRENT_PROTOCOL_VERSION};
use crate::transfer::code::{parse_nameplate, TransferCode};

/// Information about a peer's network addresses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub public_ip: String,
    #[serde(default)]
    pub public_port: u16,
    #[serde(default)]
    pub local_ip: String,
    #[serde(default)]
    pub local_port: u16,
}

/// Message format matching the Go server's SignalMessage.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignalMessage {
    #[serde(rename = "type")]
    msg_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peer_info: Option<PeerInfo>,
    /// Not read with the message: a broken one must not lose the rest.
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<Box<RawValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol_version: Option<String>,
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// What the other peer's signaling traffic meant while a sender waits for a direct connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaySignal {
    /// The peer asked for the relay.
    Requested,
    /// The peer left the signaling room (it also does so once its direct connection is up).
    PeerLeft,
    /// Something else; the caller decides what to do with it.
    Other,
}

/// WebSocket client for the signaling server.
pub struct SignalingClient {
    ws: WsStream,
    role: Option<Role>,
    /// The other side's first message, if it came before the word that they joined.
    early_spake2: Option<SignalMessage>,
}

/// How long to wait in all for the other peer to opt in to the relay.
const RELAY_SETUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long to wait for the signaling handshake, and for a sender's nameplate.
pub const ALLOCATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The payload of a key confirmation.
#[derive(Serialize, Deserialize)]
struct Extra {
    /// Sealed, see `homes`.
    outside_address: String,
}

/// Associated data for a key-confirmation message sent by `role`.
fn confirmation_aad(role: Role) -> Vec<u8> {
    let mut aad = b"relay/3.0.0 confirm ".to_vec();
    aad.extend_from_slice(role.label());
    aad
}

impl SignalingClient {
    /// Join the room for an existing transfer code. Only the code's nameplate
    /// is sent to the server; the password words never leave this process.
    pub async fn connect(server_url: &str, code: &str) -> AppResult<Self> {
        let room = TransferCode::parse(code)?.room();
        Self::open(server_url, &format!("/ws/{room}")).await
    }

    /// Open a sender connection that asks the server to allocate a nameplate.
    /// Follow with `register("sender", ..)` and `wait_for_allocation`.
    pub async fn allocate(server_url: &str) -> AppResult<Self> {
        Self::open(server_url, "/ws").await
    }

    async fn open(server_url: &str, path: &str) -> AppResult<Self> {
        // Normalize URL: strip trailing slash
        let base = server_url.trim_end_matches('/');
        let url = format!("{base}{path}");
        info!("signaling: connecting");

        // Bound what the server or a relayed peer can make us buffer before
        // anything is authenticated: one relay frame plus its length prefix.
        let limit = crate::protocol::messages::MAX_FRAME_BYTES + 4;
        let config = WebSocketConfig::default()
            .max_message_size(Some(limit))
            .max_frame_size(Some(limit));
        // Relay frames go over this connection too. Each is written whole, so
        // TCP must not hold a small one back until the one before is
        // acknowledged: that costs about 40 ms for every small file.
        let send_at_once = true;
        let (ws, _response) = tokio::time::timeout(
            ALLOCATION_TIMEOUT,
            connect_async_with_config(&url, Some(config), send_at_once),
        )
        .await
        .map_err(|_| AppError::WebSocket("timed out connecting to the signaling server".into()))?
        .map_err(|e| failed("failed to connect", e))?;

        info!("signaling: connected");
        Ok(Self {
            ws,
            role: None,
            early_spake2: None,
        })
    }

    /// Register with the signaling server as sender or receiver.
    pub async fn register(&mut self, role: &str, local_addr: Option<SocketAddr>) -> AppResult<()> {
        let parsed_role = Role::parse(role)?;
        let peer_info = local_addr.map(|addr| {
            let ip = addr.ip();
            // Replace unspecified (0.0.0.0) with actual local IP
            let local_ip = if ip.is_unspecified() {
                get_local_ip().unwrap_or_else(|| "127.0.0.1".to_string())
            } else {
                ip.to_string()
            };
            PeerInfo {
                public_ip: String::new(), // server detects this
                public_port: 0,
                local_ip,
                local_port: addr.port(),
            }
        });

        let msg = SignalMessage {
            msg_type: "register".into(),
            role: Some(role.into()),
            peer_info,
            message: None,
            code: None,
            payload: None,
            protocol_version: None,
        };

        self.send_json(&msg).await?;
        self.role = Some(parsed_role);
        info!("signaling: registered as {role}");
        Ok(())
    }

    /// After `allocate` and `register("sender", ..)`: the nameplate the server
    /// allocated for this transfer.
    /// Gives up after `ALLOCATION_TIMEOUT` so a silent server cannot hang the
    /// sender's start.
    pub async fn wait_for_allocation(&mut self) -> AppResult<u32> {
        tokio::time::timeout(ALLOCATION_TIMEOUT, self.read_allocation())
            .await
            .map_err(|_| {
                AppError::WebSocket(format!(
                    "signaling server did not allocate a nameplate within {}s",
                    ALLOCATION_TIMEOUT.as_secs()
                ))
            })?
    }

    async fn read_allocation(&mut self) -> AppResult<u32> {
        loop {
            let msg = self.recv_json().await?;
            match msg.msg_type.as_str() {
                "allocated" => {
                    let nameplate = msg
                        .code
                        .ok_or_else(|| AppError::WebSocket("allocated missing nameplate".into()))?;
                    let nameplate = parse_nameplate(&nameplate)?;
                    info!("signaling: allocated nameplate {nameplate}");
                    return Ok(nameplate);
                }
                "error" => {
                    return Err(refused("server", msg));
                }
                _ => {
                    debug!("signaling: ignoring another message while waiting for allocation");
                }
            }
        }
    }

    /// Wait for the peer to join. Returns the peer's network info. The server tells one side after
    /// the other, so the first message of the side that hears it first can be here earlier. It is
    /// never sent again, so it is kept for the key exchange.
    pub async fn wait_for_peer(&mut self) -> AppResult<PeerInfo> {
        loop {
            let msg = self.recv_json().await?;
            match msg.msg_type.as_str() {
                "peer_joined" => {
                    let info = msg.peer_info.ok_or_else(|| {
                        AppError::WebSocket("peer_joined missing peer_info".into())
                    })?;
                    info!("signaling: peer joined");
                    return Ok(info);
                }
                "error" => {
                    return Err(refused("server", msg));
                }
                "spake2" => self.early_spake2 = Some(msg),
                // Whoever comes next begins anew.
                "peer_disconnected" => self.early_spake2 = None,
                _ => {
                    debug!("signaling: ignoring another message while waiting for peer");
                }
            }
        }
    }

    /// Exchange SPAKE2 messages through the signaling server.
    /// Sends our outbound message, receives the peer's message.
    pub async fn exchange_spake2(&mut self, outbound: &[u8]) -> AppResult<Vec<u8>> {
        // Send our SPAKE2 message
        let encoded = BASE64_STANDARD.encode(outbound);
        let msg = SignalMessage {
            msg_type: "spake2".into(),
            message: Some(encoded),
            role: None,
            code: None,
            peer_info: None,
            payload: None,
            protocol_version: None,
        };
        self.send_json(&msg).await?;
        debug!("signaling: sent SPAKE2 message ({} bytes)", outbound.len());

        // Wait for peer's SPAKE2 message
        loop {
            let msg = match self.early_spake2.take() {
                Some(early) => early,
                None => self.recv_json().await?,
            };
            match msg.msg_type.as_str() {
                "spake2" => {
                    let encoded = msg.message.ok_or_else(|| {
                        AppError::WebSocket("spake2 message missing payload".into())
                    })?;
                    let decoded = BASE64_STANDARD
                        .decode(&encoded)
                        .map_err(|e| AppError::WebSocket(format!("bad base64: {e}")))?;
                    debug!(
                        "signaling: received SPAKE2 message ({} bytes)",
                        decoded.len()
                    );
                    return Ok(decoded);
                }
                "error" => {
                    return Err(refused("server", msg));
                }
                _ => {
                    debug!("signaling: ignoring another message during SPAKE2 exchange");
                }
            }
        }
    }

    /// Explicit key confirmation. Exchange QUIC certificate fingerprints, each
    /// sealed with the sender's direction key and bound to its role. `encryption_key`
    /// is the raw SPAKE2 output. Returns the peer's cert fingerprint, which the
    /// caller pins on the QUIC connection (`QuicEndpoint::pin_peer` / `connect`).
    /// Requires `register` first.
    pub async fn exchange_cert_fingerprint(
        &mut self,
        our_fingerprint: &[u8; 32],
        encryption_key: &[u8; 32],
    ) -> AppResult<[u8; 32]> {
        let confirmed = self.confirm(our_fingerprint, encryption_key, None).await?;
        Ok(confirmed.0)
    }

    /// `exchange_cert_fingerprint` that also sends `our_address`, if there is
    /// one, and returns the other side's, if a readable one came. It travels in
    /// `payload`, sealed on its own: older copies ignore that field, and the
    /// server passes it on. Whatever becomes of it, the confirmation is the same.
    pub async fn confirm(
        &mut self,
        our_fingerprint: &[u8; 32],
        encryption_key: &[u8; 32],
        our_address: Option<SocketAddrV4>,
    ) -> AppResult<([u8; 32], Option<SocketAddrV4>)> {
        let role = self.role.ok_or_else(|| {
            AppError::Crypto("key confirmation requires a registered role".into())
        })?;
        let keys = SessionKeys::derive(encryption_key, role)?;

        // Seal our fingerprint with the key for our direction
        let encryptor = ChunkEncryptor::new(&keys.send, 0)?;
        let (ciphertext, nonce) =
            encryptor.encrypt_one(our_fingerprint, &confirmation_aad(role))?;

        let payload = our_address
            .map(|address| homes::seal(address, encryption_key, role))
            .transpose()?
            .map(|outside_address| to_raw_value(&Extra { outside_address }))
            .transpose()
            .map_err(|e| AppError::Serialization(e.to_string()))?;

        // Pack nonce + ciphertext and base64-encode
        let mut packed = Vec::with_capacity(12 + ciphertext.len());
        packed.extend_from_slice(&nonce);
        packed.extend_from_slice(&ciphertext);
        let encoded = BASE64_STANDARD.encode(&packed);

        let msg = SignalMessage {
            msg_type: "cert_fingerprint".into(),
            message: Some(encoded),
            role: None,
            code: None,
            peer_info: None,
            payload,
            protocol_version: None,
        };
        self.send_json(&msg).await?;
        debug!("signaling: sent cert fingerprint");

        // Wait for peer's cert fingerprint
        loop {
            let msg = self.recv_json().await?;
            match msg.msg_type.as_str() {
                "cert_fingerprint" => {
                    let encoded = msg.message.ok_or_else(|| {
                        AppError::WebSocket("cert_fingerprint missing payload".into())
                    })?;
                    let packed = BASE64_STANDARD
                        .decode(&encoded)
                        .map_err(|e| AppError::WebSocket(format!("bad base64: {e}")))?;

                    if packed.len() < 12 {
                        return Err(AppError::WebSocket("cert_fingerprint too short".into()));
                    }

                    let nonce: [u8; 12] = packed[..12]
                        .try_into()
                        .map_err(|_| AppError::WebSocket("bad nonce".into()))?;
                    let ciphertext = &packed[12..];

                    let decryptor = ChunkDecryptor::new(&keys.recv)?;
                    let plaintext = decryptor
                        .decrypt_one(ciphertext, &nonce, &confirmation_aad(role.peer()))
                        .map_err(|_| {
                            AppError::Crypto(
                                "key confirmation failed: peer does not hold the same key".into(),
                            )
                        })?;

                    if plaintext.len() != 32 {
                        return Err(AppError::WebSocket(format!(
                            "cert fingerprint wrong size: {} (expected 32)",
                            plaintext.len()
                        )));
                    }

                    let mut fingerprint = [0u8; 32];
                    fingerprint.copy_from_slice(&plaintext);
                    debug!("signaling: received peer cert fingerprint");
                    let their_address = msg
                        .payload
                        .as_ref()
                        .and_then(|payload| serde_json::from_str::<Extra>(payload.get()).ok())
                        .and_then(|extra| {
                            homes::unseal(&extra.outside_address, encryption_key, role)
                        });
                    return Ok((fingerprint, their_address));
                }
                // Cancelled just now, for example. Nothing more comes from there.
                "peer_disconnected" => {
                    return Err(AppError::WebSocket(
                        "the other side left before the connection was made".into(),
                    ));
                }
                "error" => {
                    return Err(refused("server", msg));
                }
                _ => {
                    debug!("signaling: ignoring another message during fingerprint exchange");
                }
            }
        }
    }

    /// Request relay mode from the signaling server.
    /// Sends a relay_request, waits for relay_active confirmation.
    pub async fn request_relay(&mut self) -> AppResult<()> {
        self.request_relay_within(RELAY_SETUP_TIMEOUT).await
    }

    /// `request_relay` with the limit given; tests pass a short one.
    #[doc(hidden)]
    pub async fn request_relay_within(&mut self, limit: std::time::Duration) -> AppResult<()> {
        // The other peer must opt in too, so one deadline covers the whole
        // exchange, writes included: a peer that never does cannot hold this open.
        tokio::time::timeout(limit, self.request_relay_exchange())
            .await
            .map_err(|_| AppError::ConnectionTimeout)?
    }

    async fn request_relay_exchange(&mut self) -> AppResult<()> {
        let msg = SignalMessage {
            msg_type: "relay_request".into(),
            role: None,
            message: None,
            code: None,
            peer_info: None,
            payload: None,
            protocol_version: None,
        };
        self.send_json(&msg).await?;
        info!("signaling: sent relay_request");

        // Wait for relay_active.
        loop {
            let msg = self.recv_json().await?;
            match msg.msg_type.as_str() {
                "relay_active" => {
                    info!("signaling: relay mode activated");
                    // Send relay_ready to tell the server we're done with
                    // JSON signaling and ready for binary relay traffic.
                    let ready = SignalMessage {
                        msg_type: "relay_ready".into(),
                        role: None,
                        message: None,
                        code: None,
                        peer_info: None,
                        payload: None,
                        protocol_version: None,
                    };
                    self.send_json(&ready).await?;
                    return Ok(());
                }
                "error" => {
                    return Err(refused("relay", msg));
                }
                "peer_disconnected" => {
                    return Err(AppError::WebSocket(
                        "the other side left before the relay was ready".into(),
                    ));
                }
                _ => {
                    debug!("signaling: ignoring another message while waiting for relay_active");
                }
            }
        }
    }

    /// Wait for the next signaling message and say what it was. A departure is
    /// reported as `PeerLeft`, never as a request for the relay.
    pub async fn watch_for_relay_request(&mut self) -> AppResult<RelaySignal> {
        let msg = self.recv_json().await?;
        match msg.msg_type.as_str() {
            "relay_request" => {
                info!("signaling: peer requested relay");
                Ok(RelaySignal::Requested)
            }
            "peer_disconnected" => Ok(RelaySignal::PeerLeft),
            "error" => Err(refused("server", msg)),
            _ => {
                debug!("signaling: got another message instead of relay_request");
                Ok(RelaySignal::Other)
            }
        }
    }

    /// Extract the underlying WebSocket stream for relay mode.
    /// Consumes the signaling client without sending a disconnect.
    pub fn into_ws(self) -> WsStream {
        self.ws
    }

    /// Send a disconnect message and close the WebSocket.
    pub async fn disconnect(mut self) -> AppResult<()> {
        let msg = SignalMessage {
            msg_type: "disconnect".into(),
            role: None,
            message: None,
            code: None,
            peer_info: None,
            payload: None,
            protocol_version: None,
        };
        self.send_json(&msg).await.ok(); // best-effort
        self.ws.close(None).await.ok();
        info!("signaling: disconnected");
        Ok(())
    }

    // -- Internal helpers --

    async fn send_json(&mut self, msg: &SignalMessage) -> AppResult<()> {
        let mut envelope = msg.clone();
        if envelope.protocol_version.is_none() {
            envelope.protocol_version = Some(CURRENT_PROTOCOL_VERSION.to_string());
        }

        let json = serde_json::to_string(&envelope)
            .map_err(|e| AppError::WebSocket(format!("serialize: {e}")))?;
        self.ws
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| failed("send", e))?;
        Ok(())
    }

    async fn recv_json(&mut self) -> AppResult<SignalMessage> {
        loop {
            let raw = self
                .ws
                .next()
                .await
                .ok_or_else(|| AppError::WebSocket("connection closed".into()))?
                .map_err(|e| failed("recv", e))?;

            match raw {
                Message::Text(text) => {
                    let msg: SignalMessage = serde_json::from_str(&text)
                        .map_err(|e| AppError::WebSocket(format!("deserialize: {e}")))?;
                    if let Some(peer_version) = msg.protocol_version.as_deref() {
                        if !is_peer_protocol_compatible(peer_version) {
                            return Err(AppError::WebSocket(format!(
                                "incompatible signaling protocol version '{peer_version}' (local {CURRENT_PROTOCOL_VERSION})"
                            )));
                        }
                    } else {
                        debug!(
                            "signaling: protocol_version missing; assuming legacy-compatible peer"
                        );
                    }
                    return Ok(msg);
                }
                Message::Close(_) => {
                    return Err(AppError::WebSocket("server closed connection".into()));
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {
                    // tokio-tungstenite handles ping/pong automatically
                    continue;
                }
                Message::Binary(_) => {
                    debug!("signaling: ignoring binary message");
                    continue;
                }
            }
        }
    }
}

/// The window gets the full text of the library, the log only the kind of the error.
fn failed(step: &str, e: WsError) -> AppError {
    warn!("signaling: {step}: {}", kind(&e));
    AppError::WebSocket(format!("{step}: {e}"))
}

/// The window gets the server's own words, the log one of these.
fn refused(by: &str, msg: SignalMessage) -> AppError {
    let why = match msg.code.as_deref() {
        Some("CODE_IN_USE") => "the code is in use",
        Some("NO_CAPACITY") => "the server is full",
        Some("PEER_LEFT" | "NO_PEER") => "the other side is not there",
        _ => "another reason",
    };
    warn!("signaling: refused by the server: {why}");
    let said = msg.message.unwrap_or_else(|| "unknown error".into());
    AppError::WebSocket(format!("{by} error: {said}"))
}

/// Get the local network IP by connecting a UDP socket to a public address.
/// This doesn't send any data — it just lets the OS pick the right interface.
fn get_local_ip() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let addr = socket.local_addr().ok()?;
    Some(addr.ip().to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use tokio::net::TcpListener;

    use super::*;

    /// Two clients joined by a server that passes on what they say, except that
    /// the sender's payload becomes `payload`, if one is given.
    async fn joined(payload: Option<Value>) -> (SignalingClient, SignalingClient) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let accept = || async {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap()
        };
        let (mut sender, mut to_sender) = tokio::join!(
            async { SignalingClient::open(&url, "/ws").await.unwrap() },
            accept()
        );
        let (mut receiver, mut to_receiver) = tokio::join!(
            async { SignalingClient::open(&url, "/ws/7").await.unwrap() },
            accept()
        );
        sender.role = Some(Role::Sender);
        receiver.role = Some(Role::Receiver);
        tokio::spawn(async move {
            let said = to_sender.next().await.unwrap().unwrap();
            let mut json: Value = serde_json::from_str(said.to_text().unwrap()).unwrap();
            if let Some(payload) = payload {
                json["payload"] = payload;
            }
            let changed = Message::Text(json.to_string().into());
            to_receiver.send(changed).await.unwrap();
            let answer = to_receiver.next().await.unwrap().unwrap();
            to_sender.send(answer).await.unwrap();
        });
        (sender, receiver)
    }

    /// The server has told the other side, but not yet this one, that both are there. The first
    /// message of one that left again is not kept.
    #[tokio::test]
    async fn a_first_message_before_the_word_that_the_peer_joined_is_kept() {
        let first = |text| json!({"type": "spake2", "message": BASE64_STANDARD.encode(text)});
        let joined = || json!({"type": "peer_joined", "peer_info": {"public_ip": ""}});
        let left = || json!({"type": "peer_disconnected"});
        for said in [
            vec![first("right"), joined()],
            vec![first("wrong"), left(), joined(), first("right")],
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let server = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                for text in said {
                    ws.send(Message::Text(text.to_string().into()))
                        .await
                        .unwrap();
                }
                ws
            };
            let client = async {
                let mut client = SignalingClient::open(&url, "/ws/7").await.unwrap();
                client.wait_for_peer().await.unwrap();
                client.exchange_spake2(b"ours").await.unwrap()
            };
            let both = async { tokio::join!(client, server) };
            let done = tokio::time::timeout(std::time::Duration::from_secs(20), both).await;
            let (theirs, _ws) = done.expect("the first message was thrown away");
            assert_eq!(theirs, b"right");
        }
    }

    #[tokio::test]
    async fn a_side_that_leaves_before_the_confirmation_is_not_waited_for() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let left = json!({"type": "peer_disconnected"}).to_string();
            ws.send(Message::Text(left.into())).await.unwrap();
            ws
        };
        let (client, _ws) = tokio::join!(SignalingClient::open(&url, "/ws/7"), server);
        let mut client = client.unwrap();
        client.role = Some(Role::Receiver);
        let limit = std::time::Duration::from_secs(5);
        let confirmed = client.confirm(&[1; 32], &[5; 32], None);
        let confirmed = tokio::time::timeout(limit, confirmed).await;
        let error = confirmed.expect("it waited").unwrap_err().to_string();
        assert!(error.contains("the other side left"), "{error}");
    }

    /// Whatever becomes of an address, the fingerprints are confirmed as always.
    #[tokio::test]
    async fn an_address_does_not_change_the_confirmation() {
        let ours: Option<SocketAddrV4> = Some("203.0.113.9:40001".parse().unwrap());
        let theirs = Some("198.51.100.7:50002".parse().unwrap());
        let broken = [
            json!(null),
            json!("a text"),
            json!({ "outside_address": 7 }),
            json!({ "outside_address": "bm90IGFuIGFkZHJlc3M=" }),
            json!({ "outside_address": "x".repeat(1_000_000) }),
            // Deeper than the library reads.
            (0..1_000).fold(json!(7), |inner, _| json!([inner])),
        ];
        let mut cases = vec![(ours, None, ours), (None, None, None)];
        cases.extend(broken.map(|payload| (ours, Some(payload), None)));
        for (sent, payload, arrives) in cases {
            let (mut sender, mut receiver) = joined(payload).await;
            let key = [5; 32];
            let (at_sender, at_receiver) = tokio::join!(
                sender.confirm(&[1; 32], &key, sent),
                receiver.confirm(&[2; 32], &key, theirs),
            );
            assert_eq!(at_sender.unwrap(), ([2; 32], theirs));
            assert_eq!(at_receiver.unwrap(), ([1; 32], arrives));
        }
    }
}
