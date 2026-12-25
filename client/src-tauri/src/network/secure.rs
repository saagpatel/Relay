// Authenticated peer channel (protocol 3.0.0).
//
// Every PeerMessage is MessagePack-encoded and sealed with AES-256-GCM under
// the key for its direction. The nonce is a per-direction counter, so a frame
// that is dropped, replayed, reordered, reflected back to its sender, or
// spliced in from another session fails to open and the transfer aborts.
// Direct QUIC and relay frames carry the same sealed bytes, so the guarantees
// do not depend on which transport the race in send.rs / receive.rs picked.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

use tokio::time::Instant;

use crate::crypto::session_keys::{Role, SessionKeys};
use crate::error::{AppError, AppResult};
use crate::network::transport::{Transport, TransportRecv, TransportSend};
use crate::protocol::messages::PeerMessage;

const FRAME_AAD: &[u8] = b"relay/3.0.0 frame";

/// How long one step of a transfer may take without a sign of life from the
/// other side. 30 seconds in the app; tests shorten it.
const DEFAULT_IDLE_LIMIT: Duration = Duration::from_secs(30);

static IDLE_LIMIT_MS: AtomicU64 = AtomicU64::new(DEFAULT_IDLE_LIMIT.as_millis() as u64);

/// Change the idle limit for every transfer in this process (tests only).
#[doc(hidden)]
pub fn set_idle_limit(limit: Duration) {
    IDLE_LIMIT_MS.store(limit.as_millis() as u64, Ordering::SeqCst);
}

pub fn idle_limit() -> Duration {
    Duration::from_millis(IDLE_LIMIT_MS.load(Ordering::SeqCst))
}

/// How long to wait for the receiver to confirm `bytes` bytes that have left
/// this side. That is more than the idle limit in two cases. What has left may
/// still sit in buffers in front of a slow link: up to 16 MiB, at 32 KiB a
/// second. And the receiver is silent while it flushes a big file to its disk:
/// a second for every 4 MiB, at most ten minutes.
pub fn verify_wait(bytes: u64) -> Duration {
    const MIB: u64 = 1024 * 1024;
    let in_transit = Duration::from_secs(bytes.min(16 * MIB) / (32 * 1024));
    let flushing = Duration::from_secs((bytes / (4 * MIB)).min(600));
    idle_limit() + in_transit + flushing
}

/// How long a receiver waits for the sender's next message: ten times the idle
/// limit. A sender is also silent while its own disk is, for example when a file
/// has to come from cloud storage first, and it has no way to say so.
pub fn source_wait() -> Duration {
    idle_limit() * 10
}

/// How long a sender waits for a person to press Accept: 10 minutes in the app.
pub fn accept_wait() -> Duration {
    idle_limit() * 20
}

/// Run one step with the other side, giving up after the idle limit.
pub async fn within_idle_limit<T>(step: impl Future<Output = AppResult<T>>) -> AppResult<T> {
    within(idle_limit(), step).await
}

/// Run one step with the other side, giving up after `limit`.
pub async fn within<T>(limit: Duration, step: impl Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| AppError::IdleTimeout(limit.as_secs().max(1)))?
}

pub struct SecureChannel<'a> {
    transport: &'a mut Transport,
    sealing: Direction,
    opening: Direction,
}

/// The key and the frame counter of one direction. They only ever move
/// together, whichever half of a channel uses them.
struct Direction {
    key: LessSafeKey,
    seq: u64,
}

impl Direction {
    fn new(key: &[u8; 32]) -> AppResult<Self> {
        Ok(Self {
            key: aead_key(key)?,
            seq: 0,
        })
    }

    fn seal(&mut self, msg: &PeerMessage) -> AppResult<Vec<u8>> {
        let frame = seal_frame(&self.key, self.seq, msg)?;
        self.advance()?;
        Ok(frame)
    }

    fn open(&mut self, frame: Vec<u8>) -> AppResult<PeerMessage> {
        let msg = open_frame(&self.key, self.seq, frame)?;
        self.advance()?;
        Ok(msg)
    }

    fn advance(&mut self) -> AppResult<()> {
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| AppError::Crypto("frame counter exhausted".into()))?;
        Ok(())
    }
}

impl<'a> SecureChannel<'a> {
    pub fn new(transport: &'a mut Transport, keys: &SessionKeys) -> AppResult<Self> {
        Ok(Self {
            transport,
            sealing: Direction::new(&keys.send)?,
            opening: Direction::new(&keys.recv)?,
        })
    }

    /// Derive the directional keys for `role` from the SPAKE2 output and wrap
    /// the transport.
    pub fn from_shared(
        transport: &'a mut Transport,
        shared: &[u8; 32],
        role: Role,
    ) -> AppResult<(Self, SessionKeys)> {
        let keys = SessionKeys::derive(shared, role)?;
        Ok((Self::new(transport, &keys)?, keys))
    }

    /// Send one message, giving up after the idle limit: on a dead network a
    /// full buffer never drains. Neither does it while the receiver's disk takes
    /// nothing, which looks the same from here. An error ends the transfer, so a half-written
    /// frame is never continued.
    pub async fn send(&mut self, msg: &PeerMessage) -> AppResult<()> {
        let frame = self.sealing.seal(msg)?;
        within_idle_limit(self.transport.send_frame(frame)).await
    }

    /// Receive the next message, giving up after the idle limit.
    pub async fn recv(&mut self) -> AppResult<PeerMessage> {
        self.recv_within(idle_limit()).await
    }

