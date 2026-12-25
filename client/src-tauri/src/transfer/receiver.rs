// Receiver pipeline — orchestrates the full receive flow.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::crypto::aes_gcm::ChunkDecryptor;
use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::secure::{source_wait, SecureChannel};
use crate::network::transport::Transport;
use crate::protocol::chunker::chunks_in;
use crate::protocol::messages::{short_reason, AcceptBody, PeerMessage};
use crate::protocol::reassembler::FileReassembler;
use crate::protocol::version::{
    is_peer_protocol_compatible, knows_additions, COMPATIBILITY_POLICY, CURRENT_PROTOCOL_VERSION,
};
use crate::transfer::progress::{FileOfferInfo, ProgressEvent, ProgressTracker};
use crate::transfer::resume::{self, Have};
use crate::transfer::unfinished::{self, Unfinished};

/// Run the receiver pipeline over an established transport (QUIC or relay).
/// `encryption_key` is the raw SPAKE2 output; directional keys are derived here.
pub async fn run_receive(
    session_id: String,
    save_dir: PathBuf,
    transport: &mut Transport,
    encryption_key: [u8; 32],
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    accept_rx: oneshot::Receiver<bool>,
    cancel: tokio_util::sync::CancellationToken,
) -> AppResult<()> {
    run_receive_keeping(
        session_id,
        save_dir,
        transport,
        encryption_key,
        progress_tx,
        accept_rx,
        cancel,
        false,
    )
    .await
}

/// `run_receive` that can keep what it has when the connection breaks. Nothing
/// is kept after Cancel, after another error, or when the transfer is finished.
#[allow(clippy::too_many_arguments)]
pub async fn run_receive_keeping(
    session_id: String,
    save_dir: PathBuf,
    transport: &mut Transport,
    encryption_key: [u8; 32],
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    accept_rx: oneshot::Receiver<bool>,
    cancel: tokio_util::sync::CancellationToken,
    keep_unfinished: bool,
) -> AppResult<()> {
    // Off means off: then nothing is looked for, made or deleted.
    if keep_unfinished {
        unfinished::delete_expired(&save_dir);
    }
    let cancelled = cancel.clone();
    // Dropped when this future is, which is how the app ends a cancelled
    // transfer that does not end by itself.
    let mut kept = None;
    // Frames from the sender open only under the sender->receiver key, in order;
    // anything forged, replayed or reflected aborts the transfer (protocol 3.0.0).
    let (mut channel, keys) =
        SecureChannel::from_shared(transport, &encryption_key, Role::Receiver)?;
    let result = receive_files(
        &mut channel,
        &keys,
        session_id,
        save_dir,
        progress_tx,
        accept_rx,
        cancel,
        keep_unfinished.then_some(&mut kept),
    )
    .await;
    if let Err(e) = &result {
        if let Some(reason) = reason_for_sender(e) {
            let note = PeerMessage::Cancel { reason };
            let told = channel.send(&note);
            tokio::time::timeout(PARTING_WAIT, told).await.ok();
        }
        channel.linger(PARTING_WAIT).await;
        // Last, so that Cancel still deletes while this side says goodbye.
        if let Some(kept) = kept.take() {
            // Before the accept nothing of an earlier try was touched.
            if (broke(e) || !kept.begun) && !cancelled.is_cancelled() {
                kept.keep();
            }
        }
    }
    result
}

/// Whether the connection was at fault, and not the files or a person.
fn broke(err: &AppError) -> bool {
    matches!(
        err,
        AppError::ConnectionLost
            | AppError::IdleTimeout(_)
            | AppError::Crypto(_)
            | AppError::FileAgain(_)
    )
}

