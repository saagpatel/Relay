// When the sender cancels, the receiver hears that a person did, not that the
// connection was lost, whatever the sender was doing.

mod direct_pair;

use std::time::Duration;

use direct_pair::{make_files, names, within, Pair, KEY};
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::{AppError, AppResult};
use relay_lib::network::secure::SecureChannel;
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::sender;
use tokio::sync::mpsc;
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
    let (sent, received) = within(30, async {
        tokio::join!(
            send_and_cancel(&pair, 1, 1000, Duration::from_millis(300)),
            pair.receive(out.path(), Duration::from_millis(900))
        )
    })
    .await;
    assert!(matches!(sent, Err(AppError::Cancelled)), "{sent:?}");
    let told = received.unwrap_err().to_string();
    assert!(told.contains("sender cancelled"), "{told}");
    assert!(names(out.path()).is_empty());
}