    /// Receive the next message, giving up after `limit`. An error ends the
    /// transfer, so a half-read frame is never continued.
    pub async fn recv_within(&mut self, limit: Duration) -> AppResult<PeerMessage> {
        let frame = within(limit, self.transport.recv_frame()).await?;
        self.opening.open(frame)
    }

    /// Borrow sending and receiving separately, to do both at the same time.
    pub(crate) fn split(&mut self) -> (SecureSend<'_>, SecureRecv<'_>) {
        let (transport_send, transport_recv) = self.transport.halves();
        let send = SecureSend {
            transport: transport_send,
            sealing: &mut self.sealing,
        };
        let recv = SecureRecv {
            transport: transport_recv,
            opening: &mut self.opening,
        };
        (send, recv)
    }

    /// Throw away what still arrives until the other side closes or `limit` is
    /// over. Closing at once, with data unread, could cut off our last message.
    pub async fn linger(&mut self, limit: Duration) {
        let discard = async { while self.transport.recv_frame().await.is_ok() {} };
        tokio::time::timeout(limit, discard).await.ok();
    }

    pub async fn finish_send(&mut self) -> AppResult<()> {
        within_idle_limit(self.transport.finish_send()).await
    }
}

/// The sending half of a channel. It has no time limit of its own: the
/// receiving half watches both directions (`recv_until`).
pub(crate) struct SecureSend<'a> {
    transport: TransportSend<'a>,
    sealing: &'a mut Direction,
}

impl SecureSend<'_> {
    pub(crate) async fn send(&mut self, msg: &PeerMessage) -> AppResult<()> {
        let frame = self.sealing.seal(msg)?;
        self.transport.send_frame(frame).await
    }
}

/// The receiving half of a channel.
pub(crate) struct SecureRecv<'a> {
    transport: TransportRecv<'a>,
    opening: &'a mut Direction,
}

impl SecureRecv<'_> {
    /// Receive the next message, or give up at `deadline`. The deadline is asked
    /// again when it passes, so progress in the other direction can move it. The
    /// read itself is never interrupted before that.
    pub(crate) async fn recv_until(
        &mut self,
        deadline: impl Fn() -> Instant,
    ) -> AppResult<PeerMessage> {
        let read = self.transport.recv_frame();
        tokio::pin!(read);
        let frame = loop {
            match tokio::time::timeout_at(deadline(), &mut read).await {
                Ok(frame) => break frame?,
                Err(_) if deadline() > Instant::now() => {}
                Err(_) => return Err(AppError::IdleTimeout(idle_limit().as_secs().max(1))),
            }
        };
        self.opening.open(frame)
    }
}

fn aead_key(bytes: &[u8; 32]) -> AppResult<LessSafeKey> {
    let unbound = UnboundKey::new(&AES_256_GCM, bytes)
        .map_err(|_| AppError::Crypto("failed to create frame key".into()))?;
    Ok(LessSafeKey::new(unbound))
}

fn frame_nonce(seq: u64) -> Nonce {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(nonce)
}

fn seal_frame(key: &LessSafeKey, seq: u64, msg: &PeerMessage) -> AppResult<Vec<u8>> {
    let mut buf =
        rmp_serde::to_vec(msg).map_err(|e| AppError::Serialization(format!("encode: {e}")))?;
    key.seal_in_place_append_tag(frame_nonce(seq), Aad::from(FRAME_AAD), &mut buf)
        .map_err(|_| AppError::Crypto("frame seal failed".into()))?;
    Ok(buf)
}

fn open_frame(key: &LessSafeKey, seq: u64, mut frame: Vec<u8>) -> AppResult<PeerMessage> {
    let plain = key
        .open_in_place(frame_nonce(seq), Aad::from(FRAME_AAD), &mut frame)
        .map_err(|_| {
            AppError::Crypto(
                "peer frame failed authentication (tampered, replayed, reordered or wrong key)"
                    .into(),
            )
        })?;
    rmp_serde::from_slice(plain)
        .map_err(|e| AppError::Serialization(format!("failed to decode message: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(role: Role) -> SessionKeys {
        SessionKeys::derive(&[3u8; 32], role).unwrap()
    }

    #[test]
    fn frames_open_only_in_order_and_direction() {
        let s = keys(Role::Sender);
        let r = keys(Role::Receiver);
        let s_send = aead_key(&s.send).unwrap();
        let s_recv = aead_key(&s.recv).unwrap();
        let r_recv = aead_key(&r.recv).unwrap();

        let f0 = seal_frame(&s_send, 0, &PeerMessage::FileAccept).unwrap();
        let f1 = seal_frame(&s_send, 1, &PeerMessage::TransferComplete).unwrap();

        // in order, right direction
        assert!(matches!(
            open_frame(&r_recv, 0, f0.clone()).unwrap(),
            PeerMessage::FileAccept
        ));
        // replayed or reordered
        assert!(open_frame(&r_recv, 1, f0.clone()).is_err());
        assert!(open_frame(&r_recv, 0, f1.clone()).is_err());
        // reflected back to its sender
        assert!(open_frame(&s_recv, 0, f0.clone()).is_err());
        // tampered
        let mut bad = f1;
        bad[0] ^= 1;
        assert!(open_frame(&r_recv, 1, bad).is_err());
        // another session's key
        let other = SessionKeys::derive(&[4u8; 32], Role::Receiver).unwrap();
        assert!(open_frame(&aead_key(&other.recv).unwrap(), 0, f0).is_err());
    }
}
