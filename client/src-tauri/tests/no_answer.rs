// A person at the receiver who never answers. In a file of its own, because the
// limit is shared by the process and has to be very short here.

mod direct_pair;

use std::time::Duration;

use direct_pair::{make_files, within, Pair};
use relay_lib::error::AppError;
use relay_lib::network::secure::set_idle_limit;

#[tokio::test]
async fn a_person_who_never_answers_is_not_called_a_silent_network() {
    // The sender waits twenty times as long for a person: 4 seconds.
    set_idle_limit(Duration::from_millis(200));
    let work = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let files = make_files(work.path(), 1, 100);
    let pair = Pair::new().await;
    let never = Duration::from_secs(1000);
    let sent = within(20, async {
        tokio::select! {
            sent = pair.send(&files) => sent,
            _ = pair.receive(out.path(), never) => panic!("the receiver ended first"),
        }
    })
    .await;
    assert!(matches!(sent, Err(AppError::NoAnswer)), "{sent:?}");
}
