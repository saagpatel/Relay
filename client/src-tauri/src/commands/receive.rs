use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::{mpsc, oneshot};
use tracing::{error, info, warn};

use crate::crypto::spake::KeyExchange;
use crate::network::homes::{in_another_home, OwnEnd};
use crate::network::lock::{KeyLock, KxPolicy};
use crate::network::quic::QuicEndpoint;
use crate::network::relay::RelayStream;
use crate::network::secure::{source_wait, within, within_idle_limit};
use crate::network::signaling::{PeerInfo, SignalingClient};
use crate::network::transport::{Route, Transport};
use crate::transfer::code::TransferCode;
use crate::transfer::progress::ProgressEvent;
use crate::transfer::receiver;
use crate::transfer::session::{TransferRole, TransferSession};

use super::connect_homes::get_connect_homes;
use super::lock_rule::get_require_post_quantum;
use super::transfer::{announce_connection, AcceptChannelStore, SessionStore};

const DEFAULT_SIGNAL_URL: &str = "ws://localhost:8080";

/// Timeout for the receiver trying to connect to sender via QUIC.
const RECEIVER_QUIC_TIMEOUT: Duration = Duration::from_secs(5);

/// Start receiving: parse code, connect to signaling server, discover sender, transfer.
#[tauri::command]
pub async fn start_receive<R: Runtime>(
    app: AppHandle<R>,
    code: String,
    save_dir: String,
    signal_server_url: Option<String>,
) -> Result<String, String> {
    // Read once: this transfer keeps the rule it starts with.
    let require_post_quantum = get_require_post_quantum(app.clone()).await;
    let _parsed_code = TransferCode::parse(&code).map_err(|e| e.to_string())?;
    let server_url = signal_server_url.unwrap_or_else(|| DEFAULT_SIGNAL_URL.into());
    let policy = KxPolicy::require_post_quantum(require_post_quantum);
    let own_end = OwnEnd::open(get_connect_homes(app.clone()).await, &server_url, policy)
        .await
        .map_err(|e| e.to_string())?;
    let save_path = PathBuf::from(&save_dir);

    if !save_path.is_dir() {
        tokio::fs::create_dir_all(&save_path)
            .await
            .map_err(|e| format!("Cannot create save directory: {e}"))?;
    }

    info!("receive: starting");

    let session = TransferSession::new(
        TransferRole::Receiver,
        TransferCode::parse(&code).map_err(|e| e.to_string())?,
    );
    let session_id = session.id.clone();
    let cancel_token = session.cancel_token.clone();

    // Store session
    let store = app.state::<SessionStore>().inner().clone();
    store
        .lock()
        .await
        .insert(session_id.clone(), Arc::new(session));

    // Create accept/decline channel
    let (accept_tx, accept_rx) = oneshot::channel::<bool>();
    let accept_store = app.state::<AcceptChannelStore>().inner().clone();
    accept_store
        .lock()
        .await
        .insert(session_id.clone(), accept_tx);

    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let app_handle = app.clone();

    // Forward progress events
    tokio::spawn(async move {
        while let Some(event) = progress_rx.recv().await {
            if app_handle.emit("transfer:progress", &event).is_err() {
                error!("failed to emit a progress event");
            }
        }
    });

    let code_clone = code.clone();
    let receive_session_id = session_id.clone();
    let cleanup_id = session_id.clone();
    let cleanup_sessions = store.clone();
    let cleanup_accepts = accept_store.clone();

    // Run receive pipeline
    let app_handle2 = app.clone();
    tokio::spawn(async move {
        let _cleanup_guard = crate::commands::transfer::SessionCleanupGuard::new(
            cleanup_sessions,
            Some(cleanup_accepts),
            cleanup_id.clone(),
        );
        let cancel_wait = cancel_token.clone();
        let transfer = run_receive_with_signaling(
            receive_session_id,
            save_path,
            &code_clone,
            &server_url,
            progress_tx.clone(),
            accept_rx,
            cancel_token,
            own_end,
        );
        let result = crate::commands::transfer::until_cancelled(cancel_wait, transfer).await;

        match result {
            Ok(()) => {
                info!("receive pipeline completed successfully");
            }
            Err(e) => {
                error!("receive pipeline failed: {}", e.kind());
                app_handle2
                    .emit(
                        "transfer:progress",
                        &ProgressEvent::Error {
                            session_id: cleanup_id.clone(),
                            message: e.to_string(),
                        },
                    )
                    .ok();
            }
        }
    });

    Ok(session_id)
}

