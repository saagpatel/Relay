// The sender keeps up to 32 files in flight. That may change the speed of a
// transfer and nothing else: a damaged file still stops it and is named on both
// sides, and stopping leaves no half files.

mod direct_pair;

use std::time::{Duration, Instant};

use direct_pair::{make_files, names, within, Pair, KEY};
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::AppError;
use relay_lib::network::secure::{set_idle_limit, SecureChannel};
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::{receiver, sender};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const AT_ONCE: Duration = Duration::ZERO;

fn short_limit() {
    set_idle_limit(Duration::from_secs(2));
}

/// More files than fit in the window arrive identical.
#[tokio::test]
async fn more_files_than_the_window_holds_arrive_identical() {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut files = make_files(work.path(), 80, 3000);
    // An empty file has no chunk at all.
    std::fs::write(&files[40].0, b"").unwrap();
    files[40].1.size = 0;
    let pair = Pair::new().await;
    let (sent, received) = within(60, async {
        tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
    })
    .await;
    sent.unwrap();
    received.unwrap();
    assert_eq!(names(out.path()), names(work.path()));
    for (path, info) in &files {
        let arrived = std::fs::read(out.path().join(&info.name)).unwrap();
        assert_eq!(arrived, std::fs::read(path).unwrap(), "{}", info.name);
    }
}

/// Send to a receiver played by hand that accepts the offer and then does
/// `rest`. Returns what the sender reported.
async fn send_to<F>(count: usize, size: usize, rest: F) -> Result<(), AppError>
where
    F: AsyncFnOnce(&mut SecureChannel<'_>),
{
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), count, size);
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        channel.send(&PeerMessage::FileAccept).await.unwrap();
        rest(&mut channel).await;
        // Read on until the sender leaves.
        channel.linger(Duration::from_secs(20)).await;
    };
    let (sent, ()) = within(60, async { tokio::join!(pair.send(&files), by_hand) }).await;
    sent
}

/// Without a single confirmation the sender stops after 32 files, and gives up.
#[tokio::test]
async fn at_most_32_files_are_sent_before_the_first_is_confirmed() {
    let mut whole = 0;
    let sent = send_to(50, 100, async |channel| {
        while let Ok(message) = channel.recv_within(Duration::from_secs(1)).await {
            whole += u32::from(matches!(message, PeerMessage::FileComplete { .. }));
        }
    })
    .await;
    assert_eq!(whole, 32);
    assert!(matches!(sent, Err(AppError::IdleTimeout(2))), "{sent:?}");
}

/// Behind a file of 64 MiB nothing goes out until it is confirmed: the receiver
/// takes nothing from the network while it flushes that file to its disk.
#[tokio::test]
async fn nothing_is_sent_behind_a_big_file_before_it_is_confirmed() {
    let sent = send_to(2, 64 * 1024 * 1024, async |channel| {
        for file in 0..2 {
            loop {
                if let PeerMessage::FileComplete { file_index, .. } = channel.recv().await.unwrap()
                {
                    assert_eq!(file_index, file);
                    break;
                }
            }
            let early = channel.recv_within(Duration::from_secs(1)).await;
            assert!(matches!(early, Err(AppError::IdleTimeout(1))), "{early:?}");
            let confirm = PeerMessage::FileVerified { file_index: file };
            channel.send(&confirm).await.unwrap();
        }
    })
    .await;
    sent.unwrap();
}

/// A confirmation for a file that was not sent yet proves nothing.
#[tokio::test]
async fn a_confirmation_ahead_of_its_file_is_refused() {
    let sent = send_to(3, 4 * 1024 * 1024, async |channel| {
        for file_index in 0..3 {
            let confirm = PeerMessage::FileVerified { file_index };
            channel.send(&confirm).await.unwrap();
        }
    })
    .await;
    assert!(matches!(sent, Err(AppError::Transfer(_))), "{sent:?}");
}

/// One file that takes much longer than the idle limit to send: nothing can be
/// confirmed meanwhile, and that is not silence.
#[tokio::test]
async fn a_big_file_on_a_slow_link_is_not_taken_for_silence() {
    let sent = send_to(1, 12 * 1024 * 1024, async |channel| loop {
        tokio::time::sleep(Duration::from_millis(120)).await;
        if let PeerMessage::FileComplete { file_index, .. } = channel.recv().await.unwrap() {
            let confirm = PeerMessage::FileVerified { file_index };
            channel.send(&confirm).await.unwrap();
            break;
        }
    })
    .await;
    sent.unwrap();
}

