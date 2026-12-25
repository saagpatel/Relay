//! Whoever gets a log to look at a problem must not learn an address from it. Here the server
//! puts one into its error, and the start commands themselves run against it. Then the other
//! side puts one into all that it can say during a transfer. The log is captured for the whole
//! process, so this file holds one test only.

mod direct_pair;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use direct_pair::{make_files, offer, offered, small_file, within, Pair, KEY};
use futures_util::{SinkExt, StreamExt};
use relay_lib::commands::lock_rule::RuleFolder;
use relay_lib::commands::receive::start_receive;
use relay_lib::commands::send::start_send;
use relay_lib::commands::transfer::create_stores;
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::AppError;
use relay_lib::network::relay::RelayStream;
use relay_lib::network::secure::SecureChannel;
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::transfer::code::TransferCode;
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::Listener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const ADDRESS: &str = "198.51.100.7";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Gives out a nameplate where one is asked for, then says who is at which address.
async fn serve(listener: tokio::net::TcpListener) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let nameplate = r#"{"type":"allocated","code":"7"}"#.to_string();
            let unknown = format!(r#"{{"type":"seen {ADDRESS}"}}"#);
            let error = format!(
                r#"{{"type":"error","code":"NO_CAPACITY","message":"no room for {ADDRESS}:4433"}}"#
            );
            let first = ws.next().await.unwrap().unwrap().to_string();
            let allocates = first.contains("sender");
            for text in [unknown, nameplate]
                .into_iter()
                .skip(!allocates as usize * 2)
            {
                ws.send(Message::text(text)).await.unwrap();
            }
            // The sender's start is over with the nameplate, and its log goes on after that.
            ws.send(Message::text(error)).await.unwrap();
            while let Some(Ok(_)) = ws.next().await {}
        });
    }
}

/// How a sender by hand ends a transfer, after one file that arrives well.
#[derive(Clone, Copy, Debug)]
enum End {
    Cancel,
    DamagedFile,
    HangUp,
}

/// The app's receiver with a sender by hand: names, a reason and a goodbye with an address in it.
async fn receive_from(end: End) -> String {
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        let files = ["one", "two"].map(|name| offered(&format!("{name} {ADDRESS}.txt"), 5));
        let (mut channel, keys) = offer(&mut transport, files.into()).await;
        for message in small_file(&keys, 0, b"hello", true) {
            channel.send(&message).await.unwrap();
        }
        channel.recv().await.unwrap();
        let reason = format!("no room for {ADDRESS}");
        match end {
            End::Cancel => channel.send(&PeerMessage::Cancel { reason }).await.unwrap(),
            End::DamagedFile => {
                for message in small_file(&keys, 1, b"hello", false) {
                    channel.send(&message).await.unwrap();
                }
            }
            End::HangUp => pair.hang_up(&reason),
        }
        channel.linger(Duration::from_secs(5)).await;
    };
    let receive = pair.receive(out.path(), Duration::ZERO);
    let (received, ()) = within(20, async { tokio::join!(receive, by_hand) }).await;
    received.unwrap_err().to_string()
}

/// The app's sender with a receiver by hand that refuses and says why.
async fn send_to_one_that_refuses() -> String {
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 1, 10);
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        let reason = format!("no room for {ADDRESS}");
        channel.send(&PeerMessage::Cancel { reason }).await.unwrap();
        channel.linger(Duration::from_secs(5)).await;
    };
    let (sent, ()) = within(20, async { tokio::join!(pair.send(&files), by_hand) }).await;
    sent.unwrap_err().to_string()
}

/// The server says something in the middle of a relayed transfer, and leaves.
async fn relay_that_talks() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let text = format!("no room for {ADDRESS}");
        ws.send(Message::text(text)).await.unwrap();
    };
    let app = async {
        let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        RelayStream::new(ws).recv_frame().await
    };
    let (heard, ()) = within(20, async { tokio::join!(app, server) }).await;
    assert!(matches!(heard, Err(AppError::ConnectionLost)), "{heard:?}");
}

#[tokio::test]
async fn what_others_say_is_shown_but_not_logged() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_env_filter(relay_lib::log_filter())
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Some(format!("ws://{}", listener.local_addr().unwrap()));
    tokio::spawn(serve(listener));

    let folder = tempfile::tempdir().unwrap();
    let (sessions, accepts) = create_stores();
    let app = mock_builder()
        .manage(sessions)
        .manage(accepts)
        .manage(RuleFolder(folder.path().into()))
        .build(mock_context(noop_assets()))
        .unwrap();
    let (tx, mut shown) = mpsc::unbounded_channel();
    app.listen_any("transfer:progress", move |event| {
        let _ = tx.send(event.payload().to_string());
    });

    let photo = folder.path().join("photo.jpg");
    std::fs::write(&photo, "a photo").unwrap();
    let files = vec![photo.display().to_string()];
    start_send(app.handle().clone(), files, url.clone())
        .await
        .unwrap();
    let code = TransferCode::generate(7).to_code_string();
    let save_dir = folder.path().display().to_string();
    start_receive(app.handle().clone(), code, save_dir, url)
        .await
        .unwrap();

    for _ in 0..2 {
        let error = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let event = shown.recv().await.unwrap();
                if event.contains(r#""error""#) {
                    return event;
                }
            }
        });
        let error = error.await.expect("no error was shown");
        assert!(error.contains(ADDRESS), "{error}");
    }
    // Nobody listens there any more.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = Some(format!("ws://{}", closed.local_addr().unwrap()));
    drop(closed);
    let (code, save_dir) = (TransferCode::generate(7).to_code_string(), folder.path());
    let started = start_receive(
        app.handle().clone(),
        code,
        save_dir.display().to_string(),
        nobody,
    );
    started.await.unwrap();
    let error = async { while !shown.recv().await.unwrap().contains(r#""error""#) {} };
    within(20, error).await;

    for end in [End::Cancel, End::DamagedFile] {
        let error = receive_from(end).await;
        assert!(error.contains(ADDRESS), "{end:?}: {error}");
    }
    receive_from(End::HangUp).await;
    let error = send_to_one_that_refuses().await;
    assert!(error.contains(ADDRESS), "{error}");
    relay_that_talks().await;
    // The network libraries under Relay write lines like these.
    tracing::error!(target: "quinn_udp", "sendmsg error to {ADDRESS}");
    tracing::error!(target: "quinn_proto::connection", "from {ADDRESS}");
    tracing::error!(target: "tungstenite::handshake", "to {ADDRESS}");

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for pipeline in ["send", "receive"] {
        let line = format!("{pipeline} pipeline failed: signaling or relay error");
        assert!(log.contains(&line), "{log}");
    }
    for line in [
        "ignoring another message",
        "refused by the server: the server is full",
        "failed to connect: connection refused",
        "receiver: file 1 verified",
        "receiver: sender stopped",
        "closed by the app with code 7",
        "relay: ignoring text message",
    ] {
        assert!(log.contains(line), "{line}: {log}");
    }
    assert!(!log.contains(ADDRESS), "{log}");
}
