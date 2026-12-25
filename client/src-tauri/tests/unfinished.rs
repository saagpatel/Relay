// What stays on the disk when a transfer ends in each possible way.

mod direct_pair;

use std::path::Path;
use std::time::Duration;

use direct_pair::{names, offer, offer_as, offered, small_file, within, Pair};
use relay_lib::error::AppError;
use relay_lib::network::transport::Transport;
use relay_lib::protocol::messages::{write_frame, PeerMessage};
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;
use relay_lib::transfer::unfinished::{manifest_hash, Unfinished};
use tokio_util::sync::CancellationToken;

const KEPT: &str = ".relay-unfinished";

/// How a sender played by hand ends after one file and half of the next.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// It is gone.
    Break,
    /// The person there pressed Cancel.
    Withdraw,
    /// A frame arrives that was changed on the way.
    Forged,
    /// The same, and the person here presses Cancel while this side parts.
    ForgedThenCancel,
    /// It sends the second file with a wrong checksum.
    Damage,
    /// It sends everything and says goodbye.
    Finish,
    /// It stays, and the person here presses Cancel.
    Cancel,
}

async fn receive(end: End, keep: bool, into: &Path) -> Result<(), AppError> {
    let pair = Pair::new().await;
    let files = vec![offered("whole.txt", 5), offered("half.txt", 5)];
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        let (mut channel, keys) = offer(&mut transport, files).await;
        for message in small_file(&keys, 0, b"hello", true) {
            channel.send(&message).await.unwrap();
        }
        channel.recv().await.unwrap();
        let [chunk, complete] = small_file(&keys, 1, b"world", end != End::Damage);
        channel.send(&chunk).await.unwrap();
        // Give the chunk time to reach the disk.
        tokio::time::sleep(Duration::from_millis(300)).await;
        match end {
            End::Break => {}
            End::Forged | End::ForgedThenCancel => {
                let Transport::Direct { send, .. } = &mut transport else {
                    panic!("the pair is connected directly");
                };
                write_frame(send, &[7; 64]).await.unwrap();
                std::future::pending().await
            }
            End::Cancel => std::future::pending().await,
            End::Withdraw => {
                let reason = "cancelled by sender".into();
                channel.send(&PeerMessage::Cancel { reason }).await.unwrap();
                channel.linger(Duration::from_secs(1)).await;
            }
            End::Damage | End::Finish => {
                channel.send(&complete).await.unwrap();
                if end == End::Finish {
                    channel.recv().await.unwrap();
                    channel.send(&PeerMessage::TransferComplete).await.unwrap();
                }
                channel.linger(Duration::from_secs(1)).await;
            }
        }
    };
    let receiving = async {
        let cancel = CancellationToken::new();
        let person = cancel.clone();
        if matches!(end, End::Cancel | End::ForgedThenCancel) {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                person.cancel();
            });
        }
        pair.receive_until(into, keep, cancel).await
    };
    within(30, async {
        tokio::pin!(receiving);
        tokio::select! {
            result = &mut receiving => result,
            () = by_hand => receiving.await,
        }
    })
    .await
}