/// How long a receiver that stops on an error stays to tell the sender.
const PARTING_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What to tell the sender when the receiver stops, if there is anything to
/// tell. The sender is another person: no paths or system messages of this
/// computer go out.
fn reason_for_sender(err: &AppError) -> Option<String> {
    match err {
        // The sender knows already, or there is nobody left to tell.
        AppError::Cancelled | AppError::ConnectionLost => None,
        AppError::IdleTimeout(secs) => {
            Some(format!("the receiver heard nothing for {secs} seconds"))
        }
        AppError::Transfer(m) if m.starts_with("destination already exists") => {
            Some("a file with this name is already there".into())
        }
        AppError::Io(e) if e.kind() == std::io::ErrorKind::StorageFull => {
            Some("the receiver's disk is full".into())
        }
        AppError::FileAgain(name) => Some(format!("'{name}' is there already")),
        // The sender chose this name and has the file.
        AppError::FileNotSaved { name, .. } => Some(format!(
            "'{name}' arrived damaged or could not be saved, so the receiver stopped"
        )),
        _ => Some("the receiver stopped because of an error, shown on its screen".into()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn receive_files(
    channel: &mut SecureChannel<'_>,
    keys: &SessionKeys,
    session_id: String,
    save_dir: PathBuf,
    progress_tx: mpsc::UnboundedSender<ProgressEvent>,
    accept_rx: oneshot::Receiver<bool>,
    cancel: tokio_util::sync::CancellationToken,
    keep_in: Option<&mut Option<Unfinished>>,
) -> AppResult<()> {
    info!("receiver: waiting for file offer");
    progress_tx
        .send(ProgressEvent::StateChanged {
            session_id: session_id.clone(),
            state: "transferring".into(),
        })
        .ok();

    // Receive file offer
    let offer = channel.recv_within(source_wait()).await?;
    let (files, sender_knows_additions) = match offer {
        PeerMessage::FileOffer {
            protocol_version,
            files,
        } => {
            let peer_version = protocol_version
                .as_deref()
                .ok_or_else(|| AppError::Transfer("peer protocol version is required".into()))?;
            if !is_peer_protocol_compatible(peer_version) {
                return Err(AppError::Transfer(format!(
                    "incompatible peer protocol version '{peer_version}' (local {CURRENT_PROTOCOL_VERSION}, policy {COMPATIBILITY_POLICY})"
                )));
            }
            (files, knows_additions(peer_version))
        }
        PeerMessage::Cancel { reason } => {
            let reason = short_reason(&reason);
            return Err(AppError::Transfer(format!("sender cancelled: {reason}")));
        }
        _ => return Err(AppError::Transfer("expected FileOffer message".into())),
    };

    info!("receiver: got offer for {} file(s)", files.len());
    validate_offer(&files)?;

    // Notify frontend about the offer
    let offer_infos: Vec<FileOfferInfo> = files
        .iter()
        .map(|f| FileOfferInfo {
            name: f.name.clone(),
            size: f.size,
            relative_path: f.relative_path.clone(),
        })
        .collect();
    progress_tx
        .send(ProgressEvent::FileOffer {
            session_id: session_id.clone(),
            files: offer_infos,
        })
        .ok();

    // Wait for user acceptance
    let accepted = tokio::select! {
        result = accept_rx => result.unwrap_or(false),
        _ = cancel.cancelled() => false,
    };

    if !accepted {
        channel.send(&PeerMessage::FileDecline).await?;
        return Err(AppError::Cancelled);
    }

    // The person has answered: the screen must not ask any more.
    progress_tx
        .send(ProgressEvent::StateChanged {
            session_id: session_id.clone(),
            state: "transferring".into(),
        })
        .ok();

    // Everything that can refuse the transfer comes before the accept.
    let mut nowhere = None;
    let kept = match keep_in {
        // A 3.0.0 sender cannot go on with it. What is there waits for another.
        Some(kept) if sender_knows_additions => {
            *kept = start_keeping(&save_dir, &files);
            kept
        }
        _ => &mut nowhere,
    };
    let earlier = kept.as_ref().map(|kept| kept.saved_files());
    let destinations = validate_destinations(&save_dir, &files, |i| {
        earlier.is_some_and(|e| e.contains_key(&i))
    })
    .await?;
    let folders = destinations.iter().filter_map(|target| target.parent());
    if kept.is_some() && !unfinished::on_one_disk(&save_dir, folders) {
        warn!("receiver: this folder spans two disks; not keeping this transfer");
        *kept = None;
    }
    let mut have = match kept.as_mut() {
        Some(kept) => {
            if kept.has_something() {
                let session_id = session_id.clone();
                progress_tx
                    .send(ProgressEvent::Checking { session_id })
                    .ok();
            }
            let look = resume::look_again(kept, &files, &destinations);
            resume::busy(channel, &cancel, look).await?
        }
        None => HashMap::new(),
    };
    for (index, target) in (0u16..).zip(&destinations) {
        // A file from an earlier try that is not as it was saved: it is the
        // person's now, like any other file that is in the way.
        let whole = matches!(have.get(&index), Some(Have::Whole { .. }));
        if !whole && tokio::fs::symlink_metadata(target).await.is_ok() {
            return Err(already_there(target));
        }
        if let (Some(kept), false) = (kept.as_mut(), have.contains_key(&index)) {
            kept.forget_part(index)?;
        }
    }

    // The offer is sealed, so nobody on the way can make a new sender look old.
    let accept = if sender_knows_additions {
        let body = AcceptBody {
            protocol_version: CURRENT_PROTOCOL_VERSION.to_string(),
            resume: resume::points(&have, &files),
        };
        body.to_message()?
    } else {
        PeerMessage::FileAccept
    };
    if let Some(kept) = kept.as_mut() {
        kept.begun = true;
    }
    channel.send(&accept).await?;

    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    let mut tracker = ProgressTracker::new(total_bytes);
    // Complete files from an earlier try that the sender agreed to.
    let mut whole: HashMap<u16, [u8; 32]> = HashMap::new();
    let mut reassemblers: Vec<Option<FileReassembler>> = (0..files.len()).map(|_| None).collect();
    let mut next_chunk = vec![0u32; files.len()];
    let mut verified = vec![false; files.len()];
    let mut missing = files.len();

    // Receive until every offered file is verified and saved
    while missing > 0 {
        let msg = tokio::select! {
            result = channel.recv_within(source_wait()) => result?,
            _ = cancel.cancelled() => {
                channel.send(&PeerMessage::Cancel {
                    reason: "cancelled by receiver".into(),
                }).await.ok();
                drop(reassemblers);
                return Err(AppError::Cancelled);
            },
        };

        // The sender says first what it makes of a resume point.
        if let PeerMessage::FileChunk { file_index, .. }
        | PeerMessage::FileComplete { file_index, .. } = &msg
        {
            let complete = matches!(msg, PeerMessage::FileComplete { .. });
            if have.contains_key(file_index) || (whole.contains_key(file_index) && !complete) {
                return Err(AppError::Transfer("a resume point was passed over".into()));
            }
        }

        match msg {
            PeerMessage::Working => {
                let session_id = session_id.clone();
                progress_tx
                    .send(ProgressEvent::Checking { session_id })
                    .ok();
            }
            PeerMessage::FileResume { file_index, taken } => {
                let idx = usize::from(file_index);
                let Some(had) = have.remove(&file_index) else {
                    return Err(AppError::Transfer("no such resume point".into()));
                };
                let name = &files[idx].name;
                match (had, taken) {
                    (Have::Whole { sha256 }, true) => {
                        tracker.skip(files[idx].size);
                        whole.insert(file_index, sha256);
                    }
                    (Have::Whole { .. }, false) => {
                        return Err(AppError::FileAgain(name.clone()));
                    }
                    (Have::Beginning(part), true) => {
                        tracker.skip(part.bytes);
                        next_chunk[idx] = chunks_in(part.bytes)?;
                        let decryptor = ChunkDecryptor::new(&keys.chunk)?;
                        let going_on = FileReassembler::go_on(&destinations[idx], *part, decryptor);
                        // It got shorter since it was read.
                        reassemblers[idx] = Some(going_on.await.map_err(|e| not_saved(name, e))?);
                    }
                    (Have::Beginning(_), false) => {
                        if let Some(kept) = kept.as_mut() {
                            kept.forget_part(file_index)?;
                        }
                        progress_tx
                            .send(ProgressEvent::FileRestarted {
                                session_id: session_id.clone(),
                                name: name.clone(),
                            })
                            .ok();
                    }
                }
                progress_tx.send(tracker.event(&session_id, name)).ok();
            }
            PeerMessage::FileChunk {
                file_index,
                chunk_index,
                data,
                nonce,
                ..
            } => {
                let idx = usize::from(file_index);
                let expected_chunk = *checked_file_mut(&mut next_chunk, file_index)?;
                if verified[idx] {
                    return Err(AppError::Transfer(
                        "chunk received after file verification".into(),
                    ));
                }
                if chunk_index != expected_chunk {
                    return Err(AppError::Transfer(format!(
                        "invalid chunk index {chunk_index}; expected {expected_chunk}"
                    )));
                }
                if data.len() < 16 || data.len() > crate::protocol::chunker::CHUNK_SIZE + 16 {
                    return Err(AppError::Transfer("invalid encrypted chunk size".into()));
                }
                if reassemblers[idx].is_none() {
                    let decryptor = ChunkDecryptor::new(&keys.chunk)?;
                    let target = &destinations[idx];
                    reassemblers[idx] =
                        Some(new_file(kept.as_mut(), file_index, target, decryptor).await?);
                }
                let reassembler = reassemblers[idx]
                    .as_mut()
                    .ok_or_else(|| AppError::Transfer("file already completed".into()))?;
                let plaintext_size = reassembler
                    .write_chunk(&data, &nonce, u32::from(file_index), chunk_index)
                    .await?;
                if reassembler.bytes_written() > files[idx].size {
                    return Err(AppError::FileNotSaved {
                        name: files[idx].name.clone(),
                        why: "more arrived than was offered".into(),
                    });
                }
                next_chunk[idx] = expected_chunk
                    .checked_add(1)
                    .ok_or_else(|| AppError::Transfer("chunk index overflow".into()))?;
                tracker.update(plaintext_size as u64);
                let progress = tracker.event(&session_id, &files[idx].name);
                progress_tx.send(progress).ok();
            }
            PeerMessage::FileComplete { file_index, sha256 } => {
                let idx = usize::from(file_index);
                let slot = checked_file_mut(&mut reassemblers, file_index)?;
                if verified[idx] {
                    return Err(AppError::Transfer("file already completed".into()));
                }
                let here = whole.remove(&file_index);
                if here.is_some_and(|here| here != sha256) {
                    return Err(AppError::Transfer("the sender changed its mind".into()));
                }
                if here.is_none() && slot.is_none() {
                    let decryptor = ChunkDecryptor::new(&keys.chunk)?;
                    let target = &destinations[idx];
                    *slot = Some(new_file(kept.as_mut(), file_index, target, decryptor).await?);
                }
                let reassembler = slot.take();
                let read_again = reassembler.as_ref().is_some_and(|r| r.resumed());
                let save = async {
                    // Verified and saved in an earlier try, and read again today.
                    let Some(reassembler) = reassembler else {
                        return Ok(());
                    };
                    let verified = reassembler.check(&sha256, files[idx].size).await?;
                    if let Some(kept) = kept.as_mut() {
                        kept.saved(file_index, &sha256);
                    }
                    verified.publish().await?;
                    if let Some(kept) = kept.as_mut() {
                        kept.published(file_index);
                    }
                    Ok::<(), AppError>(())
                };
                // A long file takes a while to read again.
                let saved = if read_again {
                    resume::busy(channel, &cancel, save).await
                } else {
                    save.await
                };
                saved.map_err(|e| not_saved(&files[idx].name, e))?;
                verified[idx] = true;
                missing -= 1;
                info!("receiver: file '{}' verified", files[idx].name);

                let told = channel
                    .send(&PeerMessage::FileVerified { file_index })
                    .await;
                // With every file saved, a connection that dies here takes
                // nothing away from this side.
                if missing > 0 {
                    told?;
                }

                progress_tx
                    .send(ProgressEvent::FileCompleted {
                        session_id: session_id.clone(),
                        name: files[idx].name.clone(),
                    })
                    .ok();
            }
            PeerMessage::TransferComplete => {
                return Err(AppError::Transfer(
                    "TransferComplete received before every file was verified".into(),
                ));
            }
            PeerMessage::Cancel { reason } => {
                let reason = short_reason(&reason);
                warn!("receiver: sender cancelled: {reason}");
                return Err(AppError::Transfer(format!("sender cancelled: {reason}")));
            }
            _ => {
                return Err(AppError::Transfer(
                    "unexpected message during transfer".into(),
                ));
            }
        }
    }

    info!("receiver: transfer complete");
    progress_tx
        .send(ProgressEvent::TransferComplete {
            session_id,
            duration_seconds: tracker.elapsed_seconds(),
            average_speed: tracker.average_speed(),
            total_bytes,
            file_count: files.len() as u32,
        })
        .ok();

    // Everything is saved, so nothing that happens now changes the result. The
    // sender's goodbye is only awaited so that closing does not cut it off.
    let goodbye = channel.recv().await;
    // A sender says goodbye when it knows that everything is here. One that did
    // not may think it failed and try again: then the record shows it that
    // nothing is missing, and nothing is sent twice.
    let heard = matches!(goodbye, Ok(PeerMessage::TransferComplete));
    if !heard && !cancel.is_cancelled() {
        if let Some(kept) = kept.take() {
            kept.keep();
        }
    }
    Ok(())
}

fn not_saved(name: &str, err: AppError) -> AppError {
    match err {
        // Said as it is: these are not about this file.
        AppError::Io(e) if e.kind() == std::io::ErrorKind::StorageFull => e.into(),
        AppError::Cancelled | AppError::ConnectionLost | AppError::IdleTimeout(_) => err,
        e => AppError::FileNotSaved {
            name: name.into(),
            why: e.to_string(),
        },
    }
}

/// Keep this transfer, unless that is not possible: then it goes on without.
fn start_keeping(
    save_dir: &Path,
    files: &[crate::protocol::messages::FileInfo],
) -> Option<Unfinished> {
    let started = std::fs::canonicalize(save_dir)
        .map_err(AppError::from)
        .and_then(|root| Unfinished::take_up(&root, &unfinished::manifest_hash(files)));
    match started {
        Ok(None) => {
            warn!("receiver: the same files are being received here already; not keeping this one");
            None
        }
        Ok(started) => started,
        Err(e) => {
            warn!("receiver: this transfer cannot be kept if it breaks: {e}");
            None
        }
    }
}

async fn new_file(
    kept: Option<&mut Unfinished>,
    index: u16,
    target: &Path,
    decryptor: ChunkDecryptor,
) -> AppResult<FileReassembler> {
    match kept.and_then(|kept| kept.new_part(index)) {
        Some(part) => Ok(FileReassembler::kept(target, part, decryptor)),
        None => FileReassembler::new(target, decryptor).await,
    }
}

/// Sanitize a relative path for folder transfers.
/// Each component is validated individually: no `..`, no absolute paths, no null bytes.
/// Returns the sanitized relative path.
pub fn sanitize_path(rel_path: &str) -> AppResult<PathBuf> {
    let path = Path::new(rel_path);

    // Reject absolute paths
    if path.is_absolute() || rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err(AppError::Transfer(format!(
            "absolute path not allowed: {rel_path}"
        )));
    }

    // Reject null bytes
    if rel_path.contains('\0') {
        return Err(AppError::Transfer("null byte in path".into()));
    }

    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(c) => {
                let s = c.to_string_lossy();
                // Sanitize each component: remove path separators
                let clean = s.replace(['/', '\\'], "_").replace('\0', "");
                if !clean.is_empty() {
                    safe.push(&clean);
                }
            }
            std::path::Component::ParentDir => {
                return Err(AppError::Transfer(format!(
                    "path traversal not allowed: {rel_path}"
                )));
            }
            std::path::Component::CurDir => {
                // Skip "." components
                continue;
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(AppError::Transfer(format!(
                    "absolute path component not allowed: {rel_path}"
                )));
            }
        }
    }

    if safe.as_os_str().is_empty() {
        return Err(AppError::Transfer(format!(
            "path resolves to empty: {rel_path}"
        )));
    }

    Ok(safe)
}

