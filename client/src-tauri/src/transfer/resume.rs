//! Going on with a broken transfer.
//!
//! The receiver reads what it kept again and says for each file how many bytes
//! it has and their SHA-256. The sender hashes the same bytes of its own file.
//! Only if they match does it go on behind them; else the file starts again.
//! Nobody has to trust the other side's count. A kept part stays open from this
//! reading until the file has its real name, and before that the whole file is
//! read once more and must have the checksum that the sender gives for its own.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::crypto::aes_gcm::ChunkEncryptor;
use crate::error::{AppError, AppResult};
use crate::network::secure::{idle_limit, SecureChannel};
use crate::protocol::chunker::{FileChunker, CHUNK_SIZE};
use crate::protocol::messages::{FileInfo, PeerMessage, ResumePoint};
use crate::protocol::reassembler::{hex, read_all, KeptPart};
use crate::transfer::unfinished::Unfinished;

/// Milliseconds that the second reading of a file takes longer (tests only).
static SLOWER: AtomicU64 = AtomicU64::new(0);

/// Make this computer's disk slow for the second reading of a file that went on
/// from an earlier try.
#[doc(hidden)]
pub fn set_slow_second_reading(by: Duration) {
    SLOWER.store(by.as_millis() as u64, Ordering::SeqCst);
}

pub(crate) async fn slow_disk() {
    let by = SLOWER.load(Ordering::SeqCst);
    if by > 0 {
        tokio::time::sleep(Duration::from_millis(by)).await;
    }
}

/// Whether people can switch this on. It stays off until resuming has a formal
/// model in formal/, like the rest, and every property of it is proved. While it
/// is off, a wish to keep unfinished transfers counts for nothing.
pub const RESUME_PROVEN: bool = false;

/// What the window's wish to keep unfinished transfers amounts to. A window that
/// says nothing does not want it.
pub fn allowed(wanted: Option<bool>) -> bool {
    wanted == Some(true) && RESUME_PROVEN
}

/// How often a side that reads its own disk says that it is still there.
fn still_here_every() -> Duration {
    idle_limit() / 3
}

/// Do something long on this computer: meanwhile tell the other side that this
/// one is still there, and listen to Cancel.
pub async fn busy<T>(
    channel: &mut SecureChannel<'_>,
    cancel: &CancellationToken,
    work: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            _ = cancel.cancelled() => {
                let reason = "cancelled by receiver".into();
                channel.send(&PeerMessage::Cancel { reason }).await.ok();
                return Err(AppError::Cancelled);
            }
            _ = tokio::time::sleep(still_here_every()) => {
                channel.send(&PeerMessage::Working).await?;
            }
        }
    }
}

/// What the receiver has of one file, read just now.
pub enum Have {
    Beginning(Box<KeptPart>),
    /// The whole file, under its real name.
    Whole {
        sha256: [u8; 32],
    },
}

/// So many parts stay open at once. More are not worth it: a transfer leaves
/// one or two, and a system allows only so many open files.
const MOST_PARTS: usize = 64;

/// Look at what an earlier try left of these files, and read all of it again. A
/// file that is not in the answer starts from the beginning.
pub async fn look_again(
    kept: &mut Unfinished,
    files: &[FileInfo],
    targets: &[PathBuf],
) -> AppResult<HashMap<u16, Have>> {
    let mut have = HashMap::new();
    let mut parts = 0;
    for (index, (file, target)) in (0u16..).zip(files.iter().zip(targets)) {
        if let Some(sha256) = kept.saved_files().get(&index) {
            // A file that the person changed, or put there, is theirs: it is not
            // in `have`, and the transfer refuses to touch it.
            let there = std::fs::symlink_metadata(target);
            if there.is_ok_and(|m| m.is_file() && m.len() == file.size) {
                let mut open = tokio::fs::File::open(target).await?;
                let (read, checksum) = read_all(&mut open, u64::MAX).await?;
                let sha = checksum.finalize();
                if read == file.size && hex(&sha) == *sha256 {
                    have.insert(index, Have::Whole { sha256: sha });
                }
            }
            continue;
        }
        if parts == MOST_PARTS {
            continue;
        }
        let Some((path, part)) = kept.open_part(index) else {
            continue;
        };
        let there = part.metadata()?.len();
        // Whole chunks only, unless it is all there.
        let bytes = if there == file.size {
            there
        } else {
            there.min(file.size) / CHUNK_SIZE as u64 * CHUNK_SIZE as u64
        };
        let mut part = tokio::fs::File::from_std(part);
        let (read, checksum) = read_all(&mut part, bytes).await?;
        if bytes > 0 && read == bytes {
            parts += 1;
            let beginning = KeptPart {
                path,
                file: part,
                bytes,
                checksum,
            };
            have.insert(index, Have::Beginning(Box::new(beginning)));
        }
    }
    Ok(have)
}

/// What to tell the sender.
pub fn points(have: &HashMap<u16, Have>, files: &[FileInfo]) -> Vec<ResumePoint> {
    let point = |(index, have): (&u16, &Have)| {
        let (bytes, sha256) = match have {
            Have::Beginning(part) => (part.bytes, part.checksum.so_far()),
            Have::Whole { sha256 } => (files[usize::from(*index)].size, *sha256),
        };
        ResumePoint {
            file_index: *index,
            bytes,
            sha256,
        }
    };
    let mut points: Vec<ResumePoint> = have.iter().map(point).collect();
    points.sort_by_key(|p| p.file_index);
    points
}

/// The sender's side: at most one resume point for each offered file.
pub fn sorted(points: Vec<ResumePoint>, files: usize) -> AppResult<HashMap<u16, ResumePoint>> {
    let mut sorted = HashMap::new();
    for point in points {
        let index = point.file_index;
        if usize::from(index) >= files || sorted.insert(index, point).is_some() {
            return Err(AppError::Transfer(format!(
                "resume point for file {index} does not fit the offer"
            )));
        }
    }
    Ok(sorted)
}

/// The sender's side: does its own file begin with what the receiver has? Then
/// the chunker that comes back goes on behind it. `still_here` is called now and
/// then, because a long file takes a while to read.
pub async fn take_up<F>(
    path: &Path,
    size: u64,
    point: &ResumePoint,
    encryptor: ChunkEncryptor,
    cancel: &CancellationToken,
    mut still_here: impl FnMut() -> F,
) -> AppResult<Option<FileChunker>>
where
    F: Future<Output = AppResult<()>>,
{
    let whole_chunks = point.bytes.is_multiple_of(CHUNK_SIZE as u64);
    if point.bytes > size || !(whole_chunks || point.bytes == size) {
        return Ok(None);
    }
    let mut chunker = FileChunker::new(path, encryptor).await?;
    let mut left = point.bytes;
    let mut told = Instant::now();
    while left > 0 {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        match chunker.skip(left).await? {
            0 => return Ok(None),
            n => left -= n,
        }
        if told.elapsed() >= still_here_every() {
            still_here().await?;
            told = Instant::now();
        }
    }
    if chunker.so_far() != point.sha256 {
        info!("file {} has changed; starting it again", point.file_index);
        return Ok(None);
    }
    chunker.go_on_after(point.bytes)?;
    Ok(Some(chunker))
}
