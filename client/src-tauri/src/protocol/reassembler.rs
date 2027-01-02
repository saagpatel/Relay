use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use crate::crypto::aes_gcm::ChunkDecryptor;
use crate::crypto::checksum::StreamingChecksum;
use crate::error::{AppError, AppResult};
use crate::transfer::unfinished::was_replaced;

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
    /// The partial once more, to tell it from a file that another program put in
    /// its place. Only that very file is published or deleted.
    ours: Option<std::fs::File>,
    target: PathBuf,
    partial: PathBuf,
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
                Ok(file) => break (file, partial),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        };
        let ours = file.try_clone().inspect_err(|_| {
            let _ = std::fs::remove_file(&partial);
        })?;
        Ok(Self {
            file: Some(tokio::fs::File::from_std(file)),
            ours: Some(ours),
            target: target.to_owned(),
            partial,
            decryptor,
            checksum: Some(StreamingChecksum::new()),
            bytes_written: 0,
        })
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
    async fn check(mut self, expected: &[u8; 32], expected_size: u64) -> AppResult<Verified> {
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
        Ok(Verified(self))
    }

    /// Whether another program replaced the file at `path`, which was ours.
    fn was_replaced(&self, path: &Path) -> AppResult<bool> {
        match &self.ours {
            Some(ours) => Ok(was_replaced(path, ours)?),
            None => Err(AppError::Transfer("file is closed".into())),
        }
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// The real name on a disk that gives a file only one (exFAT, FAT). An empty
    /// file claims the name, which fails when it is taken, and the partial then
    /// replaces only that one. No waiting in between: nothing can be dropped halfway.
    /// Two gaps of an instant remain, because macOS refuses a rename that never replaces
    /// (renamex_np with RENAME_EXCL) on these disks: a program that puts its own file in
    /// the place of the empty one just before the rename loses it, and a kill just before
    /// it leaves the empty file.
    fn claim_and_rename(mut self) -> AppResult<()> {
        let claim = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.target)?;
        let untouched = || -> std::io::Result<bool> {
            Ok(!was_replaced(&self.target, &claim)? && claim.metadata()?.len() == 0)
        };
        let renamed = match (untouched(), self.was_replaced(&self.partial)) {
            (Ok(true), Ok(false)) => {
                std::fs::rename(&self.partial, &self.target).map_err(AppError::from)
            }
            (Err(e), _) => Err(e.into()),
            (_, Err(e)) => Err(e),
            _ => Err(AppError::Transfer(
                "another program changed the file while it got its name".into(),
            )),
        };
        if let Err(e) = renamed {
            if matches!(untouched(), Ok(true)) {
                let _ = std::fs::remove_file(&self.target);
            }
            return Err(e);
        }
        self.partial = PathBuf::new(); // it has the real name now
        if self.was_replaced(&self.target)? {
            return Err(AppError::Transfer(
                "another program replaced the file right after it got its name".into(),
            ));
        }
        Ok(())
    }
}

/// Whether the disk refused because it gives no file a second name.
fn has_no_links(error: &std::io::Error) -> bool {
    let code = error.raw_os_error();
    if cfg!(target_os = "macos") {
        matches!(code, Some(45 | 102)) // ENOTSUP, EOPNOTSUPP
    } else if cfg!(target_os = "linux") {
        matches!(code, Some(1 | 95)) // EPERM, as vfat and exfat say it, and EOPNOTSUPP
    } else {
        false // files cannot be told apart there, so a claim could not be checked
    }
}

/// A file whose size and checksum were right. Only this can get its real name.
struct Verified(FileReassembler);

impl Verified {
    /// Give the file its real name, without replacing one that is there.
    /// A partial that another program replaced gets no name and is not deleted.
    async fn publish(self) -> AppResult<()> {
        if self.0.was_replaced(&self.0.partial)? {
            let why = "another program replaced the partial file";
            return Err(AppError::Transfer(why.into()));
        }
        self.link().await
    }

    async fn link(self) -> AppResult<()> {
        let Self(mut file) = self;
        match tokio::fs::hard_link(&file.partial, &file.target).await {
            Err(e) if has_no_links(&e) => return file.claim_and_rename(),
            linked => linked?,
        }
        if !file.was_replaced(&file.partial)? {
            // Some network drives do not delete a file that is open.
            file.ours = None;
            let partial = std::mem::take(&mut file.partial);
            tokio::fs::remove_file(partial).await?;
        } else if file.was_replaced(&file.target)? {
            // Asked only now: some disks never show two names as one file.
            return Err(AppError::Transfer(
                "another program replaced the partial file at the last moment, and its \
                 contents, which nobody checked, have the name of this file now"
                    .into(),
            ));
        }
        Ok(())
    }
}

