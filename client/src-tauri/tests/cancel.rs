// When the sender cancels, the receiver hears that a person did, not that the
// connection was lost, whatever the sender was doing.

mod direct_pair;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use direct_pair::{make_files, names, within, Pair, KEY};
use relay_lib::commands::receive::run_receive_with_signaling;
use relay_lib::commands::send::run_send_with_signaling;
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::{AppError, AppResult};
use relay_lib::network::lock::KxPolicy;
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::secure::SecureChannel;
use relay_lib::network::signaling::SignalingClient;
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::sender;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// The app's sender; the person cancels after `wait`.
async fn send_and_cancel(pair: &Pair, count: usize, size: usize, wait: Duration) -> AppResult<()> {
    let work = tempfile::tempdir().unwrap();
    let (paths, infos) = make_files(work.path(), count, size).into_iter().unzip();
    let mut transport = pair.sender_transport().await;
    let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
    let cancel = CancellationToken::new();
    let person = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        person.cancel();
    });
    sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, cancel).await
}

/// A receiver played by hand that takes `slowly` for each message and never
/// confirms anything. Returns the reason it was given.
async fn heard(pair: &Pair, slowly: Duration) -> Option<String> {
    let mut transport = pair.receiver_transport().await;
    let (mut channel, _) =
        SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
    channel.recv().await.unwrap();
    channel.send(&PeerMessage::FileAccept).await.unwrap();
    loop {
        tokio::time::sleep(slowly).await;
        match channel.recv().await {
            Ok(PeerMessage::Cancel { reason }) => return Some(reason),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

#[tokio::test]
async fn the_receiver_hears_it_while_files_are_sent_or_waited_for() {
    // In the middle of a big file; with all files sent and none confirmed; and
    // with a full window.
    for (count, size, slowly) in [(1, 32 << 20, 10), (3, 1000, 0), (40, 1000, 0)] {
        let pair = Pair::new().await;
        let (sent, reason) = within(30, async {
            tokio::join!(
                send_and_cancel(&pair, count, size, Duration::from_millis(500)),
                heard(&pair, Duration::from_millis(slowly))
            )
        })
        .await;
        assert!(
            matches!(sent, Err(AppError::Cancelled)),
            "{count}: {sent:?}"
        );
        assert_eq!(reason.as_deref(), Some("cancelled by sender"), "{count}");
    }
}

/// While the sender waits behind a big file that the receiver has not confirmed.
#[tokio::test]
async fn the_receiver_hears_it_while_it_saves_a_big_file() {
    let work = tempfile::tempdir().unwrap();
    let (paths, infos) = make_files(work.path(), 2, 64 << 20).into_iter().unzip();
    let pair = Pair::new().await;
    let cancel = CancellationToken::new();
    let sending = async {
        let mut transport = pair.sender_transport().await;
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let heard = cancel.clone();
        sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, heard).await
    };
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        channel.send(&PeerMessage::FileAccept).await.unwrap();
        while !matches!(
            channel.recv().await.unwrap(),
            PeerMessage::FileComplete { .. }
        ) {}
        cancel.cancel();
        channel.recv().await.unwrap()
    };
    let (sent, next) = within(120, async { tokio::join!(sending, by_hand) }).await;
    assert!(matches!(sent, Err(AppError::Cancelled)), "{sent:?}");
    // And nothing of the second file came before it.
    assert!(matches!(next, PeerMessage::Cancel { .. }), "{next:?}");
}

/// Cancelled before the offer, for example while a big folder was listed: the
/// receiver hears of it and never sees a name.
#[tokio::test]
async fn a_cancel_before_the_offer_keeps_the_names() {
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap()
    };
    let work = tempfile::tempdir().unwrap();
    let (paths, infos) = make_files(work.path(), 1, 10).into_iter().unzip();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let sending = async {
        let mut transport = pair.sender_transport().await;
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, cancelled).await
    };
    let (sent, first) = within(20, async { tokio::join!(sending, by_hand) }).await;
    assert!(matches!(sent, Err(AppError::Cancelled)), "{sent:?}");
    assert!(matches!(first, PeerMessage::Cancel { .. }), "{first:?}");
}

