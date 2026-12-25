// Sender pipeline — orchestrates the full send flow.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{mpsc, Semaphore};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::crypto::aes_gcm::ChunkEncryptor;
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::secure::{
    idle_limit, verify_wait, SecureChannel, SecureRecv, SecureSend, ACCEPT_WAIT,
};
use crate::network::transport::Transport;
use crate::protocol::chunker::FileChunker;
use crate::protocol::messages::{short_reason, AcceptBody, FileInfo, PeerMessage, ResumePoint};
use crate::protocol::version::{knows_additions, CURRENT_PROTOCOL_VERSION};
use crate::transfer::progress::{ProgressEvent, ProgressTracker};
use crate::transfer::resume::{sorted, take_up};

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
    run_send_resuming(
        session_id,
        files,
        file_infos,
        transport,
        encryption_key,
        progress_tx,
        cancel,
        false,
    )
    .await
}

/// `run_send` that may go on behind what the receiver has kept. Without
/// `resume` every file starts from the beginning, whatever the receiver has.
#[allow(clippy::too_many_arguments)]
pub async fn run_send_resuming(
    session_id: String,
    files: Vec<PathBuf>,
    file_infos: Vec<FileInfo>,
    transport: &mut Transport,
    encryption_key: [u8; 32],
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    cancel: tokio_util::sync::CancellationToken,
    resume: bool,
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
        resume,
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

/// Say that a person cancelled, and wait a moment for the receiver to close, so
/// that closing here does not cut the message off.
async fn tell_cancelled(channel: &mut SecureChannel<'_>) -> AppError {
    let reason = "cancelled by sender".into();
    if channel.send(&PeerMessage::Cancel { reason }).await.is_ok() {
        channel.linger(Duration::from_millis(1500)).await;
    }
    AppError::Cancelled
}

fn peer_cancelled(reason: &str) -> AppError {
    AppError::Transfer(format!("peer cancelled: {}", short_reason(reason)))
}

#[allow(clippy::too_many_arguments)]
async fn send_session(
    channel: &mut SecureChannel<'_>,
    keys: &SessionKeys,
    session_id: String,
    files: Vec<PathBuf>,
    file_infos: Vec<FileInfo>,
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    cancel: tokio_util::sync::CancellationToken,
    resume: bool,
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

    // Cancelled while a big folder was listed: the names do not go out.
    if cancel.is_cancelled() {
        return Err(tell_cancelled(channel).await);
    }

    // Send file offer
    channel
        .send(&PeerMessage::FileOffer {
            protocol_version: Some(CURRENT_PROTOCOL_VERSION.to_string()),
            files: file_infos.clone(),
        })
        .await?;

    // Wait for accept/decline: a person decides, so this wait is long.
    let mut points = HashMap::new();
    let response = loop {
        let response = tokio::select! {
            response = channel.recv_within(ACCEPT_WAIT) => response?,
            _ = cancel.cancelled() => return Err(tell_cancelled(channel).await),
        };
        // Accepted, and reading what an earlier try left there.
        if !matches!(response, PeerMessage::Working) {
            break response;
        }
        let session_id = session_id.clone();
        progress_tx
            .send(ProgressEvent::Checking { session_id })
            .ok();
    };
    match response {
        PeerMessage::FileAccept => {
            info!("sender: peer accepted transfer (3.0.0)");
        }
        PeerMessage::Accepted { body } => {
            let accept = AcceptBody::from_bytes(&body)?;
            let version = short_reason(&accept.protocol_version);
            // Only a peer that knows this answer sends it, and says so in it.
            if !knows_additions(&version) {
                return Err(AppError::Transfer(format!(
                    "the receiver answered with version '{version}', which does not fit"
                )));
            }
            info!("sender: peer accepted transfer ({version})");
            points = sorted(accept.resume, files.len())?;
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

    // The screen learns from this that the other side has accepted. It stays on
    // this computer. The first file may take minutes to open.
    progress_tx
        .send(ProgressEvent::TransferProgress {
            session_id: session_id.clone(),
            bytes_transferred: 0,
            bytes_total: total_bytes,
            speed_bps: 0,
            eta_seconds: 0,
            current_file: file_infos
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_default(),
            percent: 0.0,
        })
        .ok();

    let mut tracker = ProgressTracker::new(total_bytes);

    // One half sends files, the other reads the confirmations. The transfer is
    // done when every file is confirmed, so only the reader can end it well.
    let flow = Flow::new();
    let cancelled = {
        let (mut to_receiver, mut from_receiver) = channel.split();
        let send_files = send_files(
            &session_id,
            &files,
            &file_infos,
            keys,
            &points,
            resume,
            &mut to_receiver,
            &flow,
            &mut tracker,
            &progress_tx,
            &cancel,
        );
        let confirmations = read_confirmations(
            &session_id,
            &file_infos,
            &mut from_receiver,
            &flow,
            &progress_tx,
        );
        tokio::pin!(send_files, confirmations);
        let mut sending = true;
        // Says whether it was cancelled.
        loop {
            tokio::select! {
                confirmed = &mut confirmations => {
                    confirmed?;
                    break false;
                }
                // While it sends, the sending half stops between two frames.
                _ = cancel.cancelled(), if !sending => break true,
                sent = &mut send_files, if sending => {
                    sending = false;
                    match sent {
                        // The receiver may have said why it stopped before it
                        // closed. The reader finds that, or the same loss.
                        Err(AppError::ConnectionLost) => {}
                        Err(AppError::Cancelled) => break true,
                        other => other?,
                    }
                }
            }
        }
    };
    if cancelled {
        return Err(tell_cancelled(channel).await);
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

/// How many files may be sent before the first of them is confirmed. Waiting
/// for each one costs a round trip per file.
const WINDOW: u32 = 32;

/// Flushing a file of this size, or reading it again, can take a while on a slow
/// disk.
const BIG_FILE: u64 = 64 * 1024 * 1024;

/// What the two halves of a transfer tell each other.
struct Flow {
    /// Free places in the window.
    places: Semaphore,
    /// A frame is on its way out right now.
    sending: AtomicBool,
    /// Files and bytes sent whole.
    files_sent: AtomicUsize,
    files_confirmed: AtomicUsize,
    bytes_sent: AtomicU64,
    bytes_confirmed: AtomicU64,
    started: Instant,
    /// When something last moved, in milliseconds after `started`.
    last_moved: AtomicU64,
}

impl Flow {
    fn new() -> Self {
        Self {
            places: Semaphore::new(WINDOW as usize),
            sending: AtomicBool::new(false),
            files_sent: AtomicUsize::new(0),
            files_confirmed: AtomicUsize::new(0),
            bytes_sent: AtomicU64::new(0),
            bytes_confirmed: AtomicU64::new(0),
            started: Instant::now(),
            last_moved: AtomicU64::new(0),
        }
    }

    fn moved(&self) {
        let now = self.started.elapsed().as_millis() as u64;
        self.last_moved.store(now, Ordering::SeqCst);
    }

    fn quiet_for(&self) -> Duration {
        let last_moved = Duration::from_millis(self.last_moved.load(Ordering::SeqCst));
        self.started.elapsed().saturating_sub(last_moved)
    }

    async fn send(&self, channel: &mut SecureSend<'_>, msg: &PeerMessage) -> AppResult<()> {
        self.moved();
        self.sending.store(true, Ordering::SeqCst);
        // After an error this frame stays on its way out for good, so the
        // clock of the reader keeps running.
        channel.send(msg).await?;
        self.sending.store(false, Ordering::SeqCst);
        self.moved();
        Ok(())
    }

    /// Wait until every file that was sent is confirmed.
    async fn all_confirmed(&self) -> AppResult<()> {
        match self.places.acquire_many(WINDOW).await {
            Ok(_places) => Ok(()),
            Err(_) => Err(AppError::Transfer("the window is closed".into())),
        }
    }

    /// When to give up. A big file sends for a long time before there is
    /// anything to confirm, so data that still goes out counts as life too. And
    /// while the receiver has nothing to answer and this side only reads its own
    /// disk, nobody is late.
    fn deadline(&self) -> Instant {
        let all_confirmed =
            self.files_sent.load(Ordering::SeqCst) == self.files_confirmed.load(Ordering::SeqCst);
        if all_confirmed && !self.sending.load(Ordering::SeqCst) {
            return Instant::now() + idle_limit();
        }
        let sent = self.bytes_sent.load(Ordering::SeqCst);
        let unconfirmed = sent.saturating_sub(self.bytes_confirmed.load(Ordering::SeqCst));
        let last_moved = Duration::from_millis(self.last_moved.load(Ordering::SeqCst));
        self.started + last_moved + verify_wait(unconfirmed)
    }
}

/// Whether the next file waits until this one is confirmed. `went_on` is the
/// resume point that this file went on from. A small file that is there as a
/// whole is a finished one, or read in no time.
fn waits_behind(went_on: Option<&ResumePoint>, size: u64) -> bool {
    size >= BIG_FILE || went_on.is_some_and(|point| point.bytes < size)
}

#[allow(clippy::too_many_arguments)]
async fn send_files(
    session_id: &str,
    files: &[PathBuf],
    file_infos: &[FileInfo],
    keys: &SessionKeys,
    points: &HashMap<u16, ResumePoint>,
    resume: bool,
    channel: &mut SecureSend<'_>,
    flow: &Flow,
    tracker: &mut ProgressTracker,
    progress_tx: &mpsc::UnboundedSender<ProgressEvent>,
    cancel: &tokio_util::sync::CancellationToken,
) -> AppResult<()> {
    for (file_index, path) in files.iter().enumerate() {
        // Every confirmation frees a place again.
        let place = tokio::select! {
            place = flow.places.acquire() => place,
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
        };
        place
            .map_err(|_| AppError::Transfer("the window is closed".into()))?
            .forget();
        let wire_index = u16::try_from(file_index)
            .map_err(|_| AppError::Transfer("too many files in transfer".into()))?;
        let file_name = &file_infos[file_index].name;
        let size = file_infos[file_index].size;
        let encryptor = || ChunkEncryptor::new(&keys.chunk, file_index as u32);
        let mut taken_up = None;
        if let Some(point) = points.get(&wire_index) {
            if resume {
                let link = tokio::sync::Mutex::new(&mut *channel);
                let still_here = || async {
                    let session_id = session_id.to_string();
                    progress_tx
                        .send(ProgressEvent::Checking { session_id })
                        .ok();
                    let mut link = link.lock().await;
                    flow.send(&mut link, &PeerMessage::Working).await
                };
                taken_up = take_up(path, size, point, encryptor()?, cancel, still_here).await?;
            }
            let answer = PeerMessage::FileResume {
                file_index: wire_index,
                taken: taken_up.is_some(),
            };
            flow.send(channel, &answer).await?;
            if taken_up.is_some() {
                tracker.skip(point.bytes);
                progress_tx.send(tracker.event(session_id, file_name)).ok();
            } else {
                progress_tx
                    .send(ProgressEvent::FileRestarted {
                        session_id: session_id.to_string(),
                        name: file_name.clone(),
                    })
                    .ok();
            }
        }
        let went_on = points.get(&wire_index).filter(|_| taken_up.is_some());
        let wait_here = waits_behind(went_on, size);
        // A file that starts here has an encryptor of its own: nothing was
        // encrypted before.
        let mut chunker = match taken_up {
            Some(chunker) => chunker,
            None => FileChunker::new(path, encryptor()?).await?,
        };

        info!("sender: sending file '{file_name}'");

        // Send chunks
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                chunk = chunker.next_chunk() => chunk?,
            };
            let Some((data, nonce, chunk_index)) = chunk else {
                break;
            };
            let chunk_len = data.len().saturating_sub(16) as u64;
            let chunk = PeerMessage::FileChunk {
                file_index: wire_index,
                chunk_index,
                data,
                nonce,
            };
            flow.send(channel, &chunk).await?;

            tracker.update(chunk_len);
            progress_tx.send(tracker.event(session_id, file_name)).ok();
        }

        // Send file complete with checksum. Counted first: the confirmation can
        // be read before this call returns.
        flow.bytes_sent
            .fetch_add(file_infos[file_index].size, Ordering::SeqCst);
        flow.files_sent.fetch_add(1, Ordering::SeqCst);
        let complete = PeerMessage::FileComplete {
            file_index: wire_index,
            sha256: chunker.finalize(),
        };
        flow.send(channel, &complete).await?;
        // The receiver takes nothing from the network while it flushes this file
        // to its disk, or reads it again after a break. What went out behind it
        // would fill every buffer on the way, and a relay gives up after ten
        // seconds of that.
        if wait_here {
            tokio::select! {
                confirmed = flow.all_confirmed() => confirmed?,
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
            }
        }
    }
    Ok(())
}

/// Read one confirmation per file, in order. `Ok` means that the receiver has
/// verified and saved every file.
async fn read_confirmations(
    session_id: &str,
    file_infos: &[FileInfo],
    channel: &mut SecureRecv<'_>,
    flow: &Flow,
    progress_tx: &mpsc::UnboundedSender<ProgressEvent>,
) -> AppResult<()> {
    let mut files = file_infos.iter().enumerate();
    let mut next = files.next();
    while let Some((expected, info)) = next {
        let answer = channel.recv_until(|| flow.deadline()).await;
        let answer = answer.map_err(|e| match e {
            // The wait may have been longer than the plain limit.
            AppError::IdleTimeout(_) => AppError::IdleTimeout(flow.quiet_for().as_secs().max(1)),
            e => e,
        });
        match answer? {
            PeerMessage::FileVerified { file_index }
                if usize::from(file_index) == expected
                    && expected < flow.files_sent.load(Ordering::SeqCst) =>
            {
                info!("sender: file '{}' verified by receiver", info.name);
                flow.bytes_confirmed.fetch_add(info.size, Ordering::SeqCst);
                flow.files_confirmed.fetch_add(1, Ordering::SeqCst);
                flow.moved();
                flow.places.add_permits(1);
                progress_tx
                    .send(ProgressEvent::FileCompleted {
                        session_id: session_id.to_string(),
                        name: info.name.clone(),
                    })
                    .ok();
                next = files.next();
            }
            // It reads a file again that went on from an earlier try.
            PeerMessage::Working => {
                flow.moved();
                let session_id = session_id.to_string();
                progress_tx
                    .send(ProgressEvent::Checking { session_id })
                    .ok();
            }
            PeerMessage::Cancel { reason } => {
                return Err(peer_cancelled(&reason));
            }
            PeerMessage::FileVerified { file_index } => {
                return Err(AppError::Transfer(format!(
                    "receiver confirmed file {file_index} out of turn, expected {expected}"
                )));
            }
            _ => {
                return Err(AppError::Transfer("expected FileVerified message".into()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_file_waits_behind_a_big_one_and_behind_a_part() {
        const SMALL: u64 = 1000;
        for (went_on_from, size, waits) in [
            (None, SMALL, false),
            (Some(SMALL / 2), SMALL, true),
            (Some(SMALL), SMALL, false),
            (Some(BIG_FILE), BIG_FILE, true),
            (Some(BIG_FILE / 2), BIG_FILE, true),
            (None, BIG_FILE, true),
            (None, BIG_FILE - 1, false),
        ] {
            let point = went_on_from.map(|bytes| ResumePoint {
                file_index: 0,
                bytes,
                sha256: [0; 32],
            });
            let answer = waits_behind(point.as_ref(), size);
            assert_eq!(answer, waits, "{went_on_from:?} of {size}");
        }
    }
}
