// The whole send and receive flow, over the real signaling server and real
// QUIC, checking which lock each side reports and that "Require post-quantum
// lock" refuses an older peer without falling back to the relay.
//
// An older peer is Relay's own endpoint restricted to X25519
// (`KxPolicy::ClassicalOnly`). Needs the Go signaling server.
//
// The last tests cancel start_send and start_receive while the other side is silent.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::prelude::*;
use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use relay_lib::commands::connect_homes::{set_connect_homes, SettingFolder};
use relay_lib::commands::lock_rule::{
    get_require_post_quantum, set_require_post_quantum, RuleFolder,
};
use relay_lib::commands::receive::{run_receive_with_signaling, start_receive};
use relay_lib::commands::send::{run_send_with_signaling, start_send};
use relay_lib::commands::transfer::{cancel_transfer, create_stores, SessionStore};
use relay_lib::crypto::spake::KeyExchange;
use relay_lib::error::AppError;
use relay_lib::network::lock::{KeyLock, KxPolicy};
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::relay::RelayStream;
use relay_lib::network::signaling::SignalingClient;
use relay_lib::network::transport::Transport;
use relay_lib::protocol::messages::FileInfo;
use relay_lib::transfer::code::TransferCode;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::receiver::run_receive;
use relay_lib::transfer::sender::run_send;
use sha2::{Digest, Sha256};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{Listener, Manager};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{tungstenite::Message, MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

fn server_binary() -> PathBuf {
    let server_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("server");
    let built = server_dir.join("relay-server");
    let ok = Command::new("go")
        .args(["build", "-o", "relay-server", "."])
        .current_dir(&server_dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && built.exists() {
        return built;
    }
    if let Ok(path) = std::env::var("RELAY_SERVER_BIN") {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }
    assert!(built.exists(), "Go signaling server could not be built");
    built
}

struct TestServer {
    child: Child,
    url: String,
}

impl TestServer {
    fn start() -> Self {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("127.0.0.1:{}", probe.local_addr().unwrap().port());
        drop(probe);
        let child = Command::new(server_binary())
            .args(["-addr", &addr, "-session-ttl", "30s"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("failed to start signaling server");
        std::thread::sleep(Duration::from_millis(500));
        Self {
            child,
            url: format!("ws://{addr}"),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Collects log lines so a test can check what Relay wrote.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogCapture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    fn count(&self, line: &str) -> usize {
        self.text().matches(line).count()
    }

    /// Both ends and the server are at IPv4 addresses here.
    fn assert_no_address(&self) {
        for line in self.text().lines() {
            let mut words = line.split(|c: char| !(c.is_ascii_digit() || c == '.'));
            let found = words.any(|word| word.parse::<std::net::Ipv4Addr>().is_ok());
            assert!(!found, "{line}");
        }
    }
}

/// Route Relay's logs into a buffer (and stderr, for `--nocapture`) for the
/// length of one test. Tests run on a current-thread runtime, so the
/// thread-local default covers every task they spawn.
fn capture_logs() -> (LogCapture, tracing::subscriber::DefaultGuard) {
    let capture = LogCapture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(relay_lib::log_filter())
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (capture, tracing::subscriber::set_default(subscriber))
}

/// Deterministic stand-in for a photo: a JPEG header, then pseudo-random bytes.
fn photo_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0];
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

fn sha256_hex(path: &Path) -> String {
    let digest = Sha256::digest(std::fs::read(path).unwrap());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

struct Outcome {
    sender: Result<(), AppError>,
    receiver: Result<(), AppError>,
    sender_events: Vec<ProgressEvent>,
    receiver_events: Vec<ProgressEvent>,
    sent_sha256: String,
    /// SHA-256 of the received copy, when one arrived.
    received_sha256: Option<String>,
    /// How long both sides took to finish (or give up).
    elapsed: Duration,
}

impl Outcome {
    fn connection(events: &[ProgressEvent]) -> Option<(String, KeyLock)> {
        events.iter().find_map(|e| match e {
            ProgressEvent::ConnectionTypeChanged {
                connection_type,
                lock,
                ..
            } => Some((connection_type.clone(), *lock)),
            _ => None,
        })
    }

    fn sender_connection(&self) -> Option<(String, KeyLock)> {
        Self::connection(&self.sender_events)
    }

    fn receiver_connection(&self) -> Option<(String, KeyLock)> {
        Self::connection(&self.receiver_events)
    }

    fn completed(events: &[ProgressEvent]) -> bool {
        events
            .iter()
            .any(|e| matches!(e, ProgressEvent::TransferComplete { .. }))
    }
}

/// Send a 2 MiB "photo" through the real flow. The sender registers
/// `register_port` instead of its real port when given, so a direct
/// connection cannot succeed.
async fn run_flow(
    sender_policy: KxPolicy,
    receiver_policy: KxPolicy,
    unreachable_sender: bool,
) -> Outcome {
    let started = std::time::Instant::now();
    let receiver_quic = QuicEndpoint::with_policy(0, receiver_policy).await.unwrap();
    let server = TestServer::start();
    let work = tempfile::tempdir().unwrap();
    let photo = work.path().join("photo.jpg");
    std::fs::write(&photo, photo_bytes(2 * 1024 * 1024)).unwrap();
    let recv_dir = tempfile::tempdir().unwrap();

    // Set up the sender as start_send does.
    let quic = QuicEndpoint::with_policy(0, sender_policy).await.unwrap();
    let port = if unreachable_sender {
        1
    } else {
        quic.local_addr().unwrap().port()
    };
    let register_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
    signaling
        .register("sender", Some(register_addr))
        .await
        .unwrap();
    let nameplate = signaling.wait_for_allocation().await.unwrap();
    let code = TransferCode::generate(nameplate).to_code_string();

    let (send_tx, mut send_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let (recv_tx, mut recv_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let (accept_tx, accept_rx) = oneshot::channel::<bool>();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = accept_tx.send(true);
    });

    let send_code = code.clone();
    let send_photo = photo.clone();
    let sender = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_secs(60),
            run_send_with_signaling(
                vec![send_photo],
                quic,
                &send_code,
                signaling,
                ("send-session".into(), send_tx),
                CancellationToken::new(),
            ),
        )
        .await
        .unwrap_or(Err(AppError::ConnectionTimeout))
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    let url = server.url.clone();
    let recv_path = recv_dir.path().to_path_buf();
    let receiver = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_secs(60),
            run_receive_with_signaling(
                "receive-session".into(),
                recv_path,
                &code,
                &url,
                recv_tx,
                accept_rx,
                CancellationToken::new(),
                receiver_quic,
            ),
        )
        .await
        .unwrap_or(Err(AppError::ConnectionTimeout))
    });

    let (sender, receiver) = tokio::join!(sender, receiver);
    let mut sender_events = Vec::new();
    while let Ok(e) = send_rx.try_recv() {
        sender_events.push(e);
    }
    let mut receiver_events = Vec::new();
    while let Ok(e) = recv_rx.try_recv() {
        receiver_events.push(e);
    }
    let received = recv_dir.path().join("photo.jpg");
    Outcome {
        sender: sender.unwrap(),
        receiver: receiver.unwrap(),
        sender_events,
        receiver_events,
        sent_sha256: sha256_hex(&photo),
        received_sha256: received.exists().then(|| sha256_hex(&received)),
        elapsed: started.elapsed(),
    }
}

fn direct(lock: KeyLock) -> Option<(String, KeyLock)> {
    Some(("direct".to_string(), lock))
}

/// Two current copies: the photo arrives byte for byte, both screens are told
/// "Direct, post-quantum lock", and the log says the same.
#[tokio::test]
async fn photo_over_the_new_lock_matches_and_is_named() {
    let (logs, _guard) = capture_logs();
    let out = run_flow(KxPolicy::Preferred, KxPolicy::Preferred, false).await;
    out.sender.as_ref().unwrap();
    out.receiver.as_ref().unwrap();
    assert_eq!(out.sender_connection(), direct(KeyLock::PostQuantum));
    assert_eq!(out.receiver_connection(), direct(KeyLock::PostQuantum));
    assert_eq!(
        out.received_sha256.as_deref(),
        Some(out.sent_sha256.as_str())
    );
    let text = logs.text();
    assert!(
        text.contains("send: connection lock: Direct, post-quantum lock"),
        "{text}"
    );
    assert!(
        text.contains("receive: connection lock: Direct, post-quantum lock"),
        "{text}"
    );
    logs.assert_no_address();
    eprintln!("photo sha256 {} (sent and received)", out.sent_sha256);
}

/// With "Require post-quantum lock" on at both ends the same transfer works.
#[tokio::test]
async fn photo_with_both_ends_requiring_the_new_lock() {
    let out = run_flow(KxPolicy::PostQuantumOnly, KxPolicy::PostQuantumOnly, false).await;
    out.sender.as_ref().unwrap();
    out.receiver.as_ref().unwrap();
    assert_eq!(out.sender_connection(), direct(KeyLock::PostQuantum));
    assert_eq!(out.receiver_connection(), direct(KeyLock::PostQuantum));
    assert_eq!(
        out.received_sha256.as_deref(),
        Some(out.sent_sha256.as_str())
    );
}

/// An older sender: connects, says "Direct, older lock", and never claims the
/// new one.
#[tokio::test]
async fn older_sender_is_named_the_older_lock() {
    let (logs, _guard) = capture_logs();
    let out = run_flow(KxPolicy::ClassicalOnly, KxPolicy::Preferred, false).await;
    out.sender.as_ref().unwrap();
    out.receiver.as_ref().unwrap();
    assert_eq!(out.sender_connection(), direct(KeyLock::Classical));
    assert_eq!(out.receiver_connection(), direct(KeyLock::Classical));
    assert_eq!(
        out.received_sha256.as_deref(),
        Some(out.sent_sha256.as_str())
    );
    assert!(logs.text().contains("connection lock: Direct, older lock"));
    assert!(!logs.text().contains("post-quantum lock"));
}

/// An older receiver paired with a current sender connects the older way.
#[tokio::test]
async fn older_receiver_is_named_the_older_lock() {
    let out = run_flow(KxPolicy::Preferred, KxPolicy::ClassicalOnly, false).await;
    out.sender.as_ref().unwrap();
    out.receiver.as_ref().unwrap();
    assert_eq!(out.sender_connection(), direct(KeyLock::Classical));
    assert_eq!(out.receiver_connection(), direct(KeyLock::Classical));
    assert_eq!(
        out.received_sha256.as_deref(),
        Some(out.sent_sha256.as_str())
    );
}

/// When no direct connection is possible the transfer is relayed and says so.
#[tokio::test]
async fn relayed_transfer_is_named_relayed_older_lock() {
    let (logs, _guard) = capture_logs();
    let out = run_flow(KxPolicy::Preferred, KxPolicy::Preferred, true).await;
    out.sender.as_ref().unwrap();
    out.receiver.as_ref().unwrap();
    let relayed = Some(("relay".to_string(), KeyLock::Classical));
    assert_eq!(out.sender_connection(), relayed);
    assert_eq!(out.receiver_connection(), relayed);
    assert_eq!(
        out.received_sha256.as_deref(),
        Some(out.sent_sha256.as_str())
    );
    assert!(logs.text().contains("connection lock: Relayed, older lock"));
    logs.assert_no_address();
}

/// "Require post-quantum lock" on the receiving side, sender on the older
/// lock: refused, nothing sent, and no fallback to the relay.
#[tokio::test]
async fn strict_receiver_refuses_an_older_sender_without_the_relay() {
    let out = run_flow(KxPolicy::ClassicalOnly, KxPolicy::PostQuantumOnly, false).await;
    assert!(matches!(out.receiver, Err(AppError::PostQuantumRequired)));
    assert_eq!(
        out.receiver_connection(),
        None,
        "no connection event at all"
    );
    assert!(!Outcome::completed(&out.receiver_events));
    assert!(!Outcome::completed(&out.sender_events));
    assert_eq!(out.received_sha256, None);
    // The sender, which has no rule of its own, is not left waiting: it sees
    // the receiver leave, gives up on a direct connection after its ten
    // seconds, and does not go to the relay.
    assert!(out.sender.is_err(), "sender: {:?}", out.sender);
    assert_eq!(
        out.sender_connection(),
        None,
        "the sender never used the relay"
    );
    assert!(
        out.elapsed < Duration::from_secs(30),
        "took {:?}",
        out.elapsed
    );
}

/// "Require post-quantum lock" on the sending side, receiver on the older
/// lock (it falls back to asking for the relay): refused, nothing sent.
#[tokio::test]
async fn strict_sender_refuses_an_older_receiver_and_the_relay() {
    let out = run_flow(KxPolicy::PostQuantumOnly, KxPolicy::ClassicalOnly, false).await;
    assert!(matches!(out.sender, Err(AppError::PostQuantumRequired)));
    assert_eq!(out.sender_connection(), None, "no connection event at all");
    assert!(!Outcome::completed(&out.sender_events));
    assert!(!Outcome::completed(&out.receiver_events));
    assert_eq!(out.received_sha256, None);
    // The receiver, which asked for the relay, is told the other side left
    // instead of waiting for a relay that will never start.
    assert!(out.receiver.is_err(), "receiver: {:?}", out.receiver);
    assert_eq!(
        out.receiver_connection(),
        None,
        "the receiver never used the relay"
    );
    assert!(
        out.elapsed < Duration::from_secs(20),
        "took {:?}",
        out.elapsed
    );
}

/// "Require post-quantum lock" with no direct path: the receiver stops
/// instead of asking for the relay.
#[tokio::test]
async fn strict_receiver_refuses_the_relay_when_direct_is_impossible() {
    let out = run_flow(KxPolicy::Preferred, KxPolicy::PostQuantumOnly, true).await;
    assert!(matches!(out.receiver, Err(AppError::PostQuantumRequired)));
    assert_eq!(out.receiver_connection(), None);
    assert!(!Outcome::completed(&out.sender_events));
    assert_eq!(out.received_sha256, None);
}

/// The receiver leaves signaling before its direct connection arrives. The
/// sender hears `peer_disconnected` while its QUIC accept is pending; that is
/// not a request for the relay, so it must wait, use the direct connection
/// and name the lock. A strict sender is the likeliest to get this wrong.
#[tokio::test]
async fn sender_hears_the_receiver_leave_signaling_and_still_uses_the_direct_connection() {
    let test = receiver_leaves_signaling_before_it_connects();
    let ended = tokio::time::timeout(Duration::from_secs(60), test).await;
    ended.expect("one of the two sides hung");
}

async fn receiver_leaves_signaling_before_it_connects() {
    let server = TestServer::start();
    let work = tempfile::tempdir().unwrap();
    let photo = work.path().join("photo.jpg");
    std::fs::write(&photo, photo_bytes(512 * 1024)).unwrap();
    let recv_dir = tempfile::tempdir().unwrap();

    let sender_quic = QuicEndpoint::with_policy(0, KxPolicy::PostQuantumOnly)
        .await
        .unwrap();
    let register_addr: SocketAddr =
        format!("127.0.0.1:{}", sender_quic.local_addr().unwrap().port())
            .parse()
            .unwrap();
    let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
    signaling
        .register("sender", Some(register_addr))
        .await
        .unwrap();
    let nameplate = signaling.wait_for_allocation().await.unwrap();
    let code = TransferCode::generate(nameplate).to_code_string();
    let (send_tx, mut send_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let send_code = code.clone();
    let send_photo = photo.clone();
    let sender = tokio::spawn(async move {
        run_send_with_signaling(
            vec![send_photo],
            sender_quic,
            &send_code,
            signaling,
            ("send-session".into(), send_tx),
            CancellationToken::new(),
        )
        .await
    });

    // A receiver driven by hand: it leaves signaling and waits before connecting.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut rx_signaling = SignalingClient::connect(&server.url, &code).await.unwrap();
    rx_signaling.register("receiver", None).await.unwrap();
    let peer = rx_signaling.wait_for_peer().await.unwrap();
    let kx = KeyExchange::new(&code);
    let outbound = kx.outbound_message().to_vec();
    let theirs = rx_signaling.exchange_spake2(&outbound).await.unwrap();
    let key = kx.finish(&theirs).unwrap();
    let rx_quic = QuicEndpoint::with_policy(0, KxPolicy::PostQuantumOnly)
        .await
        .unwrap();
    let peer_fp = rx_signaling
        .exchange_cert_fingerprint(&rx_quic.cert_fingerprint(), &key)
        .await
        .unwrap();
    rx_signaling.disconnect().await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !sender.is_finished(),
        "the sender gave up when signaling ended"
    );

    let addr: SocketAddr = format!("{}:{}", peer.local_ip, peer.local_port)
        .parse()
        .unwrap();
    let (conn, lock) = rx_quic.connect_with_lock(addr, peer_fp).await.unwrap();
    assert_eq!(lock, KeyLock::PostQuantum);
    let (send, recv) = conn.accept_bi().await.unwrap();
    let mut transport = Transport::Direct { send, recv };
    let (recv_tx, _recv_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let (accept_tx, accept_rx) = oneshot::channel::<bool>();
    let _ = accept_tx.send(true);
    let received = run_receive(
        "receive-session".into(),
        recv_dir.path().to_path_buf(),
        &mut transport,
        key,
        recv_tx,
        accept_rx,
        CancellationToken::new(),
    )
    .await;
    received.unwrap();
    sender.await.unwrap().unwrap();

    let mut events = Vec::new();
    while let Ok(e) = send_rx.try_recv() {
        events.push(e);
    }
    assert_eq!(
        Outcome::connection(&events),
        Some(("direct".to_string(), KeyLock::PostQuantum))
    );
    assert_eq!(
        sha256_hex(&photo),
        sha256_hex(&recv_dir.path().join("photo.jpg"))
    );
}

/// The sender gives the connection up just as the receiver has made it. The receiver never calls
/// it direct then, and still has the server to ask for the relay.
#[tokio::test]
async fn a_connection_that_ends_before_its_stream_is_not_the_end() {
    for policy in [KxPolicy::Preferred, KxPolicy::PostQuantumOnly] {
        let server = TestServer::start();
        let (work, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let photo = work.path().join("photo.jpg");
        std::fs::write(&photo, photo_bytes(1024)).unwrap();
        let quic = QuicEndpoint::new(0).await.unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], quic.local_addr().unwrap().port()));
        let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
        signaling.register("sender", Some(address)).await.unwrap();
        let nameplate = signaling.wait_for_allocation().await.unwrap();
        let code = TransferCode::generate(nameplate).to_code_string();
        let (events, mut shown) = mpsc::unbounded_channel::<ProgressEvent>();
        let (accept, accepted) = oneshot::channel();
        accept.send(true).unwrap();

        let (cancel, into) = (CancellationToken::new(), out.path().to_path_buf());
        let end = QuicEndpoint::with_policy(0, policy).await.unwrap();
        let (id, url, heard) = ("r".into(), &server.url, cancel.clone());
        let receive =
            run_receive_with_signaling(id, into, &code, url, events, accepted, heard, end);
        let by_hand = async {
            signaling.wait_for_peer().await.unwrap();
            let kx = KeyExchange::new(&code);
            let outbound = kx.outbound_message().to_vec();
            let theirs = signaling.exchange_spake2(&outbound).await.unwrap();
            let key = kx.finish(&theirs).unwrap();
            let ours = quic.cert_fingerprint();
            let theirs = signaling.exchange_cert_fingerprint(&ours, &key).await;
            quic.pin_peer(theirs.unwrap()).unwrap();
            let (connection, _) = quic.accept_peer_with_lock().await.unwrap();
            connection.close(0u32.into(), b"");
            // One that requires the lock leaves instead.
            signaling.request_relay().await.ok()?;
            let ws = Box::new(RelayStream::new(signaling.into_ws()));
            let mut way = Transport::Relayed { ws };
            let (id, tx) = ("s".into(), mpsc::unbounded_channel().0);
            let (name, size, relative_path) = ("photo.jpg".into(), 1024, None);
            #[rustfmt::skip]
            let info = FileInfo { name, size, relative_path };
            let (files, infos) = (vec![photo.clone()], vec![info]);
            let sent = run_send(id, files, infos, &mut way, key, tx, cancel).await;
            sent.ok()
        };
        let both = async { tokio::join!(receive, by_hand) };
        let both = tokio::time::timeout(Duration::from_secs(60), both).await;
        let (received, sent) = both.expect("it hangs");
        let mut said = String::new();
        while let Ok(event) = shown.try_recv() {
            said += &format!("{event:?}");
        }
        assert!(!said.contains(r#""direct""#), "{said}");
        let strict = policy == KxPolicy::PostQuantumOnly;
        assert_eq!(said.contains(r#""relay""#), !strict, "{said}");
        if strict {
            assert!(sent.is_none() && matches!(received, Err(AppError::PostQuantumRequired)));
        } else {
            received.unwrap();
            assert_eq!(
                sha256_hex(&out.path().join("photo.jpg")),
                sha256_hex(&photo)
            );
        }
    }
}

/// Relay without its window: the real commands, with a temporary folder in place of the home folder.
struct Relay {
    app: tauri::App<MockRuntime>,
    events: mpsc::UnboundedReceiver<serde_json::Value>,
    folder: tempfile::TempDir,
}

impl Relay {
    /// The rule is stored as the settings do it. The commands get no word of it.
    async fn with_stored_rule(required: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let (sessions, accepts) = create_stores();
        let app = mock_builder()
            .manage(sessions)
            .manage(accepts)
            .manage(RuleFolder(folder.path().into()))
            .manage(SettingFolder(folder.path().join("settings")))
            .build(mock_context(noop_assets()))
            .unwrap();
        set_require_post_quantum(app.handle().clone(), required)
            .await
            .unwrap();
        let stored = folder.path().join(".relay-require-post-quantum");
        assert_eq!(stored.exists(), required);
        let (tx, events) = mpsc::unbounded_channel();
        app.listen_any("transfer:progress", move |event| {
            let _ = tx.send(serde_json::from_str(event.payload()).unwrap());
        });
        Self {
            app,
            events,
            folder,
        }
    }

    /// The same with "Try direct connections between homes" on or off.
    async fn homes(self, on: bool) -> Self {
        let app = self.app.handle().clone();
        set_connect_homes(app, on).await.unwrap();
        self
    }

    /// A second Relay that uses the same folder changes the rule. This one is not told.
    async fn another_copy_changes_the_rule(&self, required: bool) {
        let other = mock_builder()
            .manage(RuleFolder(self.folder.path().into()))
            .build(mock_context(noop_assets()))
            .unwrap();
        set_require_post_quantum(other.handle().clone(), required)
            .await
            .unwrap();
    }

    /// What the window hears first of this transfer: the connection, or the error.
    async fn connection_or_error(&mut self, session_id: &str) -> String {
        let heard = async {
            loop {
                let event = self.events.recv().await.unwrap();
                if event["session_id"] != session_id {
                    continue;
                }
                match event["type"].as_str().unwrap() {
                    "connectionTypeChanged" => {
                        return format!("{} {}", event["connection_type"], event["lock"])
                    }
                    "error" => return event["message"].as_str().unwrap().to_string(),
                    _ => {}
                }
            }
        };
        let heard = tokio::time::timeout(Duration::from_secs(60), heard).await;
        heard.expect("neither a connection nor an error")
    }
}

#[tokio::test]
async fn without_a_home_folder_the_lock_is_required() {
    let app = mock_builder().build(mock_context(noop_assets())).unwrap();
    assert!(get_require_post_quantum(app.handle().clone()).await);
    let changed = set_require_post_quantum(app.handle().clone(), false).await;
    assert!(changed.unwrap_err().contains(".relay-require-post-quantum"));
}

/// With a peer that knows only the older lock: whether the rule is stored, and what follows.
fn stored_rule_cases() -> [(bool, String); 2] {
    [
        (false, r#""direct" "classical""#.to_string()),
        (true, AppError::PostQuantumRequired.to_string()),
    ]
}

#[tokio::test]
async fn start_send_follows_the_stored_rule() {
    for homes in [false, true] {
        start_send_meets_an_older_copy(false, homes).await;
    }
}

#[tokio::test]
async fn start_receive_follows_the_stored_rule() {
    for homes in [false, true] {
        start_receive_meets_an_older_copy(false, homes).await;
    }
}

/// One Relay stays open for both starts, and another copy switches the rule on in between.
#[tokio::test]
async fn the_next_start_follows_a_change_in_another_copy() {
    start_send_meets_an_older_copy(true, true).await;
    start_receive_meets_an_older_copy(true, true).await;
}

async fn start_send_meets_an_older_copy(stays_open: bool, homes: bool) {
    let mut relay = Relay::with_stored_rule(false).await.homes(homes).await;
    for (required, expected) in stored_rule_cases() {
        let server = TestServer::start();
        if stays_open {
            relay.another_copy_changes_the_rule(required).await;
        } else {
            relay = Relay::with_stored_rule(required).await.homes(homes).await;
        }
        let photo = relay.folder.path().join("photo.jpg");
        std::fs::write(&photo, photo_bytes(1024)).unwrap();
        let started = start_send(
            relay.app.handle().clone(),
            vec![photo.display().to_string()],
            Some(server.url.clone()),
        )
        .await
        .unwrap();

        // An older receiver, driven by hand: start_send registers the address of this
        // computer in its network, and a direct connection must not depend on that one.
        let mut signaling = SignalingClient::connect(&server.url, &started.code)
            .await
            .unwrap();
        signaling.register("receiver", None).await.unwrap();
        signaling.wait_for_peer().await.unwrap();
        let kx = KeyExchange::new(&started.code);
        let outbound = kx.outbound_message().to_vec();
        let theirs = signaling.exchange_spake2(&outbound).await.unwrap();
        let key = kx.finish(&theirs).unwrap();
        let quic = QuicEndpoint::with_policy(0, KxPolicy::ClassicalOnly)
            .await
            .unwrap();
        let sender = signaling
            .exchange_cert_fingerprint(&quic.cert_fingerprint(), &key)
            .await
            .unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], started.port));
        let connection = quic.connect_with_lock(address, sender).await;
        assert_eq!(connection.is_err(), required);
        if required {
            // As an older copy does when the direct connection fails. It gets no relay.
            assert!(signaling.request_relay().await.is_err());
        }
        let heard = relay.connection_or_error(&started.session_id).await;
        assert_eq!(heard, expected);
    }
}

async fn start_receive_meets_an_older_copy(stays_open: bool, homes: bool) {
    let mut relay = Relay::with_stored_rule(false).await.homes(homes).await;
    for (required, expected) in stored_rule_cases() {
        let server = TestServer::start();
        if stays_open {
            relay.another_copy_changes_the_rule(required).await;
        } else {
            relay = Relay::with_stored_rule(required).await.homes(homes).await;
        }
        let photo = relay.folder.path().join("photo.jpg");
        std::fs::write(&photo, photo_bytes(1024)).unwrap();

        let quic = QuicEndpoint::with_policy(0, KxPolicy::ClassicalOnly)
            .await
            .unwrap();
        let address = format!("127.0.0.1:{}", quic.local_addr().unwrap().port());
        let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
        signaling
            .register("sender", Some(address.parse().unwrap()))
            .await
            .unwrap();
        let nameplate = signaling.wait_for_allocation().await.unwrap();
        let code = TransferCode::generate(nameplate).to_code_string();
        let (events, _events) = mpsc::unbounded_channel();
        let older_code = code.clone();
        let older = tokio::spawn(async move {
            run_send_with_signaling(
                vec![photo],
                quic,
                &older_code,
                signaling,
                ("older".into(), events),
                CancellationToken::new(),
            )
            .await
        });

        let session_id = start_receive(
            relay.app.handle().clone(),
            code,
            relay.folder.path().join("received").display().to_string(),
            Some(server.url.clone()),
        )
        .await
        .unwrap();
        let heard = relay.connection_or_error(&session_id).await;
        assert_eq!(heard, expected);
        older.abort();
    }
}

/// The other side, by hand: it takes part until a message of the kind `last` comes, and says
/// nothing from then on. The command waits for its answer now, as long as this is kept.
async fn silent_from(
    last: &str,
    mut signaling: SignalingClient,
    code: &str,
    quic: &QuicEndpoint,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let last = if last == ANSWERED { "spake2" } else { last };
    if last != "spake2" {
        signaling.wait_for_peer().await.unwrap();
        let kx = KeyExchange::new(code);
        let outbound = kx.outbound_message().to_vec();
        let key = kx
            .finish(&signaling.exchange_spake2(&outbound).await.unwrap())
            .unwrap();
        if last != "cert_fingerprint" {
            let ours = quic.cert_fingerprint();
            let theirs = signaling.exchange_cert_fingerprint(&ours, &key).await;
            quic.pin_peer(theirs.unwrap()).unwrap();
        }
    }
    let mut ws = signaling.into_ws();
    // The other steps are not on this connection.
    let mut waits = matches!(last, "spake2" | "cert_fingerprint" | "relay_request");
    while waits {
        let message = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let message: serde_json::Value = serde_json::from_str(&message).unwrap();
        waits = message["type"] != last;
    }
    ws
}

/// No step before the cancel may hold the tests up for good.
async fn soon<T>(step: impl std::future::Future<Output = T>) -> T {
    let done = tokio::time::timeout(Duration::from_secs(60), step).await;
    done.expect("a step of the other side did not come")
}

/// A step at which the other side does answer, but only after the cancel.
const ANSWERED: &str = "answered";

/// Then the command must not go on to tell the other side who and where it is.
async fn answer(code: &str, ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) {
    let first = BASE64_STANDARD.encode(KeyExchange::new(code).outbound_message());
    let first = serde_json::json!({"type": "spake2", "message": first});
    ws.send(Message::text(first.to_string())).await.unwrap();
    let mut heard = String::new();
    while !heard.contains("peer_disconnected") {
        heard = ws.next().await.unwrap().unwrap().to_string();
        assert!(!heard.contains("cert_fingerprint"), "{heard}");
    }
}

/// The person cancels. `None` if the command then ends, says so and forgets the transfer.
/// Each wait that is tested here would go on for longer or end in another error.
async fn stuck_after_cancel(
    stage: &str,
    relay: &mut Relay,
    id: String,
    late_answer: Option<(&str, &mut WebSocketStream<MaybeTlsStream<TcpStream>>)>,
) -> Option<String> {
    let app = relay.app.handle().clone();
    cancel_transfer(app.clone(), id.clone()).await.unwrap();
    if let Some((code, ws)) = late_answer {
        soon(answer(code, ws)).await;
    }
    let ended = async {
        let told = relay.connection_or_error(&id).await;
        while app.state::<SessionStore>().lock().await.contains_key(&id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        told
    };
    match tokio::time::timeout(Duration::from_secs(15), ended).await {
        Ok(told) if told == AppError::Cancelled.to_string() => None,
        ended => Some(format!("{stage}: {ended:?}")),
    }
}

/// In the log of a start with "Try direct connections between homes" here, and of no other.
const NOBODY_TOLD: &str = "homes: the server told no outside address";

/// Each case without and with "Try direct connections between homes". Nobody answers the question
/// for the outside address here, so with it the command first waits for that as well.
fn with_and_without_homes<T: Clone>(cases: &[T]) -> std::vec::IntoIter<(T, bool)> {
    let both = |case: &T| [(case.clone(), false), (case.clone(), true)];
    cases.iter().flat_map(both).collect::<Vec<_>>().into_iter()
}

/// The receiver has joined and then says nothing more, at each step before the transfer.
#[tokio::test]
async fn start_send_ends_when_a_person_cancels_and_the_other_side_is_silent() {
    let (logs, _guard) = capture_logs();
    let server = TestServer::start();
    let steps = ["spake2", ANSWERED, "cert_fingerprint", "relay_request"];
    let stages = with_and_without_homes(&steps).map(async |(stage, homes)| {
        let mut relay = Relay::with_stored_rule(false).await.homes(homes).await;
        let photo = relay.folder.path().join("photo.jpg");
        std::fs::write(&photo, photo_bytes(1024)).unwrap();
        let app = relay.app.handle().clone();
        let paths = vec![photo.display().to_string()];
        let url = Some(server.url.clone());
        let started = start_send(app, paths, url).await.unwrap();

        let mut signaling = SignalingClient::connect(&server.url, &started.code)
            .await
            .unwrap();
        signaling.register("receiver", None).await.unwrap();
        // It never connects, so the sender asks for the relay after ten seconds.
        let quic = QuicEndpoint::new(0).await.unwrap();
        let mut silent = soon(silent_from(stage, signaling, &started.code, &quic)).await;
        let name = format!("{stage} {homes}");
        let late = (stage == ANSWERED).then_some((started.code.as_str(), &mut silent));
        stuck_after_cancel(&name, &mut relay, started.session_id, late).await
    });
    let stuck: Vec<String> = join_all(stages).await.into_iter().flatten().collect();
    assert!(stuck.is_empty(), "{stuck:#?}");
    assert_eq!(logs.count(NOBODY_TOLD), steps.len());
}

/// The sender is there and then says nothing more, at each step before the transfer.
#[tokio::test]
async fn start_receive_ends_when_a_person_cancels_and_the_other_side_is_silent() {
    let (logs, _guard) = capture_logs();
    let server = TestServer::start();
    let steps = [
        "spake2",
        ANSWERED,
        "cert_fingerprint",
        "connection",
        "relay_request",
        "stream",
    ];
    let stages = with_and_without_homes(&steps).map(async |(stage, homes)| {
        let mut relay = Relay::with_stored_rule(false).await.homes(homes).await;
        let quic = QuicEndpoint::new(0).await.unwrap();
        // An address that takes everything and never answers, but for the last step.
        let nobody = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = match stage {
            "stream" => quic.local_addr().unwrap().port(),
            _ => nobody.local_addr().unwrap().port(),
        };
        let mut signaling = SignalingClient::allocate(&server.url).await.unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        signaling.register("sender", Some(address)).await.unwrap();
        let nameplate = signaling.wait_for_allocation().await.unwrap();
        let code = TransferCode::generate(nameplate).to_code_string();

        let app = relay.app.handle().clone();
        let into = relay.folder.path().join("received").display().to_string();
        let url = Some(server.url.clone());
        let id = start_receive(app, code.clone(), into, url).await.unwrap();
        let mut silent = soon(silent_from(stage, signaling, &code, &quic)).await;
        let mut _connection = None;
        if stage == "connection" {
            soon(nobody.recv_from(&mut [0; 2048])).await.unwrap();
        } else if stage == "stream" {
            _connection = Some(soon(quic.accept_peer_with_lock()).await.unwrap());
        }
        let name = format!("{stage} {homes}");
        let late = (stage == ANSWERED).then_some((code.as_str(), &mut silent));
        stuck_after_cancel(&name, &mut relay, id, late).await
    });
    let stuck: Vec<String> = join_all(stages).await.into_iter().flatten().collect();
    assert!(stuck.is_empty(), "{stuck:#?}");
    assert_eq!(logs.count(NOBODY_TOLD), steps.len());
}

/// Something takes the connection and never answers, before there is any other side.
#[tokio::test]
async fn start_receive_ends_when_a_person_cancels_and_the_server_is_silent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let mut relay = Relay::with_stored_rule(false).await;
    let app = relay.app.handle().clone();
    let into = relay.folder.path().display().to_string();
    let id = start_receive(app, "7-guitar-tiger".into(), into, Some(url))
        .await
        .unwrap();
    let _silent = soon(listener.accept()).await.unwrap();
    assert_eq!(
        stuck_after_cancel("server", &mut relay, id, None).await,
        None
    );
}
