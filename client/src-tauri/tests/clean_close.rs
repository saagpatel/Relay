// A transfer never waits forever and ends the same way for both people.

mod direct_pair;

use std::io::Write;
use std::time::Duration;

use direct_pair::{
    make_files, names, offer, offered, receive_over, relay_pair, send_over, small_file, within,
    Pair, KEY,
};
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::AppError;
use relay_lib::network::secure::{set_idle_limit, SecureChannel};
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;

const AT_ONCE: Duration = Duration::ZERO;

/// Every test here uses the same short limit: it is shared by the process. A
/// receiver waits ten times as long for the sender, 20 seconds.
fn short_limit() {
    set_idle_limit(Duration::from_secs(2));
}

/// The sender goes silent in the middle of a file. The receiver stops, tells
/// the sender why, and keeps nothing.
#[tokio::test]
async fn a_silent_sender_ends_in_a_named_error_and_no_half_file() {
    short_limit();
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let silent = async {
        let mut transport = pair.sender_transport().await;
        let (mut channel, keys) = offer(&mut transport, vec![offered("one.txt", 5)]).await;
        let [chunk, _] = small_file(&keys, 0, b"hello", true);
        channel.send(&chunk).await.unwrap();
        channel.recv_within(Duration::from_secs(30)).await.unwrap()
    };
    let (told, result) = within(40, async {
        tokio::join!(silent, pair.receive(out.path(), AT_ONCE))
    })
    .await;
    let PeerMessage::Cancel { reason } = told else {
        panic!("expected a reason, got {told:?}");
    };
    assert!(reason.contains("heard nothing for 20 seconds"), "{reason}");
    assert!(
        matches!(result, Err(AppError::IdleTimeout(20))),
        "{result:?}"
    );
    assert!(names(out.path()).is_empty(), "{:?}", names(out.path()));
}

/// Every file is verified and saved, and only the sender's goodbye is lost.
/// The receiver has everything it was offered, so it says so.
#[tokio::test]
async fn a_lost_goodbye_does_not_turn_a_finished_transfer_into_an_error() {
    short_limit();
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let forgetful = async {
        let mut transport = pair.sender_transport().await;
        let (mut channel, keys) = offer(&mut transport, vec![offered("one.txt", 5)]).await;
        for message in small_file(&keys, 0, b"hello", true) {
            channel.send(&message).await.unwrap();
        }
        let answer = channel.recv().await.unwrap();
        assert!(matches!(answer, PeerMessage::FileVerified { .. }));
        // No goodbye: just wait until the receiver leaves.
        channel.linger(Duration::from_secs(10)).await;
    };
    let ((), result) = within(20, async {
        tokio::join!(forgetful, pair.receive(out.path(), AT_ONCE))
    })
    .await;
    result.unwrap();
    assert_eq!(names(out.path()), ["one.txt"]);
}

/// A goodbye before every file was verified is not the end of a transfer.
#[tokio::test]
async fn an_early_goodbye_is_an_error() {
    short_limit();
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let hasty = async {
        let mut transport = pair.sender_transport().await;
        let files = vec![offered("one.txt", 5), offered("two.txt", 5)];
        let (mut channel, keys) = offer(&mut transport, files).await;
        for message in small_file(&keys, 0, b"hello", true) {
            channel.send(&message).await.unwrap();
        }
        channel.send(&PeerMessage::TransferComplete).await.unwrap();
        channel.linger(Duration::from_secs(10)).await;
    };
    let ((), result) = within(20, async {
        tokio::join!(hasty, pair.receive(out.path(), AT_ONCE))
    })
    .await;
    assert!(matches!(result, Err(AppError::Transfer(_))), "{result:?}");
    assert_eq!(names(out.path()), ["one.txt"]);
}