#[tokio::test]
async fn only_a_broken_connection_leaves_something_and_only_if_wanted() {
    for (end, keep, stays) in [
        (End::Break, true, true),
        (End::Break, false, false),
        (End::Forged, true, true),
        (End::ForgedThenCancel, true, false),
        (End::Withdraw, true, false),
        (End::Damage, true, false),
        (End::Finish, true, false),
        (End::Cancel, true, false),
        (End::Cancel, false, false),
    ] {
        let out = tempfile::tempdir().unwrap();
        let result = receive(end, keep, out.path()).await;
        match end {
            End::Finish => assert!(result.is_ok(), "{result:?}"),
            End::Cancel | End::ForgedThenCancel => {
                assert!(matches!(result, Err(AppError::Cancelled)), "{result:?}")
            }
            End::Forged => assert!(matches!(result, Err(AppError::Crypto(_)))),
            End::Withdraw => assert!(matches!(result, Err(AppError::Transfer(_)))),
            End::Break => assert!(matches!(result, Err(AppError::ConnectionLost))),
            End::Damage => assert!(matches!(result, Err(AppError::FileNotSaved { .. }))),
        }
        let mut expected = vec!["whole.txt"];
        if end == End::Finish {
            expected.insert(0, "half.txt");
        }
        if stays {
            expected.insert(0, KEPT);
        }
        assert_eq!(names(out.path()), expected);
        assert_eq!(
            std::fs::read(out.path().join("whole.txt")).unwrap(),
            b"hello"
        );
        if stays {
            let id = manifest_hash(&[offered("whole.txt", 5), offered("half.txt", 5)]);
            let id: String = id[..16].iter().map(|b| format!("{b:02x}")).collect();
            let folder = out.path().join(KEPT).join(id);
            assert_eq!(names(&folder), ["1.part", "record.jsonl"]);
            assert_eq!(std::fs::read(folder.join("1.part")).unwrap(), b"world");
        }
    }
}

/// An old kept transfer in the folder: deleted by the next receive if keeping
/// is on. Off means off: then nothing there is touched.
#[tokio::test]
async fn an_expired_transfer_goes_only_while_keeping_is_on() {
    for keep in [false, true] {
        let out = tempfile::tempdir().unwrap();
        let old = out.path().join(KEPT).join("ab".repeat(16));
        std::fs::create_dir_all(&old).unwrap();
        let manifest = "ab".repeat(32);
        let record = format!(
            "{{\"at\":1,\"relay\":{{\"manifest\":\"{manifest}\"}}}}\n\
             {{\"at\":1,\"part\":{{\"index\":0}}}}\n"
        );
        std::fs::write(old.join("record.jsonl"), record).unwrap();
        std::fs::write(old.join("0.part"), b"old").unwrap();
        let received = receive(End::Finish, keep, out.path()).await;
        received.unwrap();
        assert_eq!(old.join("0.part").exists(), !keep);
        assert_eq!(out.path().join(KEPT).exists(), !keep);
    }
}

/// A sender may not write into the place where parts are kept.
#[tokio::test]
async fn an_offer_into_the_kept_folder_is_refused() {
    for path in [
        ".relay-unfinished/x/record.jsonl",
        ".Relay-Unfinished/a",
        "holiday/.relay-unfinished/x/record.jsonl",
        // Other names, but the same file on a Mac's disk.
        ".relay-unfini\u{17f}hed",
        "holiday/.relay-un\u{fb01}nished",
    ] {
        let out = tempfile::tempdir().unwrap();
        let pair = Pair::new().await;
        let mut file = offered("a", 5);
        file.relative_path = Some(path.into());
        let by_hand = async {
            let mut transport = pair.sender_transport().await;
            let (mut channel, _keys, _answer) =
                offer_as(CURRENT_PROTOCOL_VERSION, &mut transport, vec![file]).await;
            channel.linger(Duration::from_secs(5)).await;
        };
        let ((), received) = within(20, async {
            tokio::join!(by_hand, pair.receive_keeping(out.path(), true))
        })
        .await;
        assert!(received.is_err(), "{path}");
        assert!(names(out.path()).is_empty(), "{path}");
    }
}

/// A disk without second names for a file, like exFAT and FAT. Run by hand with
/// such a disk: RELAY_TEST_DISK=/Volumes/STICK cargo test -- --ignored
#[test]
#[ignore = "needs a disk without hard links"]
fn nothing_is_kept_on_a_disk_without_second_names() {
    let disk = std::env::var("RELAY_TEST_DISK").unwrap();
    let folder = tempfile::tempdir_in(disk).unwrap();
    let started = Unfinished::start(folder.path(), &[7; 32]);
    assert!(started.is_err(), "{started:?}");
    assert!(names(folder.path()).is_empty());
}