/// Sanitize a flat filename: remove path separators, reject traversal attacks.
fn sanitize_filename(name: &str) -> String {
    let name = name
        .replace(['/', '\\'], "_")
        .replace("..", "_")
        .replace('\0', "");
    if name.is_empty() {
        "unnamed_file".to_string()
    } else {
        name
    }
}

fn validate_offer(files: &[crate::protocol::messages::FileInfo]) -> AppResult<()> {
    const MAX_FILES: usize = 4096;
    const MAX_METADATA_BYTES: usize = 1024 * 1024;
    if files.is_empty() || files.len() > MAX_FILES || files.len() > u16::MAX as usize + 1 {
        return Err(AppError::Transfer(
            "invalid or excessive file count in offer".into(),
        ));
    }
    let metadata_bytes: usize = files
        .iter()
        .map(|f| f.name.len() + f.relative_path.as_ref().map_or(0, String::len))
        .sum();
    if metadata_bytes > MAX_METADATA_BYTES {
        return Err(AppError::Transfer(
            "file offer metadata exceeds limit".into(),
        ));
    }
    files
        .iter()
        .try_fold(0u64, |total, file| total.checked_add(file.size))
        .ok_or_else(|| AppError::Transfer("file offer total size overflow".into()))?;
    Ok(())
}

