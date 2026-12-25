// A broken transfer goes on with a new code. The first try is played by a
// sender that is gone after one whole file and most of the next; the second one
// is the app on both sides.

mod direct_pair;

use std::path::{Path, PathBuf};
use std::time::Duration;

use direct_pair::{make_files, names, offer, offer_as, within, Pair};
use relay_lib::crypto::aes_gcm::ChunkEncryptor;
use relay_lib::crypto::session_keys::SessionKeys;
use relay_lib::error::{AppError, AppResult};
use relay_lib::network::secure::SecureChannel;
use relay_lib::protocol::messages::{FileInfo, PeerMessage};
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::resume::allowed;
use sha2::{Digest, Sha256};

const CHUNK: usize = 256 * 1024;
/// Three whole chunks and a bit.
const SIZE: usize = 3 * CHUNK + 1000;
const SMALL: &str = "file-0000.bin";
const BIG: &str = "file-0001.bin";

struct Setting {
    _from: tempfile::TempDir,
    into: tempfile::TempDir,
    files: Vec<(PathBuf, FileInfo)>,
}

impl Setting {
    /// Two files, of which the first arrived, and two chunks and a half of the
    /// second.
    async fn broken() -> Self {
        let from = tempfile::tempdir().unwrap();
        let into = tempfile::tempdir().unwrap();
        let files = make_files(from.path(), 2, SIZE);
        let pair = Pair::new().await;
        let first_try = async {
            let mut transport = pair.sender_transport().await;
            let infos = files.iter().map(|(_, info)| info.clone()).collect();
            let (mut channel, keys) = offer(&mut transport, infos).await;
            for (file_index, chunks) in [(0u16, 4), (1, 2)] {
                let body = std::fs::read(&files[usize::from(file_index)].0).unwrap();
                let mut encryptor =
                    ChunkEncryptor::new(&keys.chunk, u32::from(file_index)).unwrap();
                for (chunk_index, chunk) in (0..).zip(body.chunks(CHUNK)).take(chunks) {
                    let (data, nonce) = encryptor.encrypt_chunk(chunk).unwrap();
                    let chunk = PeerMessage::FileChunk {
                        file_index,
                        chunk_index,
                        data,
                        nonce,
                    };
                    channel.send(&chunk).await.unwrap();
                }
                if file_index == 0 {
                    let sha256 = Sha256::digest(&body).into();
                    let complete = PeerMessage::FileComplete { file_index, sha256 };
                    channel.send(&complete).await.unwrap();
                    channel.recv().await.unwrap();
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let ((), received) = within(30, async {
            tokio::join!(first_try, pair.receive_keeping(into.path(), true))
        })
        .await;
        assert!(matches!(received, Err(AppError::ConnectionLost)));
        let this = Self {
            _from: from,
            into,
            files,
        };
        // A chunk that was cut off in the middle.
        let part = this.part().unwrap();
        let mut body = std::fs::read(&part).unwrap();
        assert_eq!(body.len(), 2 * CHUNK);
        body.extend([9; 100]);
        std::fs::write(&part, body).unwrap();
        this
    }

    fn part(&self) -> Option<PathBuf> {
        let kept = self.into.path().join(".relay-unfinished");
        let folder = std::fs::read_dir(kept).ok()?.next()?.unwrap().path();
        Some(folder.join("1.part"))
    }

    /// The second try with a sender played by hand. `between` happens after the
    /// accept, when the receiver has read everything and waits.
    async fn second_try_with(&self, between: impl Fn(&Path)) -> AppResult<()> {
        let pair = Pair::new().await;
        let by_hand = async {
            let mut transport = pair.sender_transport().await;
            let infos = self.files.iter().map(|(_, info)| info.clone()).collect();
            let (mut channel, keys) = offer(&mut transport, infos).await;
            between(&self.part().unwrap());
            for (file_index, from) in [(0u16, 4), (1, 2)] {
                let taken = true;
                let resume = PeerMessage::FileResume { file_index, taken };
                channel.send(&resume).await.unwrap();
                let body = std::fs::read(&self.files[usize::from(file_index)].0).unwrap();
                send_rest(&mut channel, &keys, file_index, &body, from).await;
            }
            channel.send(&PeerMessage::TransferComplete).await.ok();
            channel.linger(Duration::from_secs(3)).await;
        };
        let ((), received) = within(30, async {
            tokio::join!(by_hand, pair.receive_keeping(self.into.path(), true))
        })
        .await;
        received
    }

    async fn second_try(&self, resume: bool) -> (AppResult<()>, Vec<ProgressEvent>, AppResult<()>) {
        let pair = Pair::new().await;
        let ((sent, events), received) = within(30, async {
            tokio::join!(
                pair.send_resuming(&self.files, resume),
                pair.receive_keeping(self.into.path(), true)
            )
        })
        .await;
        (sent, events, received)
    }

    fn assert_complete(&self) {
        assert_eq!(names(self.into.path()), [SMALL, BIG]);
        for (path, info) in &self.files {
            let arrived = std::fs::read(self.into.path().join(&info.name)).unwrap();
            assert!(arrived == std::fs::read(path).unwrap(), "{}", info.name);
        }
    }
}

/// Send the chunks from number `from` on, and the end of the file. The other side
/// may have stopped by then.
async fn send_rest(
    channel: &mut SecureChannel<'_>,
    keys: &SessionKeys,
    file_index: u16,
    body: &[u8],
    from: u32,
) {
    let mut encryptor = ChunkEncryptor::new(&keys.chunk, u32::from(file_index)).unwrap();
    encryptor.start_at(from).unwrap();
    for (chunk_index, chunk) in (0u32..).zip(body.chunks(CHUNK)).skip(from as usize) {
        let (data, nonce) = encryptor.encrypt_chunk(chunk).unwrap();
        let chunk = PeerMessage::FileChunk {
            file_index,
            chunk_index,
            data,
            nonce,
        };
        channel.send(&chunk).await.ok();
    }
    let sha256 = Sha256::digest(body).into();
    let complete = PeerMessage::FileComplete { file_index, sha256 };
    channel.send(&complete).await.ok();
}

/// The first number of bytes that a progress event of this file showed.
fn started_at(events: &[ProgressEvent], file: &str) -> Option<u64> {
    events.iter().find_map(|event| match event {
        ProgressEvent::TransferProgress {
            current_file,
            bytes_transferred,
            ..
        } if current_file == file && *bytes_transferred > 0 => Some(*bytes_transferred),
        _ => None,
    })
}

fn restarted(events: &[ProgressEvent]) -> Vec<&str> {
    let mut names = Vec::new();
    for event in events {
        if let ProgressEvent::FileRestarted { name, .. } = event {
            names.push(name.as_str());
        }
    }
    names
}

fn change(path: &Path, at: usize) {
    let mut body = std::fs::read(path).unwrap();
    body[at] ^= 1;
    std::fs::write(path, body).unwrap();
}

#[tokio::test]
async fn it_goes_on_where_it_broke_and_sends_no_finished_file_again() {
    let setting = Setting::broken().await;
    let (sent, events, received) = setting.second_try(true).await;
    sent.unwrap();
    received.unwrap();
    setting.assert_complete();
    assert!(restarted(&events).is_empty());
    // What was there counts at once. A file that is sent begins with one chunk.
    let whole = SIZE as u64;
    assert_eq!(started_at(&events, SMALL), Some(whole));
    assert_eq!(started_at(&events, BIG), Some(whole + 2 * CHUNK as u64));
}

#[tokio::test]
async fn a_part_that_was_tampered_with_starts_again() {
    let setting = Setting::broken().await;
    change(&setting.part().unwrap(), CHUNK + 5);
    let (sent, events, received) = setting.second_try(true).await;
    sent.unwrap();
    received.unwrap();
    setting.assert_complete();
    assert_eq!(restarted(&events), [BIG]);
}

/// Same name and size, other contents: at the beginning, or only behind what
/// has arrived.
#[tokio::test]
async fn a_file_that_changed_at_the_sender_arrives_as_it_is_now() {
    for (at, starts_again) in [(5, true), (SIZE - 5, false)] {
        let setting = Setting::broken().await;
        change(&setting.files[1].0, at);
        let (sent, events, received) = setting.second_try(true).await;
        sent.unwrap();
        received.unwrap();
        setting.assert_complete();
        assert_eq!(!restarted(&events).is_empty(), starts_again);
    }
}

/// The person worked on the finished file, or the sender did. Nobody's version
/// is replaced, and what was kept stays for another try.
#[tokio::test]
async fn a_finished_file_is_never_replaced() {
    for changed_here in [true, false] {
        let setting = Setting::broken().await;
        let here = setting.into.path().join(SMALL);
        change(
            if changed_here {
                &here
            } else {
                &setting.files[0].0
            },
            7,
        );
        let before = std::fs::read(&here).unwrap();
        let (sent, _, received) = setting.second_try(true).await;
        assert!(sent.is_err() && received.is_err());
        assert!(std::fs::read(&here).unwrap() == before);
        assert!(setting.part().unwrap().exists());
    }
}

/// Hours can pass between the accept and the moment the sender gets to a file.
/// What counts is what is on the disk at the end.
#[tokio::test]
async fn a_part_that_changes_after_it_was_read_is_never_published() {
    let shorten = |part: &Path| std::fs::write(part, b"short").unwrap();
    let replace = |part: &Path| {
        let theirs = part.with_file_name("theirs");
        std::fs::write(&theirs, vec![1; SIZE]).unwrap();
        std::fs::rename(&theirs, part).unwrap();
    };
    let flip = |part: &Path| change(part, CHUNK + 5);
    let nothing = |_: &Path| {};
    for (what, between) in [
        ("shorter", &shorten as &dyn Fn(&Path)),
        ("replaced", &replace as &dyn Fn(&Path)),
        ("changed", &flip as &dyn Fn(&Path)),
        ("nothing", &nothing as &dyn Fn(&Path)),
    ] {
        let setting = Setting::broken().await;
        let part = setting.part().unwrap();
        let received = setting.second_try_with(between).await;
        if what == "nothing" {
            received.unwrap();
            setting.assert_complete();
            continue;
        }
        let saved = matches!(&received, Err(AppError::FileNotSaved { name, .. }) if name == BIG);
        assert!(saved, "{what}: {received:?}");
        assert!(!setting.into.path().join(BIG).exists(), "{what}");
        // Somebody else's file in that place is not ours to delete.
        assert_eq!(part.exists(), what == "replaced", "{what}");
    }
}

/// A 3.0.0 sender offers the same files. It cannot go on with the part, and the
/// part waits for one that can.
#[tokio::test]
async fn an_old_sender_leaves_what_is_kept_alone() {
    let setting = Setting::broken().await;
    std::fs::remove_file(setting.into.path().join(SMALL)).unwrap();
    let part = std::fs::read(setting.part().unwrap()).unwrap();
    let pair = Pair::new().await;
    let old = async {
        let mut transport = pair.sender_transport().await;
        let infos = setting.files.iter().map(|(_, i)| i.clone()).collect();
        let (mut channel, keys, answer) = offer_as("3.0.0", &mut transport, infos).await;
        assert!(matches!(answer, PeerMessage::FileAccept), "{answer:?}");
        for (file_index, (path, _)) in (0u16..).zip(&setting.files) {
            let body = std::fs::read(path).unwrap();
            send_rest(&mut channel, &keys, file_index, &body, 0).await;
            channel.recv().await.unwrap();
        }
        channel.send(&PeerMessage::TransferComplete).await.unwrap();
        channel.linger(Duration::from_secs(1)).await;
    };
    let ((), received) = within(30, async {
        tokio::join!(old, pair.receive_keeping(setting.into.path(), true))
    })
    .await;
    received.unwrap();
    assert!(std::fs::read(setting.part().unwrap()).unwrap() == part);
}

/// The finished file was moved away. It has a second name in the kept folder
/// for a moment only, and must not change where it is now.
#[tokio::test]
async fn a_finished_file_that_was_moved_is_sent_again_and_left_alone() {
    let setting = Setting::broken().await;
    let elsewhere = tempfile::tempdir().unwrap();
    let moved = elsewhere.path().join("moved");
    std::fs::rename(setting.into.path().join(SMALL), &moved).unwrap();
    // As if the program had ended between the two names.
    let kept = setting.part().unwrap().with_file_name("0.part");
    std::fs::hard_link(&moved, kept).unwrap();
    let before = std::fs::read(&moved).unwrap();
    let (sent, _, received) = setting.second_try(true).await;
    sent.unwrap();
    received.unwrap();
    setting.assert_complete();
    assert!(std::fs::read(&moved).unwrap() == before);
}

/// The setting is off at the sender: every part starts again, and a finished
/// file is not sent over the one that is there.
#[tokio::test]
async fn a_sender_without_the_setting_goes_on_with_nothing() {
    let setting = Setting::broken().await;
    let (sent, _, received) = setting.second_try(false).await;
    assert!(sent.is_err());
    assert!(matches!(received, Err(AppError::FileAgain(name)) if name == SMALL));
    std::fs::remove_file(setting.into.path().join(SMALL)).unwrap();
    let (sent, events, received) = setting.second_try(false).await;
    sent.unwrap();
    received.unwrap();
    setting.assert_complete();
    assert_eq!(restarted(&events), [BIG]);
}

/// Until resuming is proved nobody can switch this on, whatever the
/// window says. Switching it on has to change this test, too, on purpose.
#[test]
fn the_wish_to_keep_counts_for_nothing_until_resuming_is_proven() {
    assert!([Some(true), Some(false), None].map(allowed) == [false; 3]);
    // Both commands ask before they pass the wish on, and use it nowhere else.
    for command in [
        include_str!("../src/commands/send.rs"),
        include_str!("../src/commands/receive.rs"),
    ] {
        let start = command.find("pub async fn start_").unwrap();
        let end = start + command[start..].find("\n}\n").unwrap();
        let body = &command[start..end];
        assert_eq!(body.matches("keep_unfinished").count(), 2);
        assert_eq!(body.matches("allowed(keep_unfinished)").count(), 1);
    }
}

/// A sender that sends a chunk of a file without a word about the resume point.
#[tokio::test]
async fn a_chunk_past_an_unanswered_point_ends_the_transfer() {
    let setting = Setting::broken().await;
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        let infos = setting.files.iter().map(|(_, i)| i.clone()).collect();
        let (mut channel, keys) = offer(&mut transport, infos).await;
        let body = std::fs::read(&setting.files[1].0).unwrap();
        send_rest(&mut channel, &keys, 1, &body, 2).await;
        channel.linger(Duration::from_secs(3)).await;
    };
    let ((), received) = within(30, async {
        tokio::join!(by_hand, pair.receive_keeping(setting.into.path(), true))
    })
    .await;
    let told = received.unwrap_err().to_string();
    assert!(told.contains("resume point was passed over"), "{told}");
    assert_eq!(names(setting.into.path()), [SMALL]);
}
