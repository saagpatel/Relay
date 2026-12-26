// The place where a broken transfer will be kept.

mod direct_pair;

use std::time::Duration;

use direct_pair::{names, offer_as, offered, within, Pair};
use relay_lib::protocol::messages::PeerMessage;
use relay_lib::protocol::version::CURRENT_PROTOCOL_VERSION;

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
            // After the refusal arrives, let the receiver see the sender close.
            offer_as(CURRENT_PROTOCOL_VERSION, &mut transport, vec![file])
                .await
                .2
        };
        let (answer, received) = within(20, async {
            tokio::join!(by_hand, pair.receive(out.path(), Duration::ZERO))
        })
        .await;
        assert!(
            matches!(answer, PeerMessage::Cancel { .. }),
            "{path}: {answer:?}"
        );
        assert!(received.is_err(), "{path}");
        assert!(
            received
                .unwrap_err()
                .to_string()
                .contains("keeps for itself"),
            "{path}"
        );
        assert!(names(out.path()).is_empty(), "{path}");
    }
}

/// Nor through a link that leads there.
#[cfg(unix)]
#[tokio::test]
async fn an_offer_through_a_link_into_the_kept_folder_is_refused() {
    let out = tempfile::tempdir().unwrap();
    let kept = out.path().join(".relay-unfinished");
    std::fs::create_dir(&kept).unwrap();
    std::os::unix::fs::symlink(&kept, out.path().join("link")).unwrap();
    let pair = Pair::new().await;
    let mut file = offered("x", 5);
    file.relative_path = Some("link/x".into());
    let by_hand = async {
        let mut transport = pair.sender_transport().await;
        offer_as(CURRENT_PROTOCOL_VERSION, &mut transport, vec![file])
            .await
            .2
    };
    let (answer, received) = within(20, async {
        tokio::join!(by_hand, pair.receive(out.path(), Duration::ZERO))
    })
    .await;
    assert!(matches!(answer, PeerMessage::Cancel { .. }), "{answer:?}");
    let told = received.unwrap_err().to_string();
    assert!(told.contains("keeps for itself"), "{told}");
    assert!(names(&kept).is_empty());
}