/// Full receive flow with signaling server, SPAKE2 key exchange,
/// and fallback to relay if QUIC connection fails.
///
/// Public so integration tests can run the real flow; the app calls it only
/// through `start_receive`.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn run_receive_with_signaling(
    session_id: String,
    save_dir: PathBuf,
    code: &str,
    server_url: &str,
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    accept_rx: oneshot::Receiver<bool>,
    cancel: tokio_util::sync::CancellationToken,
    own_end: impl Into<OwnEnd>,
) -> Result<(), crate::error::AppError> {
    run_receive_with_route(
        session_id,
        save_dir,
        code,
        server_url,
        progress_tx,
        accept_rx,
        cancel,
        own_end,
        Route::Auto,
    )
    .await
}

/// `run_receive_with_signaling` with an explicit route; `Route::RelayOnly`
/// asks for the relay without trying a direct connection.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn run_receive_with_route(
    session_id: String,
    save_dir: PathBuf,
    code: &str,
    server_url: &str,
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    accept_rx: oneshot::Receiver<bool>,
    cancel: tokio_util::sync::CancellationToken,
    own_end: impl Into<OwnEnd>,
    route: Route,
) -> Result<(), crate::error::AppError> {
    progress_tx
        .send(ProgressEvent::StateChanged {
            session_id: session_id.clone(),
            state: "connecting".into(),
        })
        .ok();

    // 1. Connect to signaling server
    let mut signaling = SignalingClient::connect(server_url, code).await?;

    // 2. Register as receiver
    signaling.register("receiver", None).await?;

    // 3. Wait for sender to join
    let peer_info = tokio::select! {
        peer = signaling.wait_for_peer() => peer?,
        // Nobody to tell. Leave at once, so that the code is free again.
        _ = cancel.cancelled() => return Err(crate::error::AppError::Cancelled),
    };
    info!("receive: sender discovered via signaling");

    // 4. SPAKE2 key exchange. Both programs are there now, so from here on a
    // silent network ends the attempt.
    let key_exchange = KeyExchange::new(code);
    let outbound = key_exchange.outbound_message().to_vec();
    let (peer_spake2, endpoint) = tokio::join!(
        within_idle_limit(signaling.exchange_spake2(&outbound)),
        own_end.into().into_endpoint()
    );
    let (peer_spake2, (quic, our_address)) = (peer_spake2?, endpoint?);
    let encryption_key = key_exchange.finish(&peer_spake2)?;
    info!("receive: SPAKE2 key exchange complete");

    // 5. Exchange cert fingerprints, and the outside addresses if this side has
    // one to tell. The sender's certificate fingerprint, authenticated by key confirmation;
    // the QUIC connection below accepts only that certificate.
    if cancel.is_cancelled() {
        // The other side is told no address any more.
        return Err(crate::error::AppError::Cancelled);
    }
    let (peer_fingerprint, their_address) = within_idle_limit(signaling.confirm(
        &quic.cert_fingerprint(),
        &encryption_key,
        our_address,
    ))
    .await?;
    info!("receive: cert fingerprint exchange complete");

    // 6. Try QUIC connection to sender, fall back to relay on timeout/failure.
    let (peer_addr, outside) = match route {
        Route::Auto => (
            resolve_peer_addr(&peer_info).ok(),
            in_another_home(their_address, our_address),
        ),
        Route::RelayOnly => (None, None),
    };

    let mut transport = match peer_addr.or(outside) {
        Some(_) => {
            info!(
                "receive: attempting QUIC connect (timeout {}s, also to another home: {})",
                RECEIVER_QUIC_TIMEOUT.as_secs(),
                outside.is_some()
            );
            match tokio::time::timeout(
                RECEIVER_QUIC_TIMEOUT,
                connect_to_either(&quic, peer_addr, outside, peer_fingerprint),
            )
            .await
            {
                Ok(Ok((conn, lock))) => {
                    info!("receive: direct QUIC connection established");
                    signaling.disconnect().await.ok();

                    announce_connection(&progress_tx, &session_id, "receive", false, lock);

                    let (send, recv) = within(source_wait(), async {
                        conn.accept_bi().await.map_err(|e| {
                            crate::error::AppError::Network(format!("failed to accept stream: {e}"))
                        })
                    })
                    .await?;
                    Transport::Direct { send, recv }
                }
                Ok(Err(_)) => {
                    if quic.requires_post_quantum() {
                        warn!("receive: QUIC connect failed; post-quantum lock required, no relay");
                        signaling.disconnect().await.ok();
                        return Err(crate::error::AppError::PostQuantumRequired);
                    }
                    warn!("receive: QUIC connect failed, falling back to relay");
                    activate_relay(signaling, &progress_tx, &session_id).await?
                }
                Err(_) => {
                    if quic.requires_post_quantum() {
                        warn!(
                            "receive: QUIC connect timed out; post-quantum lock required, no relay"
                        );
                        signaling.disconnect().await.ok();
                        return Err(crate::error::AppError::PostQuantumRequired);
                    }
                    warn!("receive: QUIC connect timed out, falling back to relay");
                    activate_relay(signaling, &progress_tx, &session_id).await?
                }
            }
        }
        None => {
            if quic.requires_post_quantum() {
                warn!("receive: no usable peer address; post-quantum lock required, no relay");
                signaling.disconnect().await.ok();
                return Err(crate::error::AppError::PostQuantumRequired);
            }
            warn!("receive: no usable peer address, going direct to relay");
            activate_relay(signaling, &progress_tx, &session_id).await?
        }
    };

    // 7. Run transfer over the established transport
    receiver::run_receive(
        session_id,
        save_dir,
        &mut transport,
        encryption_key,
        progress_tx,
        accept_rx,
        cancel,
    )
    .await
}

