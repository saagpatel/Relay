use quinn::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// All messages exchanged between peers over QUIC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PeerMessage {
    /// Sender → Receiver: here's what I want to send.
    FileOffer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_version: Option<String>,
        files: Vec<FileInfo>,
    },

    /// Receiver → Sender: I accept the transfer.
    FileAccept,

    /// Receiver → Sender: I accept the transfer. Only for a sender whose offer
    /// said 3.0.1 or later; `body` is an `AcceptBody`.
    Accepted {
        #[serde(with = "serde_bytes")]
        body: Vec<u8>,
    },

    /// Receiver → Sender: I decline the transfer.
    FileDecline,

    /// Sender → Receiver: one encrypted chunk of file data.
    FileChunk {
        file_index: u16,
        chunk_index: u32,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
        nonce: [u8; 12],
    },

    /// Sender → Receiver: my answer to the resume point of this file, before
    /// anything else about it. Taken: what you have is the beginning of my file,
    /// I go on behind it. Not taken: I start the file from the beginning. Only
    /// for a receiver that sent a resume point.
    FileResume { file_index: u16, taken: bool },

    /// Either way: I am still here, reading my own disk. A receiver sends it only
    /// after a 3.0.1 offer, a sender only after a resume point.
    Working,

    /// Sender → Receiver: file transfer complete, verify checksum.
    FileComplete { file_index: u16, sha256: [u8; 32] },

    /// Receiver → Sender: checksum verified.
    FileVerified { file_index: u16 },

    /// Either → Either: all files transferred successfully.
    TransferComplete,

    /// Either → Either: cancel the transfer.
    Cancel { reason: String },
}

/// What a receiver says when it accepts. Peer messages are arrays, and a peer
/// refuses an array that is longer than it knows. This is a map with names
/// instead: a field that is missing has its default, and one that is unknown is
/// ignored, so fields can be added without another message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcceptBody {
    pub protocol_version: String,
    /// What the receiver still has of an earlier try.
    pub resume: Vec<ResumePoint>,
}

/// The beginning of a file that the receiver has already: whole chunks, or the
/// whole file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumePoint {
    pub file_index: u16,
    pub bytes: u64,
    /// SHA-256 of exactly these bytes.
    pub sha256: [u8; 32],
}

impl AcceptBody {
    pub fn to_message(&self) -> AppResult<PeerMessage> {
        let body = rmp_serde::to_vec_named(self)
            .map_err(|e| AppError::Serialization(format!("encode accept: {e}")))?;
        Ok(PeerMessage::Accepted { body })
    }

    pub fn from_bytes(body: &[u8]) -> AppResult<Self> {
        rmp_serde::from_slice(body)
            .map_err(|e| AppError::Serialization(format!("decode accept: {e}")))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    /// Relative path within a folder transfer.
    pub relative_path: Option<String>,
}

/// Largest frame either peer accepts. Frames are buffered before they are
/// authenticated, so this bounds what an unauthenticated party can make a peer
/// allocate. The largest honest frames are a sealed 256 KiB chunk and an offer
/// whose names and paths are capped at 1 MiB (sender.rs / receiver.rs), both
/// well under 4 MiB.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// The reason in a peer's `Cancel`, cut to a length that fits on the screen.
pub fn short_reason(reason: &str) -> String {
    reason.chars().take(200).collect()
}

/// Read one length-prefixed frame (a sealed PeerMessage) from a QUIC stream.
pub async fn read_frame(stream: &mut RecvStream) -> AppResult<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| lost("read message length", e))?;

    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(AppError::Transfer(format!(
            "message too large: {len} bytes"
        )));
    }

    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|e| lost("read message payload", e))?;
    Ok(payload)
}

/// Write one length-prefixed frame to a QUIC stream.
pub async fn write_frame(stream: &mut SendStream, frame: &[u8]) -> AppResult<()> {
    let len =
        u32::try_from(frame.len()).map_err(|_| AppError::Transfer("frame too large".into()))?;
    stream
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| lost("write message length", e))?;
    stream
        .write_all(frame)
        .await
        .map_err(|e| lost("write message payload", e))?;
    Ok(())
}

/// The connection is gone. The log keeps the detail; people get one clear line.
fn lost(step: &str, e: impl std::fmt::Display) -> AppError {
    tracing::debug!("failed to {step}: {e}");
    AppError::ConnectionLost
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accept_takes_fields_it_does_not_know_and_misses_none() {
        #[derive(Serialize)]
        struct Later {
            something_new: Vec<u32>,
            protocol_version: String,
        }
        let later = Later {
            something_new: vec![1, 2],
            protocol_version: "3.0.7".into(),
        };
        let read = AcceptBody::from_bytes(&rmp_serde::to_vec_named(&later).unwrap()).unwrap();
        assert_eq!(read.protocol_version, "3.0.7");
        // An empty map: every field has its default.
        assert_eq!(
            AcceptBody::from_bytes(&[0x80]).unwrap(),
            AcceptBody::default()
        );
        assert!(AcceptBody::from_bytes(b"\xc1").is_err());
    }

    #[test]
    fn test_serialize_deserialize_all_variants() {
        let messages = vec![
            PeerMessage::FileOffer {
                protocol_version: Some("3.0.0".into()),
                files: vec![FileInfo {
                    name: "test.txt".into(),
                    size: 1024,
                    relative_path: None,
                }],
            },
            PeerMessage::FileAccept,
            AcceptBody::default().to_message().unwrap(),
            PeerMessage::FileDecline,
            PeerMessage::FileResume {
                file_index: 3,
                taken: true,
            },
            PeerMessage::Working,
            PeerMessage::FileChunk {
                file_index: 0,
                chunk_index: 42,
                data: vec![1, 2, 3, 4],
                nonce: [0u8; 12],
            },
            PeerMessage::FileComplete {
                file_index: 0,
                sha256: [0xAB; 32],
            },
            PeerMessage::FileVerified { file_index: 0 },
            PeerMessage::TransferComplete,
            PeerMessage::Cancel {
                reason: "test".into(),
            },
        ];

        for msg in &messages {
            let encoded = rmp_serde::to_vec(msg).unwrap();
            let decoded: PeerMessage = rmp_serde::from_slice(&encoded).unwrap();
            // Just verify it doesn't panic — we can't easily PartialEq an enum with Vec<u8>
            let re_encoded = rmp_serde::to_vec(&decoded).unwrap();
            assert_eq!(encoded, re_encoded, "roundtrip failed for {msg:?}");
        }
    }
}