fn reserved() -> AppError {
    AppError::Transfer("a name was offered that Relay keeps for itself".into())
}

fn already_there(target: &Path) -> AppError {
    AppError::Transfer(format!("destination already exists: {}", target.display()))
}

/// `may_exist` names the files that an earlier try has saved here.
async fn validate_destinations(
    save_dir: &Path,
    files: &[crate::protocol::messages::FileInfo],
    may_exist: impl Fn(u16) -> bool,
) -> AppResult<Vec<PathBuf>> {
    tokio::fs::create_dir_all(save_dir).await?;
    let root = tokio::fs::canonicalize(save_dir).await?;
    let mut seen = HashSet::new();
    let mut destinations = Vec::with_capacity(files.len());
    for (index, file) in (0u16..).zip(files) {
        let rel = match &file.relative_path {
            Some(path) => sanitize_path(path)?,
            None => PathBuf::from(sanitize_filename(&file.name)),
        };
        if unfinished::is_reserved(&rel) {
            return Err(reserved());
        }
        let target = root.join(rel);
        if !seen.insert(target.clone()) {
            return Err(AppError::Transfer(format!(
                "duplicate destination: {}",
                target.display()
            )));
        }
        let parent = target
            .parent()
            .ok_or_else(|| AppError::Transfer("destination has no parent".into()))?;
        tokio::fs::create_dir_all(parent).await?;
        let canonical_parent = tokio::fs::canonicalize(parent).await?;
        if !canonical_parent.starts_with(&root) {
            return Err(AppError::Transfer(
                "destination escapes save directory through a symlink".into(),
            ));
        }
        if unfinished::leads_into_reserved(&root, &canonical_parent) {
            return Err(reserved());
        }
        if !may_exist(index) && tokio::fs::symlink_metadata(&target).await.is_ok() {
            return Err(already_there(&target));
        }
        destinations.push(target);
    }
    Ok(destinations)
}