/// What a receiver played by hand does with the files it is sent.
#[derive(Clone, Copy, PartialEq)]
enum Receiver {
    /// Confirms every file, then closes, as every released copy does.
    ConfirmsAndCloses,
    /// Confirms every file, then neither answers nor closes.
    ConfirmsAndStays,
    /// Confirms five seconds late, as behind a slow link or a slow disk.
    ConfirmsLate,
    /// Reads everything and never confirms.
    NeverConfirms,
    /// Accepts, then stops reading.
    StopsReading,
}

async fn send_to(kind: Receiver, size: usize) -> Result<(), AppError> {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 2, size);
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        channel.send(&PeerMessage::FileAccept).await.unwrap();
        if kind == Receiver::StopsReading {
            return std::future::pending().await;
        }
        loop {
            match channel.recv_within(Duration::from_secs(20)).await {
                Ok(PeerMessage::FileComplete { file_index, .. })
                    if kind != Receiver::NeverConfirms =>
                {
                    if kind == Receiver::ConfirmsLate {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                    let confirm = PeerMessage::FileVerified { file_index };
                    channel.send(&confirm).await.unwrap();
                }
                Ok(PeerMessage::TransferComplete) if kind != Receiver::ConfirmsAndStays => return,
                Ok(_) => {}
                Err(_) => return,
            }
        }
    };
    within(20, async {
        tokio::select! {
            sent = pair.send(&files) => sent,
            _ = async { by_hand.await; std::future::pending::<()>().await } => unreachable!(),
        }
    })
    .await
}

/// "Sent" depends on one thing: the receiver confirmed every file.
#[tokio::test]
async fn the_sender_succeeds_exactly_when_every_file_was_confirmed() {
    send_to(Receiver::ConfirmsAndCloses, 2000).await.unwrap();
    send_to(Receiver::ConfirmsAndStays, 2000).await.unwrap();
    let silent = send_to(Receiver::NeverConfirms, 2000).await;
    assert!(
        matches!(silent, Err(AppError::IdleTimeout(2))),
        "{silent:?}"
    );
}

/// 512 KiB may need 16 seconds on a slow link, so five of silence are no reason
/// to give up.
#[tokio::test]
async fn data_that_may_still_be_on_its_way_gets_more_time() {
    send_to(Receiver::ConfirmsLate, 512 * 1024).await.unwrap();
}

/// The sender's own disk has nothing to give for longer than the idle limit, as
/// when a file comes from cloud storage first. A pipe behaves the same way.
#[cfg(unix)]
#[tokio::test]
async fn a_sender_whose_own_disk_is_slow_is_not_taken_for_a_silent_one() {
    short_limit();
    let out = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let slow = work.path().join("slow.txt");
    let made = std::process::Command::new("mkfifo").arg(&slow).status();
    assert!(made.unwrap().success());
    let from = slow.clone();
    let disk = std::thread::spawn(move || {
        let mut pipe = std::fs::OpenOptions::new().write(true).open(from).unwrap();
        pipe.write_all(b"first ").unwrap();
        std::thread::sleep(Duration::from_secs(6));
        pipe.write_all(b"and last").unwrap();
    });
    let pair = Pair::new().await;
    let files = [(slow, offered("slow.txt", 14))];
    let (sent, received) = within(40, async {
        tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
    })
    .await;
    disk.join().unwrap();
    sent.unwrap();
    received.unwrap();
    let arrived = std::fs::read(out.path().join("slow.txt"));
    assert_eq!(arrived.unwrap(), b"first and last");
}

