// Sender pipeline — orchestrates the full send flow.

use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::crypto::aes_gcm::ChunkEncryptor;
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::secure::{accept_wait, verify_wait, SecureChannel};
use crate::network::transport::Transport;
use crate::protocol::chunker::FileChunker;
use crate::protocol::messages::{short_reason, FileInfo, PeerMessage};
use crate::protocol::version::CURRENT_PROTOCOL_VERSION;
use crate::transfer::progress::{ProgressEvent, ProgressTracker};

/// Run the sender pipeline over an established transport (QUIC or relay).
/// `encryption_key` is the raw SPAKE2 output; directional keys are derived here.
///
/// `files` — absolute paths to each file on disk (one per FileInfo entry).
/// `file_infos` — metadata including name, size, and optional relative_path for folders.
pub async fn run_send(
    session_id: String,
    files: Vec<PathBuf>,
    file_infos: Vec<FileInfo>,
    transport: &mut Transport,
    encryption_key: [u8; 32],
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    cancel: tokio_util::sync::CancellationToken,
) -> AppResult<()> {
    info!("sender: starting transfer ({} files)", files.len());
    // Every peer frame from here on is sealed under the sender->receiver key and
    // opened under the receiver->sender key (protocol 3.0.0).
    let (mut channel, keys) = SecureChannel::from_shared(transport, &encryption_key, Role::Sender)?;
    let result = send_session(
        &mut channel,
        &keys,
        session_id,
        files,
        file_infos,
        progress_tx,
        cancel,
    )
    .await;
    match result {
        // The receiver says why before it closes. That may be waiting unread.
        Err(AppError::ConnectionLost) => Err(last_word(&mut channel).await),
        other => other,
    }
}

/// The receiver's reason for stopping, if one arrived before the loss.
async fn last_word(channel: &mut SecureChannel<'_>) -> AppError {
    let reason = async {
        loop {
            match channel.recv().await {
                Ok(PeerMessage::Cancel { reason }) => break peer_cancelled(&reason),
                Ok(_) => {}
                Err(_) => break AppError::ConnectionLost,
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(2), reason)
        .await
        .unwrap_or(AppError::ConnectionLost)
}

fn peer_cancelled(reason: &str) -> AppError {
    AppError::Transfer(format!("peer cancelled: {}", short_reason(reason)))
}

async fn send_session(
    channel: &mut SecureChannel<'_>,
    keys: &SessionKeys,
    session_id: String,
    files: Vec<PathBuf>,
    file_infos: Vec<FileInfo>,
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    cancel: tokio_util::sync::CancellationToken,
) -> AppResult<()> {
    if files.len() > 4096 || files.len() > u16::MAX as usize + 1 || files.len() != file_infos.len()
    {
        return Err(AppError::Transfer("invalid file count".into()));
    }
    let metadata_bytes: usize = file_infos
        .iter()
        .map(|f| f.name.len() + f.relative_path.as_ref().map_or(0, String::len))
        .sum();
    if metadata_bytes > 1024 * 1024 {
        return Err(AppError::Transfer(
            "file offer metadata exceeds limit".into(),
        ));
    }
    progress_tx
        .send(ProgressEvent::StateChanged {
            session_id: session_id.clone(),
            state: "transferring".into(),
        })
        .ok();

    let total_bytes: u64 = file_infos.iter().map(|f| f.size).sum();

    // Send file offer
    channel
        .send(&PeerMessage::FileOffer {
            protocol_version: Some(CURRENT_PROTOCOL_VERSION.to_string()),
            files: file_infos.clone(),
        })
        .await?;

    // Wait for accept/decline: a person decides, so this wait is long.
    let response = channel.recv_within(accept_wait()).await;
    let response = response.map_err(|e| match e {
        AppError::IdleTimeout(_) => AppError::NoAnswer,
        e => e,
    })?;
    match response {
        PeerMessage::FileAccept => {
            info!("sender: peer accepted transfer");
        }
        PeerMessage::FileDecline => {
            warn!("sender: peer declined transfer");
            return Err(AppError::PeerRejected);
        }
        PeerMessage::Cancel { reason } => return Err(peer_cancelled(&reason)),
        _ => {
            return Err(AppError::Transfer("unexpected message from peer".into()));
        }
    }

    let mut tracker = ProgressTracker::new(total_bytes);

    // Transfer each file
    for (file_index, path) in files.iter().enumerate() {
        let wire_index = u16::try_from(file_index)
            .map_err(|_| AppError::Transfer("too many files in transfer".into()))?;
        let encryptor = ChunkEncryptor::new(&keys.chunk, file_index as u32)?;
        let mut chunker = FileChunker::new(path, encryptor).await?;
        let file_name = &file_infos[file_index].name;

        info!("sender: sending file '{file_name}'");

        // Send chunks
        while let Some((data, nonce, chunk_index)) = chunker.next_chunk().await? {
            if cancel.is_cancelled() {
                channel
                    .send(&PeerMessage::Cancel {
                        reason: "cancelled by sender".into(),
                    })
                    .await
                    .ok();
                return Err(AppError::Cancelled);
            }

            let chunk_len = data.len().saturating_sub(16) as u64;
            channel
                .send(&PeerMessage::FileChunk {
                    file_index: wire_index,
                    chunk_index,
                    data,
                    nonce,
                })
                .await?;

            tracker.update(chunk_len);
            progress_tx
                .send(ProgressEvent::TransferProgress {
                    session_id: session_id.clone(),
                    bytes_transferred: tracker.bytes_transferred(),
                    bytes_total: tracker.bytes_total(),
                    speed_bps: tracker.speed_bps(),
                    eta_seconds: tracker.eta_seconds(),
                    current_file: file_name.clone(),
                    percent: tracker.percent().min(100.0),
                })
                .ok();
        }

        // Send file complete with checksum
        let checksum = chunker.finalize();
        channel
            .send(&PeerMessage::FileComplete {
                file_index: wire_index,
                sha256: checksum,
            })
            .await?;

        // Wait for verification
        let size = file_infos[file_index].size;
        let verify = channel.recv_within(verify_wait(size)).await?;
        match verify {
            PeerMessage::FileVerified {
                file_index: ack_index,
            } if ack_index == wire_index => {
                info!("sender: file '{file_name}' verified by receiver");
                progress_tx
                    .send(ProgressEvent::FileCompleted {
                        session_id: session_id.clone(),
                        name: file_name.clone(),
                    })
                    .ok();
            }
            PeerMessage::Cancel { reason } => {
                return Err(peer_cancelled(&reason));
            }
            PeerMessage::FileVerified {
                file_index: ack_index,
            } => {
                return Err(AppError::Transfer(format!(
                    "receiver acknowledged file {ack_index}, expected {wire_index}"
                )));
            }
            _ => {
                return Err(AppError::Transfer("expected FileVerified message".into()));
            }
        }
    }

    // The receiver has confirmed that it verified and saved every file, so the
    // transfer is done whatever happens now.
    info!("sender: transfer complete");
    progress_tx
        .send(ProgressEvent::TransferComplete {
            session_id,
            duration_seconds: tracker.elapsed_seconds(),
            average_speed: tracker.average_speed(),
            total_bytes,
            file_count: files.len() as u32,
        })
        .ok();

    // Say goodbye and let the receiver close first: closing too early could cut
    // the goodbye off on a slow link.
    if channel.send(&PeerMessage::TransferComplete).await.is_ok() {
        channel.recv().await.ok();
    }
    channel.finish_send().await.ok();
    Ok(())
}
