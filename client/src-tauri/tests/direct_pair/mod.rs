// A sender and a receiver joined by a local direct connection with a shared key.
#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use relay_lib::error::AppResult;
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::transport::Transport;
use relay_lib::protocol::messages::FileInfo;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::{receiver, sender};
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

/// No test may hang: that is one of the things they check.
pub async fn within<T>(secs: u64, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(secs), f)
        .await
        .unwrap_or_else(|_| panic!("not finished after {secs} seconds"))
}