/// The person at the receiver has not answered yet. They hear it when they do.
#[tokio::test]
async fn the_receiver_hears_it_after_a_late_accept() {
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let started = Instant::now();
    let (sent, received) = within(30, async {
        tokio::join!(
            send_and_cancel(&pair, 1, 1000, Duration::from_millis(100)),
            pair.receive(out.path(), Duration::from_millis(400))
        )
    })
    .await;
    // The sender waits up to 1.5 seconds for the receiver to close. The receiver
    // closes as soon as it has heard, so nobody waits that long.
    let took = started.elapsed();
    assert!(took < Duration::from_millis(1300), "{took:?}");
    assert!(matches!(sent, Err(AppError::Cancelled)), "{sent:?}");
    let told = received.unwrap_err().to_string();
    assert!(told.contains("cancelled by sender"), "{told}");
    assert!(names(out.path()).is_empty());
}

/// The first file does not open, as when it has to come from the cloud first. A
/// pipe that nobody writes to behaves the same way.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_does_not_open_does_not_hold_cancel_up() {
    let work = tempfile::tempdir().unwrap();
    let mut files = make_files(work.path(), 1, 10);
    files[0].0 = work.path().join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&files[0].0)
        .status();
    assert!(made.unwrap().success());
    // Lets the open go in the end, or the test could never leave.
    let pipe = files[0].0.clone();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        std::fs::OpenOptions::new().write(true).open(pipe).unwrap();
    });
    let pair = Pair::new().await;
    let cancel = CancellationToken::new();
    let sending = async {
        let mut transport = pair.sender_transport().await;
        let (paths, infos) = files.into_iter().unzip();
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let heard = cancel.clone();
        sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, heard).await
    };
    let person = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
    };
    let started = Instant::now();
    let (sent, reason, ()) = within(20, async {
        tokio::join!(sending, heard(&pair, Duration::ZERO), person)
    })
    .await;
    assert!(matches!(sent, Err(AppError::Cancelled)), "{sent:?}");
    assert_eq!(reason.as_deref(), Some("cancelled by sender"));
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    release.join().unwrap();
}

/// Alone, before the other side has joined, there is nobody to tell. Both sides
/// leave at once, and their connection to the server closes.
#[tokio::test]
async fn cancelling_alone_leaves_the_server_at_once() {
    for sends in [true, false] {
        // A server that accepts and never says anything.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let left = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(_)) = futures_util::StreamExt::next(&mut ws).await {}
        });
        let work = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let person = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            person.cancel();
        });
        let (tx, _rx) = mpsc::unbounded_channel::<ProgressEvent>();
        let code = "7-guitar-tiger";
        let alone = async {
            if sends {
                let quic = QuicEndpoint::new(0).await.unwrap();
                let mut signaling = SignalingClient::connect(&url, code).await.unwrap();
                let nowhere = SocketAddr::from(([127, 0, 0, 1], 1));
                signaling.register("sender", Some(nowhere)).await.unwrap();
                run_send_with_signaling(vec![], quic, code, signaling, ("s".into(), tx), cancel)
                    .await
            } else {
                let (_accept, accepted) = oneshot::channel();
                let into = work.path().to_path_buf();
                let policy = KxPolicy::Preferred;
                run_receive_with_signaling(
                    "r".into(),
                    into,
                    code,
                    &url,
                    tx,
                    accepted,
                    cancel,
                    policy,
                )
                .await
            }
        };
        let ended = within(10, alone).await;
        assert!(matches!(ended, Err(AppError::Cancelled)), "{ended:?}");
        within(1, left).await.unwrap();
    }
}
