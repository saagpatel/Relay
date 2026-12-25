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
use std::path::Path;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::crypto::aes_gcm::ChunkEncryptor;
use crate::error::{AppError, AppResult};
use crate::network::secure::{idle_limit, SecureChannel};
use crate::protocol::chunker::{FileChunker, CHUNK_SIZE};
use crate::protocol::messages::{PeerMessage, ResumePoint};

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
