// The client's question for its outside address, asked of the real server's
// address responder on this computer.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use relay_lib::network::outside::outside_address;
use tokio::net::UdpSocket;

fn free_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

#[tokio::test]
async fn the_server_tells_a_socket_its_own_address() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
    let built = Command::new("go")
        .args(["build", "-o", "relay-server", "."])
        .current_dir(&dir)
        .status();
    let binary = match built {
        Ok(status) if status.success() => dir.join("relay-server"),
        // As the other tests with the server do.
        _ => std::env::var_os("RELAY_SERVER_BIN").unwrap().into(),
    };
    let place = format!("127.0.0.1:{}", free_port());
    let mut server = Command::new(binary)
        .args(["-addr", "127.0.0.1:0", "-stun-addr", &place])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let limit = Duration::from_secs(10); // it has to start first
    let found = outside_address(&client, place.parse().unwrap(), limit).await;
    server.kill().unwrap();
    server.wait().unwrap();
    assert_eq!(found.map(Into::into), client.local_addr().ok());
}
