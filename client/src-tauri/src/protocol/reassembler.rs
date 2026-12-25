use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

use crate::crypto::aes_gcm::ChunkDecryptor;
use crate::crypto::checksum::StreamingChecksum;
use crate::error::{AppError, AppResult};
use crate::transfer::unfinished::was_replaced;

/// The beginning of a file from an earlier try, in a file that stays open from
/// the moment it was read again.
pub struct KeptPart {
    pub path: PathBuf,
    pub file: tokio::fs::File,
    /// So many bytes were read, and this is their checksum.
    pub bytes: u64,
    pub checksum: StreamingChecksum,
}

/// Read up to `most` bytes from here on. Returns how many there were.
pub async fn read_all(
    file: &mut tokio::fs::File,
    most: u64,
) -> AppResult<(u64, StreamingChecksum)> {
    let mut file = file.take(most);
    let mut checksum = StreamingChecksum::new();
    let mut buffer = vec![0; crate::protocol::chunker::CHUNK_SIZE];
    let mut read = 0;
    loop {
        match file.read(&mut buffer).await? {
            0 => return Ok((read, checksum)),
            n => {
                checksum.update(&buffer[..n]);
                read += n as u64;
            }
        }
    }
}

/// Milliseconds that flushing a file of 64 MiB or more takes longer.
static SLOWER: AtomicU64 = AtomicU64::new(0);

/// Make the disk of this process slow at flushing big files (tests only).
#[doc(hidden)]
pub fn set_slow_flush(by: Duration) {
    SLOWER.store(by.as_millis() as u64, Ordering::SeqCst);
}

/// Receives encrypted chunks into an owned same-directory partial file.
pub struct FileReassembler {
    file: Option<tokio::fs::File>,
    target: PathBuf,
    partial: PathBuf,
    /// Somebody else looks after the partial: it stays when this is dropped.
    kept: bool,
    /// Its beginning is from an earlier try and lay on the disk since.
    resumed: bool,
    decryptor: ChunkDecryptor,
    checksum: Option<StreamingChecksum>,
    bytes_written: u64,
}

