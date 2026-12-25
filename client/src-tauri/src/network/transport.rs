// Transport abstraction — wraps either a direct QUIC stream or a relayed WebSocket connection.
//
// Both sender and receiver pipelines use `Transport` instead of raw QUIC streams,
// allowing seamless fallback from direct QUIC to relay mode.

use crate::error::{AppError, AppResult};
use crate::network::relay::{self, RelayRecv, RelaySend, RelayStream};
use crate::protocol::messages::{read_frame, write_frame};

use quinn::{RecvStream, SendStream};

/// Which routes a transfer may use. `RelayOnly` skips the direct attempt on
/// both sides so tests can exercise the relayed path alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Route {
    /// Try the direct QUIC connection first, fall back to the relay.
    #[default]
    Auto,
    /// Go straight to the relay.
    RelayOnly,
}

/// A bidirectional transport for exchanging PeerMessages.
pub enum Transport {
    /// Direct QUIC connection (LAN or public IP).
    Direct { send: SendStream, recv: RecvStream },
    /// Relayed through the signaling server's WebSocket.
    Relayed { ws: Box<RelayStream> },
}

impl Transport {
    /// Send one sealed frame. Callers go through `network::secure::SecureChannel`;
    /// nothing is ever sent unauthenticated.
    pub(crate) async fn send_frame(&mut self, frame: Vec<u8>) -> AppResult<()> {
        match self {
            Transport::Direct { send, .. } => write_frame(send, &frame).await,
            Transport::Relayed { ws } => ws.send_frame(frame).await,
        }
    }

    /// Receive one sealed frame.
    pub(crate) async fn recv_frame(&mut self) -> AppResult<Vec<u8>> {
        match self {
            Transport::Direct { recv, .. } => read_frame(recv).await,
            Transport::Relayed { ws } => ws.recv_frame().await,
        }
    }

    /// Signal that we're done sending (QUIC finish / WebSocket close).
    pub async fn finish_send(&mut self) -> AppResult<()> {
        match self {
            Transport::Direct { send, .. } => {
                send.finish()
                    .map_err(|e| AppError::Network(format!("failed to finish stream: {e}")))?;
                Ok(())
            }
            Transport::Relayed { ws } => ws.close().await,
        }
    }

    /// Borrow sending and receiving separately, so that waiting for a reply
    /// never interrupts a frame that is half sent, or the other way round.
    pub(crate) fn halves(&mut self) -> (TransportSend<'_>, TransportRecv<'_>) {
        match self {
            Transport::Direct { send, recv } => {
                (TransportSend::Direct(send), TransportRecv::Direct(recv))
            }
            Transport::Relayed { ws } => {
                let (send, recv) = ws.halves();
                (TransportSend::Relayed(send), TransportRecv::Relayed(recv))
            }
        }
    }
}

/// The sending half of a transport.
pub(crate) enum TransportSend<'a> {
    Direct(&'a mut SendStream),
    Relayed(RelaySend<'a>),
}

/// The receiving half of a transport.
pub(crate) enum TransportRecv<'a> {
    Direct(&'a mut RecvStream),
    Relayed(RelayRecv<'a>),
}

impl TransportSend<'_> {
    pub(crate) async fn send_frame(&mut self, frame: Vec<u8>) -> AppResult<()> {
        match self {
            TransportSend::Direct(send) => write_frame(send, &frame).await,
            TransportSend::Relayed(sink) => relay::send_to(sink, frame).await,
        }
    }
}

impl TransportRecv<'_> {
    pub(crate) async fn recv_frame(&mut self) -> AppResult<Vec<u8>> {
        match self {
            TransportRecv::Direct(recv) => read_frame(recv).await,
            TransportRecv::Relayed(stream) => relay::recv_from(stream).await,
        }
    }
}
