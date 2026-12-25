// The place where a broken transfer will be kept.

mod direct_pair;

use std::time::Duration;

use direct_pair::{names, offer_as, offered, within, Pair};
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
            let (mut channel, _keys, _answer) =
                offer_as(CURRENT_PROTOCOL_VERSION, &mut transport, vec![file]).await;
            channel.linger(Duration::from_secs(5)).await;
        };
        let ((), received) = within(20, async {
            tokio::join!(by_hand, pair.receive(out.path(), Duration::ZERO))
        })
        .await;
        assert!(received.is_err(), "{path}");
        assert!(names(out.path()).is_empty(), "{path}");
    }
}
