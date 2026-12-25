// The app's sender with a receiver played by hand that says what it has.

mod direct_pair;

use std::time::Duration;

use direct_pair::{make_files, within, Pair, KEY};
use relay_lib::crypto::session_keys::Role;
use relay_lib::error::{AppError, AppResult};
use relay_lib::network::secure::{set_idle_limit, SecureChannel};
use relay_lib::protocol::messages::{AcceptBody, PeerMessage, ResumePoint};
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::resume::busy;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

const CHUNK: usize = 256 * 1024;

/// Send `count` files of `size` bytes to a receiver that names these points.
/// Returns what the sender said about each point, how many chunks came, how the
/// sender ended and what its screen was told.
async fn send(
    (count, size): (usize, usize),
    points: impl Fn(&[u8]) -> Vec<ResumePoint>,
) -> (Vec<bool>, usize, AppResult<()>, Vec<ProgressEvent>) {
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), count, size);
    let resume = points(&std::fs::read(&files[0].0).unwrap());
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        // It reads its disk for a while before it accepts.
        channel.send(&PeerMessage::Working).await.unwrap();
        let accept = AcceptBody {
            protocol_version: CURRENT_PROTOCOL_VERSION.into(),
            resume,
        };
        channel.send(&accept.to_message().unwrap()).await.unwrap();
        let (mut taken_up, mut chunks) = (Vec::new(), 0);
        while let Ok(message) = channel.recv().await {
            match message {
                PeerMessage::FileResume { taken, .. } => taken_up.push(taken),
                PeerMessage::FileChunk { .. } => chunks += 1,
                PeerMessage::FileComplete { file_index, .. } => {
                    // And before it confirms.
                    channel.send(&PeerMessage::Working).await.unwrap();
                    let confirm = PeerMessage::FileVerified { file_index };
                    channel.send(&confirm).await.unwrap();
                }
                _ => break,
            }
        }
        (taken_up, chunks)
    };
    let ((sent, events), (taken_up, chunks)) = within(60, async {
        tokio::join!(pair.send_resuming(&files, true), by_hand)
    })
    .await;
    (taken_up, chunks, sent, events)
}

fn point(file_index: u16, body: &[u8], bytes: usize) -> ResumePoint {
    let known = &body[..bytes.min(body.len())];
    ResumePoint {
        file_index,
        bytes: bytes as u64,
        sha256: Sha256::digest(known).into(),
    }
}

#[tokio::test]
async fn only_a_point_that_fits_is_taken() {
    let size = 2 * CHUNK + 10;
    for (bytes, taken, chunks) in [
        (CHUNK, true, 2),
        (2 * CHUNK, true, 1),
        (size, true, 0),
        (0, true, 3),
        // In the middle of a chunk, and behind the end.
        (CHUNK + 1, false, 3),
        (size + 1, false, 3),
        (3 * CHUNK, false, 3),
    ] {
        let (said, came, sent, events) = send((1, size), |body| vec![point(0, body, bytes)]).await;
        sent.unwrap();
        assert_eq!((said, came), (vec![taken], chunks), "{bytes}");
        let told = |name| {
            events
                .iter()
                .filter(|e| format!("{e:?}").starts_with(name))
                .count()
        };
        assert_eq!(told("Checking"), 2, "{bytes}");
        assert_eq!(told("FileRestarted"), usize::from(!taken), "{bytes}");
    }
    let wrong = |body: &[u8]| {
        let mut point = point(0, body, CHUNK);
        point.sha256[0] ^= 1;
        vec![point]
    };
    let (said, came, sent, _) = send((1, size), wrong).await;
    sent.unwrap();
    assert_eq!((said, came), (vec![false], 3));
}

#[tokio::test]
async fn points_that_do_not_fit_the_offer_end_the_transfer() {
    let unknown = |body: &[u8]| vec![point(1, body, 10)];
    let twice = |body: &[u8]| vec![point(0, body, 10), point(0, body, 10)];
    for points in [&unknown as &dyn Fn(&[u8]) -> Vec<ResumePoint>, &twice] {
        let (_, _, sent, _) = send((1, 10), points).await;
        assert!(matches!(sent, Err(AppError::Transfer(_))), "{sent:?}");
    }
}

/// The largest offer there is, with everything there already: the answer fits in
/// one message, and no chunk is sent.
#[tokio::test]
async fn an_answer_with_4096_points_is_taken() {
    let all = |body: &[u8]| (0..4096).map(|i| point(i, body, 0)).collect();
    let (said, came, sent, _) = send((4096, 0), all).await;
    sent.unwrap();
    assert_eq!((said, came), (vec![true; 4096], 0));
}

/// A receiver that reads for long says so again and again, and hears Cancel.
#[tokio::test]
async fn long_work_says_that_it_is_still_there() {
    set_idle_limit(Duration::from_secs(3));
    let pair = Pair::new().await;
    let cancel = CancellationToken::new();
    let working = async {
        let mut transport = pair.sender_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Sender).unwrap();
        let long = async {
            tokio::time::sleep(Duration::from_millis(3500)).await;
            Ok(7)
        };
        assert_eq!(busy(&mut channel, &cancel, long).await.unwrap(), 7);
        cancel.cancel();
        let never = std::future::pending::<AppResult<()>>();
        let stopped = busy(&mut channel, &cancel, never).await;
        assert!(matches!(stopped, Err(AppError::Cancelled)), "{stopped:?}");
        channel.linger(Duration::from_secs(1)).await;
    };
    let listening = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        let mut heard = 0;
        while let PeerMessage::Working = channel.recv().await.unwrap() {
            heard += 1;
        }
        heard
    };
    let ((), heard) = within(20, async { tokio::join!(working, listening) }).await;
    assert_eq!(heard, 3);
}