fn checked_file_mut<T>(files: &mut [T], index: u16) -> AppResult<&mut T> {
    files
        .get_mut(usize::from(index))
        .ok_or_else(|| AppError::Transfer(format!("invalid file index: {index}")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_connection_that_broke_is_worth_another_try() {
        let crypto = AppError::Crypto("bad frame".into());
        for err in [AppError::ConnectionLost, AppError::IdleTimeout(30), crypto] {
            assert!(broke(&err), "{err}");
        }
        let (name, why) = ("a".to_string(), "b".to_string());
        for err in [
            AppError::Cancelled,
            AppError::Transfer("sender cancelled".into()),
            AppError::FileNotSaved { name, why },
        ] {
            assert!(!broke(&err), "{err}");
        }
    }

    use super::*;

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("hello.txt"), "hello.txt");
        assert_eq!(sanitize_filename("../etc/passwd"), "__etc_passwd");
        assert_eq!(sanitize_filename("foo/bar.txt"), "foo_bar.txt");
        assert_eq!(sanitize_filename(""), "unnamed_file");
        assert_eq!(sanitize_filename("hello\0world"), "helloworld");
    }

    #[test]
    fn test_sanitize_path_valid() {
        let p = sanitize_path("docs/readme.md").unwrap();
        assert_eq!(p, PathBuf::from("docs/readme.md"));

        let p = sanitize_path("a/b/c/file.txt").unwrap();
        assert_eq!(p, PathBuf::from("a/b/c/file.txt"));

        let p = sanitize_path("file.txt").unwrap();
        assert_eq!(p, PathBuf::from("file.txt"));
    }

    #[test]
    fn test_sanitize_path_traversal() {
        assert!(sanitize_path("../etc/passwd").is_err());
        assert!(sanitize_path("foo/../../etc/passwd").is_err());
        assert!(sanitize_path("..").is_err());
    }

    #[test]
    fn test_sanitize_path_absolute() {
        assert!(sanitize_path("/etc/passwd").is_err());
        assert!(sanitize_path("\\Windows\\System32").is_err());
    }

    #[test]
    fn test_sanitize_path_null_bytes() {
        assert!(sanitize_path("foo\0bar").is_err());
    }

    #[test]
    fn test_sanitize_path_dot_components() {
        let p = sanitize_path("./foo/./bar.txt").unwrap();
        assert_eq!(p, PathBuf::from("foo/bar.txt"));
    }

    #[test]
    fn test_sanitize_path_empty() {
        assert!(sanitize_path("").is_err());
    }

    #[test]
    fn test_sanitize_path_windows_separators() {
        let p = sanitize_path("docs\\readme.md").unwrap();
        // On Unix, backslash is treated as part of the filename and sanitized
        // On Windows, it's treated as a separator
        assert!(!p.as_os_str().is_empty());
    }

    fn info(name: &str, relative_path: Option<&str>) -> crate::protocol::messages::FileInfo {
        crate::protocol::messages::FileInfo {
            name: name.into(),
            size: 1,
            relative_path: relative_path.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn rejects_duplicate_destinations_and_existing_targets() {
        let dir = tempfile::tempdir().unwrap();
        let duplicate = [info("same.txt", None), info("same.txt", None)];
        assert!(validate_destinations(dir.path(), &duplicate, |_| false)
            .await
            .is_err());
        let existing = [info("present.txt", None)];
        tokio::fs::write(dir.path().join("present.txt"), b"preserve")
            .await
            .unwrap();
        assert!(validate_destinations(dir.path(), &existing, |_| false)
            .await
            .is_err());
        assert_eq!(
            tokio::fs::read(dir.path().join("present.txt"))
                .await
                .unwrap(),
            b"preserve"
        );
    }

    #[tokio::test]
    async fn rejects_symlink_escape_and_metadata_overflow() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), base.path().join("escape")).unwrap();
            assert!(validate_destinations(
                base.path(),
                &[info("file", Some("escape/file"))],
                |_| false
            )
            .await
            .is_err());
        }
        let huge = vec![info(&"x".repeat(1_048_577), None)];
        assert!(validate_offer(&huge).is_err());
    }

    #[test]
    fn offer_file_count_is_bounded() {
        let files: Vec<_> = (0..4097).map(|i| info(&format!("{i}"), None)).collect();
        assert!(validate_offer(&files).is_err());
    }

    #[test]
    fn checked_file_index_rejects_out_of_range() {
        let mut files = vec![10u8];
        assert!(checked_file_mut(&mut files, 1).is_err());
    }

    #[test]
    fn the_sender_is_never_told_a_path_of_this_computer() {
        let existing = AppError::Transfer("destination already exists: /home/ada/x".into());
        let told = reason_for_sender(&existing).unwrap();
        assert!(!told.contains("ada"), "{told}");
        let io = AppError::Io(std::io::Error::other("/home/ada/x: disk full"));
        assert!(!reason_for_sender(&io).unwrap().contains("ada"));
        assert!(reason_for_sender(&AppError::ConnectionLost).is_none());
    }
}
