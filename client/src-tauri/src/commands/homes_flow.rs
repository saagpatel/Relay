//! The whole send and receive flow between pretend homes (`network/routers.rs`),
//! over the real signaling server and the real QUIC code. Test code only.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::receive::run_receive_with_signaling;
use super::send::run_send_with_signaling;
use crate::network::homes::OwnEnd;
use crate::network::quic::QuicEndpoint;
use crate::network::routers::{Habit, Socket, World};
use crate::network::signaling::SignalingClient;
use crate::transfer::code::TransferCode;
use crate::transfer::progress::ProgressEvent;

struct Server(Child, String);

impl Server {
    async fn start() -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
        let built = Command::new("go")
            .args(["build", "-o", "relay-server", "."])
            .current_dir(&dir)
            .status();
        assert!(built.unwrap().success());
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let child = Command::new(dir.join("relay-server"))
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

/// One side's end. With the setting on it knows its outside address.
fn end(socket: Arc<Socket>, setting_on: bool) -> OwnEnd {
    let outside = setting_on.then(|| socket.seen_from_outside());
    let endpoint = QuicEndpoint::on_pretend_socket(socket).unwrap();
    OwnEnd::Ready(Box::new(endpoint), outside)
}

/// The one connection that was announced.
fn path(mut events: mpsc::UnboundedReceiver<ProgressEvent>) -> String {
    let mut found = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProgressEvent::ConnectionTypeChanged {
            connection_type, ..
        } = event
        {
            found.push(connection_type);
        }
    }
    assert_eq!(found.len(), 1);
    found.remove(0)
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
    let both = async {
        tokio::join!(
            run_send_with_signaling(
                vec![file],
                sender,
                &code,
                signaling,
                ("s".into(), send_tx),
                CancellationToken::new(),
            ),
            run_receive_with_signaling(
                "r".into(),
                into.path().to_path_buf(),
                &code,
                &server.1,
                receive_tx,
                accepted,
                CancellationToken::new(),
                receiver,
            )
        )
    };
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

async fn between_homes(server: &Server, habits: [Habit; 2], setting_on: [bool; 2]) -> String {
    let world = Arc::new(World::default());
    let [sender, receiver] = [0, 1].map(|n| {
        let socket = world.computer(world.home(habits[n]), "192.168.1.20:50000");
        end(socket, setting_on[n])
    });
    transfer(server, sender, receiver).await
}

#[tokio::test]
async fn with_the_setting_on_at_both_ends_two_homes_connect() {
    let server = Server::start().await;
    let path = between_homes(&server, [FRIENDLY; 2], [true; 2]).await;
    assert_eq!(path, "direct");
}

#[tokio::test]
async fn otherwise_the_relay_carries_the_file_as_before() {
    let server = Server::start().await;
    let paths = tokio::join!(
        between_homes(&server, [FRIENDLY; 2], [true, false]),
        between_homes(&server, [FRIENDLY; 2], [false, true]),
        between_homes(&server, [FRIENDLY; 2], [false; 2]),
        between_homes(&server, [FRIENDLY, Habit::Blocking], [true; 2]),
    );
    let relay = || "relay".to_string();
    assert_eq!(paths, (relay(), relay(), relay(), relay()));
}

/// Behind one router the inside address is used, with the setting on or off.
#[tokio::test]
async fn in_one_home_everything_is_as_before() {
    let server = Server::start().await;
    for setting_on in [true, false] {
        let world = Arc::new(World::default());
        let home = world.home(FRIENDLY);
        let [sender, receiver] = ["192.168.1.20:50000", "192.168.1.31:50000"]
            .map(|inside| end(world.computer(home, inside), setting_on));
        assert_eq!(transfer(&server, sender, receiver).await, "direct");
    }
}
