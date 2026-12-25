//! A middleman between Relay's clients and the signaling server. It ends the
//! WebSocket on both sides and forwards whole messages, so a drop, a repeat or
//! a delay hits a complete relay frame and never splits one. Text messages
//! (signaling) pass untouched; only binary messages (relay frames) are counted
//! and can be faulted, by direction and message number.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async_with_config, connect_async_with_config};
use tokio_util::sync::CancellationToken;

use crate::schedule::{Dir, Kind, Schedule};

/// A fault the middleman actually applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    pub dir: Dir,
    pub msg: u32,
    pub kind: Kind,
}

struct Shared {
    schedule: Schedule,
    seen: [AtomicU32; 2],
    /// Bytes in the messages from the sender to the receiver.
    sent: AtomicU64,
    applied: Mutex<Vec<Applied>>,
    /// Cancelled when the schedule cuts the network.
    cut: CancellationToken,
    /// Set when the schedule silences the network: later frames vanish.
    silent: AtomicBool,
    /// How fast messages leave in each direction, if the link is slow.
    bytes_per_sec: Option<u32>,
}

pub struct Middleman {
    pub addr: SocketAddr,
    shared: Arc<Shared>,
    stop: CancellationToken,
}

impl Middleman {
    /// Listen on a free local port and forward to `upstream` (`ws://host:port`).
    pub async fn start(
        upstream: String,
        schedule: Schedule,
        bytes_per_sec: Option<u32>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            schedule,
            seen: [AtomicU32::new(0), AtomicU32::new(0)],
            sent: AtomicU64::new(0),
            applied: Mutex::new(Vec::new()),
            cut: CancellationToken::new(),
            silent: AtomicBool::new(false),
            bytes_per_sec,
        });
        let stop = CancellationToken::new();
        let (accept_shared, accept_stop) = (shared.clone(), stop.clone());
        tokio::spawn(async move {
            loop {
                let (stream, _) = tokio::select! {
                    r = listener.accept() => match r { Ok(v) => v, Err(_) => break },
                    _ = accept_stop.cancelled() => break,
                };
                // After a cut the "network" stays down.
                if accept_shared.cut.is_cancelled() {
                    drop(stream);
                    continue;
                }
                let (up, sh, st) = (upstream.clone(), accept_shared.clone(), accept_stop.clone());
                tokio::spawn(async move {
                    let _ = handle(stream, up, sh, st).await;
                });
            }
        });
        Ok(Self { addr, shared, stop })
    }

    pub fn url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    /// Faults applied so far, in the order they happened.
    pub fn applied(&self) -> Vec<Applied> {
        self.shared.applied.lock().unwrap().clone()
    }

    /// How many bytes the sender sent so far.
    pub fn sent(&self) -> u64 {
        self.shared.sent.load(Ordering::SeqCst)
    }

    /// Binary messages seen so far in each direction (sender to receiver first).
    pub fn seen(&self) -> [u32; 2] {
        [
            self.shared.seen[0].load(Ordering::SeqCst),
            self.shared.seen[1].load(Ordering::SeqCst),
        ]
    }
}

impl Drop for Middleman {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn config() -> WebSocketConfig {
    // One relay frame plus its length prefix, as the clients allow.
    let limit = relay_lib::protocol::messages::MAX_FRAME_BYTES + 4;
    WebSocketConfig::default()
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit))
}