impl Drop for FileReassembler {
    fn drop(&mut self) {
        if self.partial.as_os_str().is_empty() {
            return;
        }
        // What is not ours, or cannot be looked at, stays.
        let ours = matches!(self.was_replaced(&self.partial), Ok(false));
        drop(self.file.take());
        drop(self.ours.take());
        if ours {
            let _ = std::fs::remove_file(&self.partial);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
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

    /// Another program puts its own file in the place of a partial.
    #[cfg(unix)]
    async fn swapped(dir: &Path) -> FileReassembler {
        let decryptor = ChunkDecryptor::new(&[8; 32]).unwrap();
        let file = FileReassembler::new(&dir.join("output.txt"), decryptor)
            .await
            .unwrap();
        let theirs = dir.join("theirs");
        std::fs::write(&theirs, b"unchecked").unwrap();
        std::fs::rename(&theirs, &file.partial).unwrap();
        file
    }

    /// Swapped before the look, or between the look and the name. It is never
    /// reported as saved, and what the other program put there stays.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_partial_that_was_replaced_is_not_reported_as_saved() {
        for after_the_look in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let file = swapped(dir.path()).await;
            let (partial, target) = (file.partial.clone(), file.target.clone());
            let empty = StreamingChecksum::new().finalize();
            let verified = file.check(&empty, 0).await.unwrap();
            let published = if after_the_look {
                verified.link().await
            } else {
                verified.publish().await
            };
            assert!(published.is_err());
            assert_eq!(target.exists(), after_the_look);
            assert_eq!(std::fs::read(&partial).unwrap(), b"unchecked");
        }
    }

    /// A file of seven bytes that has fully arrived, and its checksum. Written past the
    /// decryption, which is not what these tests are about.
    async fn received(dir: &Path) -> (FileReassembler, [u8; 32]) {
        let decryptor = ChunkDecryptor::new(&[8; 32]).unwrap();
        let mut file = FileReassembler::new(&dir.join("output.txt"), decryptor)
            .await
            .unwrap();
        let open = file.file.as_mut().unwrap();
        open.write_all(b"payload").await.unwrap();
        file.checksum.as_mut().unwrap().update(b"payload");
        file.bytes_written = 7;
        let mut checksum = StreamingChecksum::new();
        checksum.update(b"payload");
        (file, checksum.finalize())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_second_names_the_file_gets_its_name_and_a_taken_name_stays() {
        for taken in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (file, sum) = received(dir.path()).await;
            let Verified(file) = file.check(&sum, 7).await.unwrap();
            let target = file.target.clone();
            if taken {
                std::fs::write(&target, b"keep me").unwrap();
            }
            assert_eq!(file.claim_and_rename().is_err(), taken);
            let expected: &[u8] = if taken { b"keep me" } else { b"payload" };
            assert_eq!(std::fs::read(&target).unwrap(), expected);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_second_names_a_replaced_partial_gets_no_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = swapped(dir.path()).await;
        let (partial, target) = (file.partial.clone(), file.target.clone());
        assert!(file.claim_and_rename().is_err());
        assert!(!target.exists());
        assert_eq!(std::fs::read(&partial).unwrap(), b"unchecked");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn only_a_disk_without_second_names_takes_the_other_way() {
        let os = std::io::Error::from_raw_os_error;
        let code = if cfg!(target_os = "macos") { 45 } else { 1 };
        assert!(has_no_links(&os(code)));
        for other in [2, 13, 17, 28] {
            assert!(!has_no_links(&os(other))); // missing, no right, taken, disk full
        }
    }

    /// By hand, with a folder on an exFAT or FAT disk in RELAY_STICK.
    #[tokio::test]
    #[ignore = "needs a disk without hard links"]
    async fn saves_to_a_stick() {
        let stick = std::env::var("RELAY_STICK").expect("RELAY_STICK names a folder there");
        let dir = tempfile::tempdir_in(stick).unwrap();
        let (probe, second) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&probe, b"").unwrap();
        assert!(has_no_links(
            &std::fs::hard_link(&probe, &second).unwrap_err()
        ));
        std::fs::remove_file(&probe).unwrap();
        for taken in [false, true] {
            let (file, sum) = received(dir.path()).await;
            let target = file.target.clone();
            if taken {
                std::fs::write(&target, b"keep me").unwrap();
            }
            assert_eq!(file.verify(&sum, 7).await.is_err(), taken);
            let expected: &[u8] = if taken { b"keep me" } else { b"payload" };
            assert_eq!(std::fs::read(&target).unwrap(), expected);
            std::fs::remove_file(&target).unwrap();
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    /// After a cancel, a lost connection or a wrong checksum.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_our_own_partial_is_deleted() {
        for checked in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let file = swapped(dir.path()).await;
            let partial = file.partial.clone();
            if checked {
                assert!(file.verify(&[0; 32], 0).await.is_err());
            } else {
                drop(file);
            }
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
