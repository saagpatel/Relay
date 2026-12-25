use std::path::Path;

use tokio::io::AsyncReadExt;

use crate::crypto::aes_gcm::ChunkEncryptor;
use crate::crypto::checksum::StreamingChecksum;
use crate::error::AppResult;

/// Chunk size: 256KB
pub const CHUNK_SIZE: usize = 256 * 1024;

/// How many chunks hold this many bytes. Both sides count from here when they
/// go on with a file.
pub fn chunks_in(bytes: u64) -> AppResult<u32> {
    u32::try_from(bytes.div_ceil(CHUNK_SIZE as u64))
        .map_err(|_| crate::error::AppError::Transfer("too many chunks in file".into()))
}

/// Reads a file in chunks, encrypts each chunk, and computes a SHA-256 checksum.
pub struct FileChunker {
    file: tokio::fs::File,
    encryptor: ChunkEncryptor,
    checksum: StreamingChecksum,
    chunk_index: u32,
    buf: Vec<u8>,
}

impl FileChunker {
    pub async fn new(path: &Path, encryptor: ChunkEncryptor) -> AppResult<Self> {
        let file = tokio::fs::File::open(path).await?;
        Ok(Self {
            file,
            encryptor,
            checksum: StreamingChecksum::new(),
            chunk_index: 0,
            buf: vec![0u8; CHUNK_SIZE],
        })
    }

    /// Read up to `most` bytes that the other side has already, for the checksum
    /// only. Returns how many there were.
    pub async fn skip(&mut self, most: u64) -> AppResult<u64> {
        let most = usize::try_from(most).map_or(CHUNK_SIZE, |m| m.min(CHUNK_SIZE));
        let n = self.file.read(&mut self.buf[..most]).await?;
        self.checksum.update(&self.buf[..n]);
        Ok(n as u64)
    }

    /// The checksum of what was read so far.
    pub fn so_far(&self) -> [u8; 32] {
        self.checksum.so_far()
    }

    /// The next chunk to send is the one after these `bytes`.
    pub fn go_on_after(&mut self, bytes: u64) -> AppResult<()> {
        self.chunk_index = chunks_in(bytes)?;
        self.encryptor.start_at(self.chunk_index)
    }

    /// Read the next chunk, encrypt it.
    /// Returns `None` when the file is fully read.
    /// Returns `Some((encrypted_data, nonce, chunk_index))`.
    pub async fn next_chunk(&mut self) -> AppResult<Option<(Vec<u8>, [u8; 12], u32)>> {
        let bytes_read = self.file.read(&mut self.buf).await?;
        if bytes_read == 0 {
            return Ok(None);
        }

        let plaintext = &self.buf[..bytes_read];

        // Update checksum with plaintext before encryption
        self.checksum.update(plaintext);

        // Encrypt
        let (ciphertext, nonce) = self.encryptor.encrypt_chunk(plaintext)?;

        let index = self.chunk_index;
        self.chunk_index += 1;

        Ok(Some((ciphertext, nonce, index)))
    }

    /// Finalize and return the SHA-256 checksum of the original (plaintext) file.
    pub fn finalize(self) -> [u8; 32] {
        self.checksum.finalize()
    }
}
