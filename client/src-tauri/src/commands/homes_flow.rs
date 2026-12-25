//! The whole send and receive flow between pretend homes (`network/routers.rs`),
//! over the real signaling server and the real QUIC code. Test code only.

use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::future::join_all;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::receive::run_receive_with_signaling;
use super::send::run_send_with_signaling;
use crate::network::homes::OwnEnd;
use crate::network::lock::KxPolicy;
use crate::network::quic::QuicEndpoint;
use crate::network::routers::{Habit, Socket, World};
use crate::network::signaling::SignalingClient;
use crate::transfer::code::TransferCode;
use crate::transfer::progress::ProgressEvent;

struct Server(Child, String);

impl Server {
    async fn start() -> Self {
        static BUILT: OnceLock<PathBuf> = OnceLock::new();
        let binary = BUILT.get_or_init(|| {
            if let Some(ready) = std::env::var_os("RELAY_SERVER_BIN") {
                return ready.into();
            }
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
            let built = Command::new("go")
                .args(["build", "-o", "relay-server", "."])
                .current_dir(&dir)
                .status();
            assert!(built.unwrap().success());
            dir.join("relay-server")
        });
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let child = Command::new(binary)
            .args(["-addr", &address.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let server = Self(child.unwrap(), format!("ws://{address}"));
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(address).await.is_ok() {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the server did not start");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// What a side hears of its outside address: nothing with the setting off. With it
/// on the truth, or what somebody on the way has made of it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hears {
    Nothing,
    Truth,
    Lie,
}
use Hears::*;

/// One side's end. A lie names a place where nobody is, another one for each side.
fn end(socket: Arc<Socket>, hears: Hears, side: u8) -> OwnEnd {
    let outside = match hears {
        Nothing => None,
        Truth => Some(socket.seen_from_outside()),
        Lie => Some(SocketAddrV4::new([198, 51, 100, 7 + side].into(), 40_001)),
    };
    let endpoint = QuicEndpoint::on_pretend_socket(socket, KxPolicy::Preferred).unwrap();
    OwnEnd::Ready(Box::new(endpoint), outside)
}

/// The one connection that was announced.
fn path(mut events: mpsc::UnboundedReceiver<ProgressEvent>) -> String {
    let paths = std::iter::from_fn(|| events.try_recv().ok()).filter_map(|event| match event {
        ProgressEvent::ConnectionTypeChanged {
            connection_type, ..
        } => Some(connection_type),
        _ => None,
    });
    let found: Vec<_> = paths.collect();
    assert_eq!(found.len(), 1);
    found[0].clone()
}

/// Sends a file from one end to the other. It must arrive whatever the path is,
/// and both sides must name the same one, which is returned.
async fn transfer(server: &Server, sender: OwnEnd, receiver: OwnEnd) -> String {
    let (out, into) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = out.path().join("photo.bin");
    let bytes: Vec<u8> = (0..700_000u32).map(|n| (n * 31 % 251) as u8).collect();
    std::fs::write(&file, &bytes).unwrap();

    let mut signaling = SignalingClient::allocate(&server.1).await.unwrap();
    let told = Some(sender.local_addr().unwrap());
    signaling.register("sender", told).await.unwrap();
    let nameplate = signaling.wait_for_allocation().await.unwrap();
    let code = TransferCode::generate(nameplate).to_code_string();
    let (send_tx, send_rx) = mpsc::unbounded_channel();
    let (receive_tx, receive_rx) = mpsc::unbounded_channel();
    let (accept, accepted) = oneshot::channel();
    accept.send(true).unwrap();
    let (files, screen) = (vec![file], ("s".into(), send_tx));
    let (cancel, folder) = (CancellationToken::new(), into.path().to_path_buf());
    let send = run_send_with_signaling(files, sender, &code, signaling, screen, cancel.clone());
    let (id, url, tx) = ("r".into(), &server.1, receive_tx);
    let receive =
        run_receive_with_signaling(id, folder, &code, url, tx, accepted, cancel, receiver);
    let both = async { tokio::join!(send, receive) };
    let both = tokio::time::timeout(Duration::from_secs(40), both).await;
    let (sent, received) = both.expect("the transfer hangs");
    sent.unwrap();
    received.unwrap();
    assert!(std::fs::read(into.path().join("photo.bin")).unwrap() == bytes);
    let path = path(send_rx);
    assert_eq!(path, self::path(receive_rx));
    path
}

const FRIENDLY: Habit = Habit::Friendly;

async fn case(server: &Server, habits: [Habit; 2], one_home: bool, hear: [Hears; 2]) -> String {
    let world = Arc::new(World::default());
    let [one, two] = habits.map(|habit| world.home(habit));
    let sender = world.computer(one, "192.168.1.20:50000");
    let receiver = match one_home {
        true => world.computer(one, "192.168.1.31:50000"),
        false => world.computer(two, "192.168.1.20:50000"),
    };
    transfer(server, end(sender, hear[0], 0), end(receiver, hear[1], 1)).await
}

fn all_that_two_can_hear() -> impl Iterator<Item = [Hears; 2]> {
    let each = [Nothing, Truth, Lie];
    each.into_iter()
        .flat_map(move |one| each.map(|two| [one, two]))
}

/// Nothing ends worse with the setting on: in one home the connection is direct,
/// whatever the two hear. Two homes connect if both hear the truth.
#[tokio::test]
async fn the_connection_is_direct_in_one_home_and_with_true_answers_in_two() {
    let server = Server::start().await;
    for hear in all_that_two_can_hear() {
        let path = case(&server, [FRIENDLY; 2], true, hear).await;
        assert_eq!(path, "direct", "{hear:?}");
    }
    let path = case(&server, [FRIENDLY; 2], false, [Truth; 2]).await;
    assert_eq!(path, "direct");
}

#[tokio::test]
async fn otherwise_the_relay_carries_the_file_as_before() {
    let server = Server::start().await;
    let mut cases: Vec<_> = all_that_two_can_hear()
        .filter(|hear| *hear != [Truth; 2])
        .map(|hear| ([FRIENDLY; 2], hear))
        .collect();
    cases.push(([FRIENDLY, Habit::Blocking], [Truth; 2]));
    cases.push(([Habit::Blocking, FRIENDLY], [Truth; 2]));
    let paths = cases
        .iter()
        .map(|(habits, hear)| case(&server, *habits, false, *hear));
    assert_eq!(join_all(paths).await, vec!["relay"; cases.len()]);
}