/// The first connection with the sender that comes about. The address that the server passes on is
/// tried as without an outside one, and a moment earlier: the outside one can be wrong, and nothing
/// may end worse because of it. The sender takes one connection only.
async fn connect_to_either(
    quic: &QuicEndpoint,
    passed_on: Option<SocketAddr>,
    outside: Option<SocketAddr>,
    pin: [u8; 32],
) -> Result<(quinn::Connection, KeyLock), crate::error::AppError> {
    let attempt = |address: Option<SocketAddr>, wait: Duration| async move {
        // Without an address there is nothing to wait for.
        let address = address.ok_or(crate::error::AppError::ConnectionTimeout)?;
        tokio::time::sleep(wait).await;
        quic.connect_with_lock(address, pin).await
    };
    tokio::select! {
        Ok(connected) = attempt(passed_on, Duration::ZERO) => Ok(connected),
        Ok(connected) = attempt(outside, Duration::from_millis(300)) => Ok(connected),
        else => Err(crate::error::AppError::ConnectionTimeout),
    }
}

/// Request relay mode from the signaling server, then convert the WebSocket
/// into a relay transport.
async fn activate_relay(
    mut signaling: SignalingClient,
    progress_tx: &mpsc::UnboundedSender<ProgressEvent>,
    session_id: &str,
) -> Result<Transport, crate::error::AppError> {
    signaling.request_relay().await?;

    announce_connection(progress_tx, session_id, "receive", true, KeyLock::Classical);

    let ws = signaling.into_ws();
    Ok(Transport::Relayed {
        ws: Box::new(RelayStream::new(ws)),
    })
}

/// Determine the best address to connect to the sender.
/// Prefer local IP (LAN), fall back to public IP.
fn resolve_peer_addr(peer_info: &PeerInfo) -> Result<SocketAddr, crate::error::AppError> {
    use crate::error::AppError;

    // Try local address first (same LAN)
    if !peer_info.local_ip.is_empty() && peer_info.local_port > 0 {
        if let Ok(addr) = format!("{}:{}", peer_info.local_ip, peer_info.local_port).parse() {
            return Ok(addr);
        }
    }

    // Fall back to public address
    if !peer_info.public_ip.is_empty() && peer_info.public_port > 0 {
        if let Ok(addr) = format!("{}:{}", peer_info.public_ip, peer_info.public_port).parse() {
            return Ok(addr);
        }
    }

    Err(AppError::Network("no usable address for sender".into()))
}

/// Accept or decline an incoming file offer.
#[tauri::command]
pub async fn accept_transfer(
    app: AppHandle,
    session_id: String,
    accept: bool,
) -> Result<(), String> {
    let accept_store = app.state::<AcceptChannelStore>().inner().clone();
    let mut channels = accept_store.lock().await;

    if let Some(tx) = channels.remove(&session_id) {
        tx.send(accept).map_err(|_| "channel closed".to_string())
    } else {
        Err(format!("no pending accept for session {session_id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The relay is asked at once then, not after a wait for an address that nobody has.
    #[tokio::test]
    async fn without_an_outside_address_a_failure_ends_the_attempt_at_once() {
        let quic = QuicEndpoint::new(0).await.unwrap();
        // The socket does IPv4 only.
        let useless = Some("[2001:db8::1]:50000".parse().unwrap());
        let started = std::time::Instant::now();
        let connected = connect_to_either(&quic, useless, None, [0; 32]).await;
        assert!(connected.is_err());
        assert!(started.elapsed() < Duration::from_millis(250));
    }
}
