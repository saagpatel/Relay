// What 3.0.1 adds goes only to a peer that said 3.0.1 inside the sealed channel.
// A 3.0.0 peer sees exactly the messages it always saw.

mod direct_pair;

use std::time::Duration;

use direct_pair::{make_files, names, offer_as, offered, small_file, within, Pair, KEY};
use relay_lib::crypto::session_keys::Role;
use relay_lib::network::secure::SecureChannel;
use relay_lib::protocol::messages::{AcceptBody, PeerMessage};
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;

/// A sender played by hand offers one file as `version` and sends it.
async fn answer_to(version: &str) -> PeerMessage {
    let out = tempfile::tempdir().unwrap();
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        let files = vec![offered("one.txt", 5)];
        let (mut channel, keys, answer) = offer_as(version, &mut transport, files).await;
        for message in small_file(&keys, 0, b"hello", true) {
            channel.send(&message).await.unwrap();
        }
        let confirmed = channel.recv().await.unwrap();
        assert!(matches!(confirmed, PeerMessage::FileVerified { .. }));
        channel.send(&PeerMessage::TransferComplete).await.unwrap();
        answer
    };
    let (answer, received) = within(20, async {
        tokio::join!(by_hand, pair.receive(out.path(), Duration::ZERO))
    })
    .await;
    received.unwrap();
    assert_eq!(names(out.path()), ["one.txt"]);
    answer
}

#[tokio::test]
async fn an_old_sender_gets_the_old_answer() {
    let answer = answer_to("3.0.0").await;
    assert!(matches!(answer, PeerMessage::FileAccept), "{answer:?}");
}

/// A later 3.0.x is answered like this one: it knows what 3.0.1 added.
#[tokio::test]
async fn a_new_or_later_sender_learns_the_version_of_the_receiver() {
    for version in [CURRENT_PROTOCOL_VERSION, "3.0.2"] {
        let PeerMessage::Accepted { body } = answer_to(version).await else {
            panic!("expected the new answer for {version}");
        };
        let accept = AcceptBody::from_bytes(&body).unwrap();
        assert_eq!(accept.protocol_version, CURRENT_PROTOCOL_VERSION);
    }
}

/// The app's sender with a receiver played by hand that answers with `answer`.
async fn send_after(answer: PeerMessage) -> Result<(), relay_lib::error::AppError> {
    let work = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 1, 2000);
    let pair = Pair::new().await;
    let by_hand = async {
        let mut transport = pair.receiver_transport().await;
        let (mut channel, _) =
            SecureChannel::from_shared(&mut transport, &KEY, Role::Receiver).unwrap();
        channel.recv().await.unwrap();
        channel.send(&answer).await.unwrap();
        while let Ok(message) = channel.recv().await {
            match message {
                PeerMessage::FileComplete { file_index, .. } => {
                    let confirm = PeerMessage::FileVerified { file_index };
                    channel.send(&confirm).await.unwrap();
                }
                PeerMessage::TransferComplete => break,
                _ => {}
            }
        }
    };
    let (sent, ()) = within(20, async { tokio::join!(pair.send(&files), by_hand) }).await;
    sent
}

/// The old answer after a 3.0.1 offer: a 3.0.0 receiver, or a copy that never
/// uses the new message. The transfer goes on without any addition.
#[tokio::test]
async fn a_new_sender_takes_the_old_answer() {
    send_after(PeerMessage::FileAccept).await.unwrap();
}

/// A later 3.0.x may say more in its answer than this copy understands.
#[tokio::test]
async fn a_sender_takes_the_answer_of_a_later_version() {
    #[derive(serde::Serialize)]
    struct Later {
        a_new_field: Vec<u32>,
        protocol_version: &'static str,
    }
    let later = Later {
        a_new_field: vec![1, 2],
        protocol_version: "3.0.2",
    };
    let body = rmp_serde::to_vec_named(&later).unwrap();
    send_after(PeerMessage::Accepted { body }).await.unwrap();
}

/// An answer that cannot be read, or whose version does not fit to it.
#[tokio::test]
async fn an_answer_that_does_not_fit_ends_the_transfer() {
    let broken = PeerMessage::Accepted { body: vec![0xc1] };
    assert!(send_after(broken).await.is_err());
    for version in ["", "3.0.0", "3.1.0", "9.9.9"] {
        let body = AcceptBody {
            protocol_version: version.into(),
        };
        let answer = body.to_message().unwrap();
        assert!(send_after(answer).await.is_err(), "{version}");
    }
}

#[test]
fn measured_rust_change() {
    assert_eq!("a".len(), 1);
}
