// A big file that goes on through the relay, with others behind it, on a
// receiver whose disk is slow. Uses the real signaling server.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use std::io::Write;

use relay_lib::commands::receive::run_receive_with_route;
use relay_lib::commands::send::run_send_with_route;
use relay_lib::network::lock::KxPolicy;
use relay_lib::network::quic::QuicEndpoint;
use relay_lib::network::signaling::SignalingClient;
use relay_lib::network::transport::Route;
use relay_lib::protocol::messages::FileInfo;
use relay_lib::transfer::code::TransferCode;
use relay_lib::transfer::progress::ProgressEvent;
use relay_lib::transfer::resume::set_slow_second_reading;
use relay_lib::transfer::unfinished::{manifest_hash, Unfinished};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// The real server, stopped when this is dropped.
struct Server(Child, String);

impl Server {
    async fn start(folder: &std::path::Path) -> Self {
        let binary = folder.join("server");
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/../../server");
        let built = Command::new("go")
            .args(["build", "-o"])
            .arg(&binary)
            .arg(".")
            .current_dir(source)
            .status()
            .unwrap();
        assert!(built.success());
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap().to_string();
        drop(free);
        let child = Command::new(binary)
            .args(["-addr", &address])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self(child, format!("ws://{address}"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// The server gives up on a receiver that takes nothing for ten seconds. The
/// second reading takes 15 here, and 28 MB wait behind the file.
#[tokio::test]
async fn a_slow_second_reading_does_not_end_a_transfer_through_the_relay() {
    const SIZE: usize = 4 * 1024 * 1024;
    let slow = Duration::from_secs(15);
    let work = tempfile::tempdir().unwrap();
    let (from, into) = (work.path().join("from"), work.path().join("into"));
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&into).unwrap();
    let body = |i: usize| -> Vec<u8> { (0..SIZE).map(|b| (b * 31 + i * 7) as u8).collect() };
    let (mut paths, mut infos) = (Vec::new(), Vec::new());
    for i in 0..8 {
        let name = format!("{i}.bin");
        std::fs::write(from.join(&name), body(i)).unwrap();
        paths.push(from.join(&name));
        infos.push(FileInfo {
            name,
            size: SIZE as u64,
            relative_path: None,
        });
    }
    // Half of the first file is there from an earlier try.
    let mut kept = Unfinished::start(&into, &manifest_hash(&infos))
        .unwrap()
        .unwrap();
    let (_, mut part) = kept.new_part(0).unwrap();
    part.write_all(&body(0)[..SIZE / 2]).unwrap();
    kept.keep();

    let server = Server::start(work.path()).await;
    set_slow_second_reading(slow);
    let quic = QuicEndpoint::new_with(0, false).await.unwrap();
    let mut signaling = SignalingClient::allocate(&server.1).await.unwrap();
    let address = quic.local_addr().unwrap();
    signaling.register("sender", Some(address)).await.unwrap();
    let nameplate = signaling.wait_for_allocation().await.unwrap();
    let code = TransferCode::generate(nameplate).to_code_string();
    let (send_tx, mut sent_events) = mpsc::unbounded_channel::<ProgressEvent>();
    let (receive_tx, _events) = mpsc::unbounded_channel::<ProgressEvent>();
    let (accept, accepted) = oneshot::channel();
    accept.send(true).unwrap();
    let started = Instant::now();
    let send = run_send_with_route(
        paths,
        quic,
        &code,
        signaling,
        ("s".into(), send_tx),
        CancellationToken::new(),
        Route::RelayOnly,
        true,
    );
    let receive = run_receive_with_route(
        "r".into(),
        into.clone(),
        &code,
        &server.1,
        receive_tx,
        accepted,
        CancellationToken::new(),
        KxPolicy::Preferred,
        Route::RelayOnly,
        true,
    );
    let both = async { tokio::join!(send, receive) };
    let (sent, received) = tokio::time::timeout(Duration::from_secs(90), both)
        .await
        .unwrap();
    received.unwrap();
    sent.unwrap();
    // It went on, so there was a second reading.
    assert!(started.elapsed() >= slow, "{:?}", started.elapsed());
    let restarted = std::iter::from_fn(|| sent_events.try_recv().ok())
        .any(|event| matches!(event, ProgressEvent::FileRestarted { .. }));
    assert!(!restarted);
    for (i, info) in infos.iter().enumerate() {
        assert!(std::fs::read(into.join(&info.name)).unwrap() == body(i));
    }
    assert_eq!(std::fs::read_dir(&into).unwrap().count(), 8);
}
