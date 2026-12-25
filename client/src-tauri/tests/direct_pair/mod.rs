// A sender and a receiver joined by a local direct connection with a shared
// key, for tests that play one side by hand.
#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use relay_lib::commands::transfer::until_cancelled;
use relay_lib::crypto::aes_gcm::ChunkEncryptor;
use relay_lib::crypto::session_keys::{Role, SessionKeys};
use relay_lib::error::AppResult;
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::secure::SecureChannel;
use relay_lib::network::transport::Transport;
use relay_lib::protocol::messages::{FileInfo, PeerMessage};
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::{receiver, sender};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub const KEY: [u8; 32] = [42; 32];

/// Each side makes its transport inside its own task: the sender opens the
/// stream and the receiver learns of it when the first frame arrives.
pub struct Pair {
    sender_conn: quinn::Connection,
    receiver_conn: quinn::Connection,
    _endpoints: (QuicEndpoint, QuicEndpoint),
}

impl Pair {
    pub async fn new() -> Self {
        let sender = QuicEndpoint::new(0).await.unwrap();
        let receiver = QuicEndpoint::new(0).await.unwrap();
        sender.pin_peer(receiver.cert_fingerprint()).unwrap();
        let port = sender.local_addr().unwrap().port();
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let (sender_conn, receiver_conn) = tokio::join!(
            sender.accept_peer(),
            receiver.connect(addr, sender.cert_fingerprint())
        );
        Pair {
            sender_conn: sender_conn.unwrap(),
            receiver_conn: receiver_conn.unwrap(),
            _endpoints: (sender, receiver),
        }
    }

    pub async fn sender_transport(&self) -> Transport {
        let (send, recv) = self.sender_conn.open_bi().await.unwrap();
        Transport::Direct { send, recv }
    }

    pub async fn receiver_transport(&self) -> Transport {
        let (send, recv) = self.receiver_conn.accept_bi().await.unwrap();
        Transport::Direct { send, recv }
    }

    /// The receiver's end in two parts: a transport that only sends, and the
    /// stream that the sender fills. Dropping the stream stops the sender.
    pub async fn receiver_parts(&self) -> (Transport, quinn::RecvStream) {
        let (send, filled) = self.receiver_conn.accept_bi().await.unwrap();
        let (_, recv) = self.receiver_conn.open_bi().await.unwrap();
        (Transport::Direct { send, recv }, filled)
    }

    /// The app's own sender.
    pub async fn send(&self, files: &[(PathBuf, FileInfo)]) -> AppResult<()> {
        let mut transport = self.sender_transport().await;
        let (paths, infos) = files.iter().cloned().unzip();
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let cancel = CancellationToken::new();
        sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, cancel).await
    }

    /// The app's own receiver; the person accepts after `accept_after`.
    pub async fn receive(&self, into: &Path, accept_after: Duration) -> AppResult<()> {
        let mut transport = self.receiver_transport().await;
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let (accept, accepted) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(accept_after).await;
            let _ = accept.send(true);
        });
        let cancel = CancellationToken::new();
        let into = into.to_path_buf();
        receiver::run_receive("r".into(), into, &mut transport, KEY, tx, accepted, cancel).await
    }
}

impl Pair {
    /// The app's own sender that may go on, and what its screen was told.
    pub async fn send_resuming(
        &self,
        files: &[(PathBuf, FileInfo)],
        resume: bool,
    ) -> (AppResult<()>, Vec<ProgressEvent>) {
        let mut transport = self.sender_transport().await;
        let (paths, infos) = files.iter().cloned().unzip();
        let (tx, mut rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let (cancel, link) = (CancellationToken::new(), &mut transport);
        let sent =
            sender::run_send_resuming("s".into(), paths, infos, link, KEY, tx, cancel, resume)
                .await;
        let events = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        (sent, events)
    }

    /// The app's own receiver with the wish to keep a broken transfer. The
    /// person accepts at once.
    pub async fn receive_keeping(&self, into: &Path, keep: bool) -> AppResult<()> {
        let cancel = CancellationToken::new();
        self.receive_until(into, keep, cancel).await
    }

    /// The same, and `cancel` is the person's Cancel button, as in the app.
    pub async fn receive_until(
        &self,
        into: &Path,
        keep: bool,
        cancel: CancellationToken,
    ) -> AppResult<()> {
        let mut transport = self.receiver_transport().await;
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let (accept, accepted) = oneshot::channel();
        accept.send(true).unwrap();
        let (heard, into) = (cancel.clone(), into.to_path_buf());
        let link = &mut transport;
        let receive =
            receiver::run_receive_keeping("r".into(), into, link, KEY, tx, accepted, heard, keep);
        until_cancelled(cancel, receive).await
    }
}

/// `count` files of `size` bytes in `dir`, each different.
pub fn make_files(dir: &Path, count: usize, size: usize) -> Vec<(PathBuf, FileInfo)> {
    (0..count)
        .map(|i| {
            let info = offered(&format!("file-{i:04}.bin"), size);
            let body: Vec<u8> = (0..size).map(|b| (b * 31 + i * 7) as u8).collect();
            let path = dir.join(&info.name);
            std::fs::write(&path, body).unwrap();
            (path, info)
        })
        .collect()
}

pub fn offered(name: &str, size: usize) -> FileInfo {
    FileInfo {
        name: name.into(),
        size: size as u64,
        relative_path: None,
    }
}

pub fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A sender played by hand: offer `files` and wait for the accept.
pub async fn offer<'a>(
    transport: &'a mut Transport,
    files: Vec<FileInfo>,
) -> (SecureChannel<'a>, SessionKeys) {
    let (channel, keys, answer) = offer_as(CURRENT_PROTOCOL_VERSION, transport, files).await;
    assert!(matches!(answer, PeerMessage::Accepted { .. }), "{answer:?}");
    (channel, keys)
}

/// The same with any version in the offer. Returns the answer as well.
pub async fn offer_as<'a>(
    version: &str,
    transport: &'a mut Transport,
    files: Vec<FileInfo>,
) -> (SecureChannel<'a>, SessionKeys, PeerMessage) {
    let (mut channel, keys) = SecureChannel::from_shared(transport, &KEY, Role::Sender).unwrap();
    let offer = PeerMessage::FileOffer {
        protocol_version: Some(version.to_string()),
        files,
    };
    channel.send(&offer).await.unwrap();
    let answer = channel.recv().await.unwrap();
    (channel, keys, answer)
}

/// The two messages that carry a small file, with a right or wrong checksum.
pub fn small_file(keys: &SessionKeys, index: u16, body: &[u8], good: bool) -> [PeerMessage; 2] {
    let mut encryptor = ChunkEncryptor::new(&keys.chunk, u32::from(index)).unwrap();
    let (data, nonce) = encryptor.encrypt_chunk(body).unwrap();
    let right: [u8; 32] = Sha256::digest(body).into();
    let sha256 = if good { right } else { [0; 32] };
    [
        PeerMessage::FileChunk {
            file_index: index,
            chunk_index: 0,
            data,
            nonce,
        },
        PeerMessage::FileComplete {
            file_index: index,
            sha256,
        },
    ]
}

/// No test may hang: that is one of the things they check.
pub async fn within<T>(secs: u64, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(secs), f)
        .await
        .unwrap_or_else(|_| panic!("not finished after {secs} seconds"))
}
