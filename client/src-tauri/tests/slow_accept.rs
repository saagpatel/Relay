// A person decides about an offer in their own time.

mod direct_pair;

use std::time::Duration;

use direct_pair::{make_files, names, within, Pair};

/// QUIC drops a quiet connection after 30 seconds. A person may take longer.
#[tokio::test]
async fn a_person_may_take_longer_than_a_quiet_connection_lasts() {
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 1, 2000);
    let pair = Pair::new().await;
    let (sent, received) = within(60, async {
        tokio::join!(
            pair.send(&files),
            pair.receive(out.path(), Duration::from_secs(33))
        )
    })
    .await;
    sent.unwrap();
    received.unwrap();
    assert_eq!(names(out.path()), ["file-0000.bin"]);
}
