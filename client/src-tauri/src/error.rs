use thiserror::Error;

#[derive(Error, Debug)]
pub enum AppError {
    #[error("Crypto error: {0}")]
    Crypto(String),

    #[error("Network error: {0}")]
    Network(String),

    #[error("Transfer error: {0}")]
    Transfer(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("Session expired")]
    SessionExpired,

    #[error("Transfer cancelled")]
    Cancelled,

    #[error("Peer rejected transfer")]
    PeerRejected,

    #[error("Checksum mismatch for file: {0}")]
    ChecksumMismatch(String),

    #[error("'{name}' was not saved: {why}")]
    FileNotSaved { name: String, why: String },

    #[error("Code already in use")]
    CodeInUse,

    #[error(
        "Post-quantum lock required, and no direct connection with it could be made. \
         Either the other copy is older, this network blocks direct connections, or \
         the other side left. \
         Nothing was sent and the relay was not used. Update the other copy, try a \
         network that allows direct connections, or turn off \"Require post-quantum \
         lock\" in Settings."
    )]
    PostQuantumRequired,

    #[error("The other side went silent for {0} seconds, so the transfer stopped.")]
    IdleTimeout(u64),

    #[error("No answer came from the other side in time, so the transfer stopped.")]
    NoAnswer,

    #[error("The sender stopped: {0}")]
    SenderStopped(String),

    #[error("The connection was lost before the transfer finished.")]
    ConnectionLost,

    #[error("Connection timeout")]
    ConnectionTimeout,

    #[error("Invalid transfer code: {0}")]
    InvalidCode(String),
}

impl AppError {
    /// What the log says about an error. The full text can hold words of the server, of the other
    /// side or of a library, and those can name an address. The window shows the full text.
    pub fn kind(&self) -> String {
        let kind = match self {
            Self::Crypto(_) => "crypto error",
            Self::Network(_) => "network error",
            Self::Transfer(_) => "transfer error",
            // The words of the standard library for this kind, without a path.
            Self::Io(e) => return format!("file error: {}", e.kind()),
            Self::Serialization(_) => "serialization error",
            Self::WebSocket(_) => "signaling or relay error",
            Self::SessionExpired => "session expired",
            Self::Cancelled => "cancelled",
            Self::PeerRejected => "rejected by the other side",
            Self::ChecksumMismatch(_) => "checksum mismatch",
            Self::FileNotSaved { .. } => "a file was not saved",
            Self::CodeInUse => "code already in use",
            Self::PostQuantumRequired => "post-quantum lock required",
            Self::IdleTimeout(_) => "the other side went silent",
            Self::NoAnswer => "no answer from the other side",
            Self::SenderStopped(_) => "stopped by the sender",
            Self::ConnectionLost => "connection lost",
            Self::ConnectionTimeout => "timed out",
            Self::InvalidCode(_) => "invalid code",
        };
        kind.into()
    }
}

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_tells_file_errors_apart_but_not_what_they_say() {
        use std::io::{Error, ErrorKind};
        let full = AppError::Io(Error::new(ErrorKind::StorageFull, "198.51.100.7"));
        let forbidden = AppError::Io(Error::new(ErrorKind::PermissionDenied, "198.51.100.7"));
        assert_eq!(full.kind(), "file error: no storage space");
        assert_eq!(forbidden.kind(), "file error: permission denied");
    }
}