/// The receiver takes no more data in the middle of a big file, and only later
/// says why, or never. The sender reports the reason, or gives up.
#[tokio::test]
async fn the_reason_for_a_stop_reaches_a_busy_sender() {
    short_limit();
    for reason in [Some("no room left"), None] {
        let work = tempfile::tempdir().unwrap();
        let files = make_files(work.path(), 1, 16 * 1024 * 1024);
        let pair = Pair::new().await;
        let (done, finished) = oneshot::channel();
        let sending = async {
            let sent = pair.send(&files).await;
            done.send(()).unwrap();
            sent
        };
        let by_hand = async {
            let (mut transport, filled) = pair.receiver_parts().await;
            let (mut channel, _) =
                SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
            channel.send(&PeerMessage::FileAccept).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(filled);
            tokio::time::sleep(Duration::from_millis(300)).await;
            if let Some(reason) = reason.map(String::from) {
                let cancel = PeerMessage::Cancel { reason };
                channel.send(&cancel).await.unwrap();
            }
            // Keep the silent peer open until the sender decides. Closing it
            // first could give the sender a different reason to stop.
            within(8, finished).await.unwrap();
        };
        let (sent, ()) = within(20, async { tokio::join!(sending, by_hand) }).await;
        let told = sent.unwrap_err().to_string();
        assert!(told.contains(reason.unwrap_or("went silent")), "{told}");
    }
}

/// File 20 of 50 is not the one that was offered any more, shorter or longer,
/// while later files are already on their way. Both sides name it, the files
/// before it stay, nothing else does.
#[tokio::test]
async fn a_damaged_file_inside_the_window_is_named_on_both_sides() {
    short_limit();
    for size in [9, 5000] {
        let work = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let files = make_files(work.path(), 50, 3000);
        std::fs::write(&files[20].0, vec![1; size]).unwrap();
        let pair = Pair::new().await;
        let (sent, received) = within(60, async {
            tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
        })
        .await;
        for side in [sent, received] {
            let told = side.unwrap_err().to_string();
            assert!(told.contains("file-0020.bin"), "{size}: {told}");
        }
        let expected: Vec<String> = (0..20).map(|i| format!("file-{i:04}.bin")).collect();
        assert_eq!(names(out.path()), expected);
    }
}

/// File 20 cannot be read on the sender's computer. The files that are already on
/// their way arrive, and the receiver hears that it was not the network.
#[tokio::test]
async fn a_file_that_cannot_be_read_does_not_throw_away_the_ones_before_it() {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 50, 100_000);
    std::fs::remove_file(&files[20].0).unwrap();
    let pair = Pair::new().await;
    let (sent, received) = within(60, async {
        tokio::join!(pair.send(&files), pair.receive(out.path(), AT_ONCE))
    })
    .await;
    assert!(matches!(sent, Err(AppError::Io(_))), "{sent:?}");
    let told = received.unwrap_err().to_string();
    assert!(
        told.contains("stopped: an error, shown on the sender's screen"),
        "{told}"
    );
    let expected: Vec<String> = (0..20).map(|i| format!("file-{i:04}.bin")).collect();
    assert_eq!(names(out.path()), expected);
}

/// Cancelling in the middle of a big file leaves nothing behind.
#[tokio::test]
async fn cancelling_leaves_no_half_files() {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 3, 8 * 1024 * 1024);
    let pair = Pair::new().await;
    let (tx, mut progress) = mpsc::unbounded_channel::<ProgressEvent>();
    let (accept, accepted) = oneshot::channel();
    accept.send(true).unwrap();
    let cancel = CancellationToken::new();
    let receive = async {
        let mut transport = pair.receiver_transport().await;
        let (into, cancel) = (out.path().to_path_buf(), cancel.clone());
        receiver::run_receive("r".into(), into, &mut transport, KEY, tx, accepted, cancel).await
    };
    let press_cancel = async {
        while let Some(event) = progress.recv().await {
            if matches!(event, ProgressEvent::TransferProgress { .. }) {
                cancel.cancel();
            }
        }
    };
    let (sent, received, ()) = within(60, async {
        tokio::join!(pair.send(&files), receive, press_cancel)
    })
    .await;
    assert!(matches!(received, Err(AppError::Cancelled)), "{received:?}");
    assert!(sent.is_err(), "the sender should have stopped too");
    assert!(names(out.path()).is_empty(), "{:?}", names(out.path()));
}

/// The sender's screen hears that the other side accepted before the first file
/// is read, and hears of no progress before that.
#[tokio::test]
async fn the_screen_learns_of_the_accept_before_the_first_byte() {
    short_limit();
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 2, 1000);
    let pair = Pair::new().await;
    let (tx, mut progress) = mpsc::unbounded_channel::<ProgressEvent>();
    let send = async {
        let mut transport = pair.sender_transport().await;
        let (paths, infos) = files.iter().cloned().unzip();
        let cancel = CancellationToken::new();
        sender::run_send("s".into(), paths, infos, &mut transport, KEY, tx, cancel).await
    };
    let first = async {
        loop {
            if let ProgressEvent::TransferProgress {
                bytes_transferred,
                bytes_total,
                current_file,
                ..
            } = progress.recv().await.unwrap()
            {
                break (bytes_transferred, bytes_total, current_file, Instant::now());
            }
        }
    };
    let started = Instant::now();
    let accept_after = Duration::from_millis(700);
    let (sent, received, (moved, total, file, at)) = within(20, async {
        tokio::join!(send, pair.receive(out.path(), accept_after), first)
    })
    .await;
    sent.unwrap();
    received.unwrap();
    assert_eq!((moved, total, file.as_str()), (0, 2000, "file-0000.bin"));
    assert!(
        at - started >= accept_after,
        "the screen heard it too early"
    );
}