impl FileReassembler {
    pub async fn new(target: &Path, decryptor: ChunkDecryptor) -> AppResult<Self> {
        let parent = target
            .parent()
            .ok_or_else(|| AppError::Transfer("destination has no parent".into()))?;
        tokio::fs::create_dir_all(parent).await?;
        if tokio::fs::symlink_metadata(target).await.is_ok() {
            return Err(AppError::Transfer(format!(
                "destination already exists: {}",
                target.display()
            )));
        }
        let name = target
            .file_name()
            .ok_or_else(|| AppError::Transfer("invalid destination name".into()))?
            .to_string_lossy();
        let (file, partial) = loop {
            let partial = parent.join(format!(".{name}.{}.part", uuid::Uuid::new_v4()));
            // Opened in one step, without waiting: a transfer that is stopped
            // while it waits here would leave a file that nobody removes.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
            {
                Ok(file) => break (tokio::fs::File::from_std(file), partial),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        Ok(Self::with(target, partial, file, false, decryptor))
    }

    /// Like `new`, with the partial in a place that `transfer/unfinished.rs`
    /// looks after.
    pub fn kept(
        target: &Path,
        (partial, file): (PathBuf, std::fs::File),
        decryptor: ChunkDecryptor,
    ) -> Self {
        let file = tokio::fs::File::from_std(file);
        Self::with(target, partial, file, true, decryptor)
    }

    /// Go on with a kept partial, in the very file that was read again.
    pub async fn go_on(
        target: &Path,
        part: KeptPart,
        decryptor: ChunkDecryptor,
    ) -> AppResult<Self> {
        let mut file = part.file;
        if file.metadata().await?.len() < part.bytes {
            return Err(AppError::Transfer("the kept part got shorter".into()));
        }
        file.set_len(part.bytes).await?;
        file.seek(SeekFrom::Start(part.bytes)).await?;
        let mut this = Self::with(target, part.path, file, true, decryptor);
        this.bytes_written = part.bytes;
        this.checksum = Some(part.checksum);
        this.resumed = true;
        Ok(this)
    }

    /// Whether `check` has to read the whole file again.
    pub fn resumed(&self) -> bool {
        self.resumed
    }

    fn with(
        target: &Path,
        partial: PathBuf,
        file: tokio::fs::File,
        kept: bool,
        decryptor: ChunkDecryptor,
    ) -> Self {
        Self {
            file: Some(file),
            target: target.to_owned(),
            partial,
            kept,
            resumed: false,
            decryptor,
            checksum: Some(StreamingChecksum::new()),
            bytes_written: 0,
        }
    }

    /// Decrypt and write one chunk. Returns the plaintext byte count.
    pub async fn write_chunk(
        &mut self,
        ciphertext: &[u8],
        nonce: &[u8; 12],
        file_index: u32,
        chunk_index: u32,
    ) -> AppResult<usize> {
        let plaintext = self
            .decryptor
            .decrypt_chunk(ciphertext, nonce, file_index, chunk_index)?;
        self.checksum
            .as_mut()
            .ok_or_else(|| AppError::Transfer("file already verified".into()))?
            .update(&plaintext);
        self.file
            .as_mut()
            .ok_or_else(|| AppError::Transfer("file is closed".into()))?
            .write_all(&plaintext)
            .await?;
        self.bytes_written += plaintext.len() as u64;
        Ok(plaintext.len())
    }

    /// Flush, verify size and checksum, then atomically publish without replacing
    /// an existing destination. Dropping on every error removes only our partial.
    pub async fn verify(self, expected: &[u8; 32], expected_size: u64) -> AppResult<()> {
        self.check(expected, expected_size).await?.publish().await
    }

    /// Flush, then verify size and checksum.
    pub async fn check(mut self, expected: &[u8; 32], expected_size: u64) -> AppResult<Verified> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| AppError::Transfer("file is closed".into()))?;
        file.flush().await?;
        file.sync_all().await?;
        let slower = SLOWER.load(Ordering::SeqCst);
        if slower > 0 && expected_size >= 64 << 20 {
            tokio::time::sleep(Duration::from_millis(slower)).await;
        }
        let metadata = file.metadata().await?;
        if metadata.len() != expected_size || self.bytes_written != expected_size {
            return Err(AppError::Transfer(format!(
                "received size mismatch: expected {expected_size}, got {}",
                metadata.len()
            )));
        }
        let actual = self
            .checksum
            .take()
            .ok_or_else(|| AppError::Transfer("file already verified".into()))?
            .finalize();
        if actual != *expected {
            return Err(AppError::ChecksumMismatch(format!(
                "expected {}, got {}",
                hex(&expected[..8]),
                hex(&actual[..8])
            )));
        }
        // Another program could have changed the beginning since it was read. So
        // what counts is what is on the disk now.
        if self.resumed {
            crate::transfer::resume::slow_disk().await;
            file.seek(SeekFrom::Start(0)).await?;
            let (read, now) = read_all(&mut file, u64::MAX).await?;
            if read != expected_size || now.finalize() != *expected {
                let why = "what is on the disk is not what arrived";
                return Err(AppError::ChecksumMismatch(why.into()));
            }
        }
        // It stays open: what gets the real name must be this very file.
        let checked = file.into_std().await;
        Ok(Verified {
            file: self,
            checked,
        })
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }
}

/// A file whose size and checksum were right. Only this can get its real name.
pub struct Verified {
    file: FileReassembler,
    checked: std::fs::File,
}

