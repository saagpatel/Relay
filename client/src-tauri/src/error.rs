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

    #[error(
        "'{0}' is here already from the first try, and the other side would send it again: it \
         changed there, or that side does not go on with broken transfers. Nothing was \
         replaced. Move or rename the one that is here, then try again with a new code."
    )]
    FileAgain(String),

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

    #[error("The connection was lost before the transfer finished.")]
    ConnectionLost,

    #[error("Connection timeout")]
    ConnectionTimeout,

    #[error("Invalid transfer code: {0}")]
    InvalidCode(String),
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
