use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use crate::crypto::spake::KeyExchange;
use crate::network::homes::{in_another_home, OwnEnd};
use crate::network::lock::{KeyLock, KxPolicy};
use crate::network::relay::RelayStream;
use crate::network::secure::within_idle_limit;
use crate::network::signaling::{RelaySignal, SignalingClient};
use crate::network::transport::{Route, Transport};
use crate::protocol::messages::FileInfo;
use crate::transfer::code::TransferCode;
use crate::transfer::progress::ProgressEvent;
use crate::transfer::sender;
use crate::transfer::session::{TransferRole, TransferSession};

use super::connect_homes::get_connect_homes;
use super::lock_rule::get_require_post_quantum;
use super::transfer::{announce_connection, SessionStore};

const DEFAULT_SIGNAL_URL: &str = "ws://localhost:8080";

/// Timeout for the sender waiting for a QUIC connection from the receiver.
const SENDER_QUIC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Hidden files/directories to skip during folder expansion.
const HIDDEN_ENTRIES: &[&str] = &[".DS_Store", ".git", "Thumbs.db", ".gitignore", "__MACOSX"];

#[derive(serde::Serialize)]
pub struct SendStarted {
    pub code: String,
    pub session_id: String,
    pub port: u16,
}

/// Start a send operation: generate code, connect to signaling, exchange keys, transfer.
#[tauri::command]
pub async fn start_send<R: Runtime>(
    app: AppHandle<R>,
    file_paths: Vec<String>,
    signal_server_url: Option<String>,
) -> Result<SendStarted, String> {
    // Read once: this transfer keeps the rule it starts with.
    let require_post_quantum = get_require_post_quantum(app.clone()).await;
    let input_paths: Vec<PathBuf> = file_paths.into_iter().map(PathBuf::from).collect();

    // Validate paths exist
    for f in &input_paths {
        if !f.exists() {
            return Err(format!("Path not found: {}", f.display()));
        }
    }

    // Set up our end (OS-assigned port)
    let server_url = signal_server_url.unwrap_or_else(|| DEFAULT_SIGNAL_URL.into());
    let policy = KxPolicy::require_post_quantum(require_post_quantum);
    let own_end = OwnEnd::open(get_connect_homes(app.clone()).await, &server_url, policy)
        .await
        .map_err(|e| e.to_string())?;
    let local_addr = own_end.local_addr().map_err(|e| e.to_string())?;
    let port = local_addr.port();

    // Ask the signaling server for a nameplate, then pick the password words
    // locally. The server only ever learns the nameplate.
    let mut signaling = SignalingClient::allocate(&server_url)
        .await
        .map_err(|e| e.to_string())?;
    signaling
        .register("sender", Some(local_addr))
        .await
        .map_err(|e| e.to_string())?;
    let nameplate = signaling
        .wait_for_allocation()
        .await
        .map_err(|e| e.to_string())?;
    let code = TransferCode::generate(nameplate);
    let code_str = code.to_code_string();
    // The full code is the SPAKE2 password: never write it to logs.
    info!("send: allocated nameplate {nameplate}");

    let session = TransferSession::new(TransferRole::Sender, code);
    let session_id = session.id.clone();
    let cancel_token = session.cancel_token.clone();

    let store = app.state::<SessionStore>().inner().clone();
    store
        .lock()
        .await
        .insert(session_id.clone(), Arc::new(session));

    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let app_handle = app.clone();

    // Forward progress events to frontend
    tokio::spawn(async move {
        while let Some(event) = progress_rx.recv().await {
            if app_handle.emit("transfer:progress", &event).is_err() {
                error!("failed to emit a progress event");
            }
        }
    });

    let code_clone = code_str.clone();

    // Run the send pipeline in background
    let app_handle2 = app.clone();
    let cleanup_id = session_id.clone();
    tokio::spawn(async move {
        let _cleanup_guard =
            crate::commands::transfer::SessionCleanupGuard::new(store, None, cleanup_id.clone());
        let cancel_wait = cancel_token.clone();
        let transfer = run_send_with_signaling(
            input_paths,
            own_end,
            &code_clone,
            signaling,
            (cleanup_id.clone(), progress_tx.clone()),
            cancel_token,
        );
        let result = crate::commands::transfer::until_cancelled(cancel_wait, transfer).await;

        match result {
            Ok(()) => {
                info!("send pipeline completed successfully");
            }
            Err(e) => {
                error!("send pipeline failed: {}", e.kind());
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

    Ok(SendStarted {
        code: code_str,
        session_id,
        port,
    })
}

/// What happened during the QUIC/relay race.
enum RaceOutcome {
    /// Direct QUIC connection succeeded, secured with this key exchange.
    QuicConnected(quinn::Connection, KeyLock),
    /// QUIC failed or peer requested relay — need to fall back.
    FallbackToRelay,
}

/// Full send flow with signaling server for peer discovery, SPAKE2 key exchange,
/// and fallback to relay if QUIC fails.
///
/// Public so integration tests can run the real flow; the app calls it only
/// through `start_send`.
#[doc(hidden)]
pub async fn run_send_with_signaling(
    input_paths: Vec<PathBuf>,
    own_end: impl Into<OwnEnd>,
    code: &str,
    signaling: SignalingClient,
    progress: (String, mpsc::UnboundedSender<ProgressEvent>),
    cancel: tokio_util::sync::CancellationToken,
) -> Result<(), crate::error::AppError> {
    run_send_with_route(
        input_paths,
        own_end,
        code,
        signaling,
        progress,
        cancel,
        Route::Auto,
    )
    .await
}

/// `run_send_with_signaling` with an explicit route; `Route::RelayOnly`
/// goes to the relay without waiting for a direct connection.
#[doc(hidden)]
pub async fn run_send_with_route(
    input_paths: Vec<PathBuf>,
    own_end: impl Into<OwnEnd>,
    code: &str,
    mut signaling: SignalingClient,
    progress: (String, mpsc::UnboundedSender<ProgressEvent>),
    cancel: tokio_util::sync::CancellationToken,
    route: Route,
) -> Result<(), crate::error::AppError> {
    let (session_id, progress_tx) = progress;
    progress_tx
        .send(ProgressEvent::StateChanged {
            session_id: session_id.clone(),
            state: "waiting".into(),
        })
        .ok();

    // 1-2. Already connected and registered by start_send (nameplate allocated).

    // 3. Wait for receiver to join
    let peer_info = tokio::select! {
        peer = signaling.wait_for_peer() => peer?,
        // Nobody to tell. Leave at once, so that the code is free again.
        _ = cancel.cancelled() => return Err(crate::error::AppError::Cancelled),
    };
    info!("send: peer discovered via signaling server");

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
    info!("send: SPAKE2 key exchange complete");

    // 5. Exchange cert fingerprints (encrypted with SPAKE2 key), and the outside
    // addresses if this side has one to tell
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
    // Only the receiver whose certificate we just confirmed may connect.
    quic.pin_peer(peer_fingerprint)?;
    info!("send: cert fingerprint exchange complete");

    // 6. Race: wait for QUIC connection from receiver OR a relay request.
    info!(
        "send: waiting for QUIC connection (timeout {}s) or relay request",
        SENDER_QUIC_TIMEOUT.as_secs()
    );

    let direct_wait = match route {
        Route::Auto => SENDER_QUIC_TIMEOUT,
        Route::RelayOnly => std::time::Duration::ZERO,
    };
    let mut accept = Box::pin(tokio::time::timeout(direct_wait, async {
        match in_another_home(their_address, our_address) {
            Some(peer) => {
                info!("send: the receiver may be in another home");
                let seen = peer_info.public_ip.parse().ok();
                quic.accept_peer_behind_router(peer, seen).await
            }
            None => quic.accept_peer_with_lock().await,
        }
    }));
    // Once the signaling connection ends (the receiver disconnects as soon as
    // its direct connection is up) only the QUIC accept can still decide the
    // race; a departure is not a request for the relay.
    let mut signaling_open = true;
    let race_outcome: RaceOutcome = loop {
        tokio::select! {
            result = &mut accept => {
                let direct = match result {
                    Ok(Ok(connected)) => Some(connected),
                    Ok(Err(e)) => {
                        warn!("send: QUIC accept failed: {}", e.kind());
                        None
                    }
                    Err(_) => {
                        warn!("send: QUIC accept timed out");
                        None
                    }
                };
                if let Some((conn, lock)) = direct {
                    info!("send: direct QUIC connection established");
                    break RaceOutcome::QuicConnected(conn, lock);
                }
                if signaling_open {
                    info!("send: falling back to relay");
                    break RaceOutcome::FallbackToRelay;
                }
                // The receiver left and no direct connection came: there is
                // nobody to relay to.
                signaling.disconnect().await.ok();
                return Err(if quic.requires_post_quantum() {
                    crate::error::AppError::PostQuantumRequired
                } else {
                    crate::error::AppError::Network(
                        "signaling ended before a direct connection was made (the other side left, or the signaling server dropped)".into(),
                    )
                });
            }

            signal = signaling.watch_for_relay_request(), if signaling_open => {
                match signal {
                    Ok(RelaySignal::Requested) => {
                        info!("send: peer requested relay");
                        break RaceOutcome::FallbackToRelay;
                    }
                    Ok(RelaySignal::Other) => {}
                    Ok(RelaySignal::PeerLeft) | Err(_) => {
                        info!("send: signaling ended; waiting for the direct connection");
                        signaling_open = false;
                    }
                }
            }

            _ = cancel.cancelled() => {
                signaling.disconnect().await.ok();
                return Err(crate::error::AppError::Cancelled);
            }
        }
    };

    // Nothing more goes to the receiver's outside address.
    drop(accept);

    // "Require post-quantum lock" means no older lock and no relay: refuse
    // before anything is sent.
    if quic.requires_post_quantum() && matches!(race_outcome, RaceOutcome::FallbackToRelay) {
        warn!(
            "send: post-quantum lock required; refusing the older lock and the relay (someone without the new lock tried: {})",
            quic.refused_older_lock()
        );
        signaling.disconnect().await.ok();
        return Err(crate::error::AppError::PostQuantumRequired);
    }

    // 7. Build transport based on race outcome.
    let mut transport = match race_outcome {
        RaceOutcome::QuicConnected(conn, lock) => {
            // Direct connection — disconnect signaling, we don't need it anymore.
            signaling.disconnect().await.ok();

            announce_connection(&progress_tx, &session_id, "send", false, lock);

            let (send, recv) = conn.open_bi().await.map_err(|e| {
                crate::error::AppError::Network(format!("failed to open stream: {e}"))
            })?;
            Transport::Direct { send, recv }
        }
        RaceOutcome::FallbackToRelay => {
            // Request relay, then hand off the WebSocket for data transfer.
            signaling.request_relay().await?;

            announce_connection(&progress_tx, &session_id, "send", true, KeyLock::Classical);

            let ws = signaling.into_ws();
            Transport::Relayed {
                ws: Box::new(RelayStream::new(ws)),
            }
        }
    };

    // Expand directories into individual files
    let (files, file_infos) = expand_paths(&input_paths).await?;

    // 8. Run transfer over the established transport
    sender::run_send(
        session_id,
        files,
        file_infos,
        &mut transport,
        encryption_key,
        progress_tx,
        cancel,
    )
    .await
}

/// Expand input paths: directories become their recursive file listing,
/// plain files pass through as-is.
async fn expand_paths(
    input_paths: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<FileInfo>), crate::error::AppError> {
    let mut files = Vec::new();
    let mut infos = Vec::new();

    for path in input_paths {
        let meta = tokio::fs::metadata(path).await?;
        if meta.is_dir() {
            let dir_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "folder".into());

            let expanded = expand_directory(path, &dir_name).await?;
            for (file_path, relative_path) in expanded {
                let file_meta = tokio::fs::metadata(&file_path).await?;
                let name = file_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".into());

                infos.push(FileInfo {
                    name,
                    size: file_meta.len(),
                    relative_path: Some(relative_path),
                });
                files.push(file_path);
            }
        } else {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".into());
            infos.push(FileInfo {
                name,
                size: meta.len(),
                relative_path: None,
            });
            files.push(path.clone());
        }
    }

    Ok((files, infos))
}

/// Recursively walk a directory, returning (absolute_path, relative_path) pairs.
/// Skips hidden files and common junk files.
pub async fn expand_directory(
    dir: &std::path::Path,
    prefix: &str,
) -> Result<Vec<(PathBuf, String)>, crate::error::AppError> {
    let mut result = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), prefix.to_string())];

    while let Some((current_dir, current_prefix)) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&current_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().to_string();

            // Skip hidden files and known junk
            if name.starts_with('.') || HIDDEN_ENTRIES.contains(&name.as_str()) {
                continue;
            }

            let path = entry.path();
            let relative = format!("{current_prefix}/{name}");

            let file_type = entry.file_type().await?;
            if file_type.is_dir() {
                stack.push((path, relative));
            } else if file_type.is_file() {
                result.push((path, relative));
            }
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_expand_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        // Create nested structure
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("readme.txt"), "hello").unwrap();
        std::fs::write(root.join("docs/guide.md"), "guide").unwrap();
        std::fs::write(root.join(".DS_Store"), "junk").unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "git config").unwrap();

        let result = expand_directory(root, "test-folder").await.unwrap();

        // Should have readme.txt and docs/guide.md, NOT .DS_Store or .git/*
        assert_eq!(result.len(), 2);

        let rel_paths: Vec<&str> = result.iter().map(|(_, r)| r.as_str()).collect();
        assert!(rel_paths.contains(&"test-folder/readme.txt"));
        assert!(rel_paths.contains(&"test-folder/docs/guide.md"));
    }
}