impl Verified {
    /// Give the file its real name, without replacing one that is there.
    /// A partial that another program replaced gets no name and is not deleted.
    pub async fn publish(self) -> AppResult<()> {
        let Self { mut file, checked } = self;
        if was_replaced(&file.partial, &checked) {
            file.partial.clear();
            let why = "another program replaced the partial file";
            return Err(AppError::Transfer(why.into()));
        }
        tokio::fs::hard_link(&file.partial, &file.target).await?;
        // A swap in the last instant. Only where the partial has a name that
        // others can know, and where the disk was seen to show a second name as
        // the same file: not every disk does.
        if file.kept && was_replaced(&file.target, &checked) {
            file.partial.clear();
            return Err(AppError::Transfer(
                "another program replaced the partial file at the last moment, and its \
                 contents, which nobody checked, have the name of this file now"
                    .into(),
            ));
        }
        let ours = !was_replaced(&file.partial, &checked);
        // Some network drives do not delete a file that is open.
        drop(checked);
        if ours {
            tokio::fs::remove_file(&file.partial).await?;
        }
        file.partial.clear();
        Ok(())
    }
}

impl Drop for FileReassembler {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.kept && !self.partial.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.partial);
        }
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{aes_gcm::ChunkEncryptor, checksum::StreamingChecksum};

    #[tokio::test]
    async fn publishes_only_verified_data_and_preserves_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("output.txt");
        tokio::fs::write(&target, b"keep me").await.unwrap();
        let result = FileReassembler::new(&target, ChunkDecryptor::new(&[1; 32]).unwrap()).await;
        assert!(result.is_err());
        assert_eq!(tokio::fs::read(&target).await.unwrap(), b"keep me");
    }

    #[tokio::test]
    async fn checksum_failure_removes_only_our_partial() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("output.txt");
        let key = [8; 32];
        let mut enc = ChunkEncryptor::new(&key, 0).unwrap();
        let (cipher, nonce) = enc.encrypt_chunk(b"payload").unwrap();
        let mut file = FileReassembler::new(&target, ChunkDecryptor::new(&key).unwrap())
            .await
            .unwrap();
        file.write_chunk(&cipher, &nonce, 0, 0).await.unwrap();
        assert!(file.verify(&[0; 32], 7).await.is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Another program swaps the partial after it was checked, in both places
    /// where a partial can be. What it put there gets no name and stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_partial_that_was_replaced_is_not_published() {
        for kept in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("output.txt");
            let decryptor = ChunkDecryptor::new(&[8; 32]).unwrap();
            let file = if kept {
                let partial = dir.path().join("0.part");
                let made = std::fs::File::create_new(&partial).unwrap();
                FileReassembler::kept(&target, (partial, made), decryptor)
            } else {
                FileReassembler::new(&target, decryptor).await.unwrap()
            };
            let partial = file.partial.clone();
            let empty = StreamingChecksum::new().finalize();
            let verified = file.check(&empty, 0).await.unwrap();
            let theirs = dir.path().join("theirs");
            std::fs::write(&theirs, b"unchecked").unwrap();
            std::fs::rename(&theirs, &partial).unwrap();
            assert!(verified.publish().await.is_err());
            assert!(!target.exists());
            assert_eq!(std::fs::read(&partial).unwrap(), b"unchecked");
        }
    }

    #[tokio::test]
    async fn wrong_size_and_cancel_leave_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("output.txt");
        let key = [9; 32];
        let mut enc = ChunkEncryptor::new(&key, 0).unwrap();
        let (cipher, nonce) = enc.encrypt_chunk(b"payload").unwrap();
        let mut file = FileReassembler::new(&target, ChunkDecryptor::new(&key).unwrap())
            .await
            .unwrap();
        file.write_chunk(&cipher, &nonce, 0, 0).await.unwrap();
        let mut checksum = StreamingChecksum::new();
        checksum.update(b"payload");
        assert!(file.verify(&checksum.finalize(), 8).await.is_err());
        assert!(!target.exists());
        {
            let _cancelled = FileReassembler::new(&target, ChunkDecryptor::new(&key).unwrap())
                .await
                .unwrap();
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn write_setup_failure_leaves_no_partial_or_modified_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent_file = dir.path().join("parent");
        tokio::fs::write(&parent_file, b"keep").await.unwrap();
        let target = parent_file.join("output.txt");
        assert!(
            FileReassembler::new(&target, ChunkDecryptor::new(&[3; 32]).unwrap())
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(parent_file).await.unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