#[allow(clippy::result_large_err)]
async fn handle(
    stream: TcpStream,
    upstream: String,
    shared: Arc<Shared>,
    stop: CancellationToken,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut path = String::new();
    let down = accept_hdr_async_with_config(
        stream,
        |req: &Request, resp: Response| {
            path = req.uri().to_string();
            Ok(resp)
        },
        Some(config()),
    )
    .await?;
    // The sender opens `/ws`; the receiver joins `/ws/{nameplate}`.
    let dir = if path.trim_end_matches('/') == "/ws" {
        Dir::SenderToReceiver
    } else {
        Dir::ReceiverToSender
    };
    let (up, _) = connect_async_with_config(
        format!("{}{}", upstream.trim_end_matches('/'), path),
        Some(config()),
        false,
    )
    .await?;
    let (down_sink, mut down_rx) = down.split();
    let (up_sink, mut up_rx) = up.split();
    let mut down_tx = Delivery::start(down_sink, shared.bytes_per_sec);
    let mut up_tx = Delivery::start(up_sink, shared.bytes_per_sec);

    // Server to client: everything passes, in order.
    let to_client = {
        let cut = shared.cut.clone();
        let stop = stop.clone();
        async move {
            loop {
                let msg = tokio::select! {
                    m = up_rx.next() => m,
                    _ = cut.cancelled() => None,
                    _ = stop.cancelled() => None,
                };
                match msg {
                    Some(Ok(m)) => {
                        if down_tx.send(m).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    };

    // Client to server: relay frames meet the schedule.
    let to_server = {
        let shared = shared.clone();
        async move {
            loop {
                let msg = tokio::select! {
                    m = down_rx.next() => m,
                    _ = shared.cut.cancelled() => None,
                    _ = stop.cancelled() => None,
                };
                let Some(Ok(msg)) = msg else { break };
                if !matches!(msg, Message::Binary(_)) {
                    if up_tx.send(msg).is_err() {
                        break;
                    }
                    continue;
                }
                let n = shared.seen[dir.index()].fetch_add(1, Ordering::SeqCst);
                if dir == Dir::SenderToReceiver {
                    shared.sent.fetch_add(msg.len() as u64, Ordering::SeqCst);
                }
                if shared.silent.load(Ordering::SeqCst) {
                    continue;
                }
                // A fault counts once it has taken effect, not when it is planned.
                let applied = |kind| {
                    let fault = Applied { dir, msg: n, kind };
                    shared.applied.lock().unwrap().push(fault);
                };
                let fault = shared.schedule.fault_at(dir, n);
                let delivered = match fault {
                    None => up_tx.send(msg),
                    Some(Kind::Drop) => Ok(()),
                    Some(Kind::Silence) => {
                        shared.silent.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                    Some(Kind::Duplicate) => up_tx.send(msg.clone()).and(up_tx.send(msg)),
                    Some(Kind::Delay { ms }) => {
                        tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
                        up_tx.send(msg)
                    }
                    Some(Kind::Cut) => {
                        // Both ends see the connection die, with no close handshake.
                        applied(Kind::Cut);
                        shared.cut.cancel();
                        break;
                    }
                };
                match (delivered, fault) {
                    (Err(()), _) => break,
                    (Ok(()), Some(kind)) => applied(kind),
                    (Ok(()), None) => {}
                }
            }
        }
    };

    // When either direction ends, both end and the sockets drop.
    tokio::select! {
        _ = to_client => {}
        _ = to_server => {}
    }
    Ok(())
}

/// An ordered way into one side of a connection. Messages queue up before a slow
/// link, as in the buffers of a real network.
struct Delivery {
    queue: tokio::sync::mpsc::UnboundedSender<(tokio::time::Instant, Message)>,
    bytes_per_sec: Option<u32>,
    /// When the link has sent everything queued so far.
    free_at: tokio::time::Instant,
}

impl Delivery {
    fn start<S>(mut sink: S, bytes_per_sec: Option<u32>) -> Self
    where
        S: futures_util::Sink<Message> + Unpin + Send + 'static,
    {
        let (queue, mut rx) =
            tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Message)>();
        tokio::spawn(async move {
            while let Some((due, msg)) = rx.recv().await {
                tokio::time::sleep_until(due).await;
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });
        Self {
            queue,
            bytes_per_sec,
            free_at: tokio::time::Instant::now(),
        }
    }

    /// Queue a message; fails once the other side is gone.
    fn send(&mut self, msg: Message) -> Result<(), ()> {
        self.free_at = self.free_at.max(tokio::time::Instant::now());
        if let Some(rate) = self.bytes_per_sec {
            self.free_at += Duration::from_secs_f64(msg.len() as f64 / f64::from(rate));
        }
        self.queue.send((self.free_at, msg)).map_err(|_| ())
    }
}