/// A name that is already taken is told instead of the accept, so that no data
/// leaves the sender for nothing.
#[tokio::test]
async fn a_taken_name_is_told_before_the_accept() {
    short_limit();
    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("one.txt"), b"mine").unwrap();
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Sender).unwrap();
        let offer = PeerMessage::FileOffer {
            protocol_version: Some(CURRENT_PROTOCOL_VERSION.to_string()),
            files: vec![offered("one.txt", 5)],
        };
        channel.send(&offer).await.unwrap();
        channel.recv().await.unwrap()
    };
    let (answer, received) = within(20, async {
        tokio::join!(by_hand, pair.receive(out.path(), AT_ONCE))
    })
    .await;
    assert!(received.is_err());
    let PeerMessage::Cancel { reason } = answer else {
        panic!("expected a reason, got {answer:?}");
    };
    assert!(reason.contains("already there"), "{reason}");
    assert_eq!(std::fs::read(out.path().join("one.txt")).unwrap(), b"mine");
}

/// The receiver stops at the start of a big file, because it may not write into
/// its folder. The sender is busy sending and must still learn why, directly and
/// through the relay.
#[cfg(unix)]
#[tokio::test]
async fn a_busy_sender_learns_why_the_receiver_stopped() {
    use std::os::unix::fs::PermissionsExt;
    short_limit();
    let pair = Pair::new().await;
    for relayed in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let rights = |mode| {
            let rights = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(out.path(), rights).unwrap();
        };
        let files = make_files(work.path(), 1, 16 * 1024 * 1024);
        rights(0o500);
        let (sent, received) = within(40, async {
            if relayed {
                let (sender, receiver) = relay_pair().await;
                tokio::join!(
                    send_over(sender, &files),
                    receive_over(receiver, out.path(), AT_ONCE)
                )
            } else {
                tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
            }
        })
        .await;
        rights(0o700);
        assert!(matches!(received, Err(AppError::Io(_))), "{received:?}");
        let told = sent.unwrap_err().to_string();
        assert!(told.contains("stopped because of an error"), "{told}");
    }
}

/// The second of three files is not the one that was offered any more, shorter
/// or longer. All have the same name, so both sides name its folder too. The
/// file before it stays, no other does.
#[tokio::test]
async fn a_damaged_file_is_named_on_both_sides() {
    short_limit();
    for size in [9, 5000] {
        let work = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let mut files = make_files(work.path(), 3, 3000);
        for (folder, (_, info)) in ["a", "b", "c"].into_iter().zip(&mut files) {
            info.name = "index.html".into();
            info.relative_path = Some(format!("{folder}/index.html"));
        }
        std::fs::write(&files[1].0, vec![1; size]).unwrap();
        let pair = Pair::new().await;
        let (sent, received) = within(20, async {
            tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
        })
        .await;
        for side in [sent, received] {
            let told = side.unwrap_err().to_string();
            assert!(told.contains("b/index.html"), "{size}: {told}");
        }
        assert_eq!(names(&out.path().join("a")), ["index.html"]);
        for later in ["b", "c"] {
            assert!(names(&out.path().join(later)).is_empty());
        }
    }
}

/// The connection stops taking data first, and the reason comes after.
#[tokio::test]
async fn a_reason_that_comes_after_the_loss_is_still_found() {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 1, 16 * 1024 * 1024);
    let pair = Pair::new().await;
    let by_hand = async {
        let (mut transport, filled) = pair.receiver_parts().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.send(&PeerMessage::FileAccept).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(filled);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let reason = PeerMessage::Cancel {
            reason: "x".repeat(1000),
        };
        channel.send(&reason).await.unwrap();
    };
    let (sent, ()) = within(20, async { tokio::join!(pair.send(&files), by_hand) }).await;
    let told = sent.unwrap_err().to_string();
    assert_eq!(told.matches('x').count(), 200, "{told}");
}

/// The network takes no more data: a send that cannot finish ends too.
#[tokio::test]
async fn a_receiver_that_stops_reading_does_not_hold_the_sender() {
    let stuck = send_to(Receiver::StopsReading, 16 * 1024 * 1024).await;
    assert!(matches!(stuck, Err(AppError::IdleTimeout(2))), "{stuck:?}");
}

#[test]
fn planted_in_part_one() {
    assert_eq!("a".len(), 2);
}
