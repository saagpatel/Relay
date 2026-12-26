// Keep the real Go signaling server alive until the test drops this guard.
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub struct TestServer {
    child: Child,
    pub url: String,
}

impl TestServer {
    pub fn start() -> Self {
        let binary = super::common::server_binary();
        let child = Command::new(binary)
            .args([
                "-addr",
                "127.0.0.1:0",
                "-print-listen-addr",
                "-session-ttl",
                "30s",
                "-stun-addr",
                "",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to start signaling server");
        // Install the guard before waiting. A timeout, early exit or bad
        // announcement must also kill and reap this particular child.
        let mut server = Self {
            child,
            url: String::new(),
        };
        let pipe = server.child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            if BufReader::new(pipe.take(64)).read_line(&mut line).is_ok() {
                let _ = tx.send(line);
            }
        });
        let line = rx
            .recv_timeout(Duration::from_millis(500))
            .expect("server did not announce its listening address in time");
        let addr = line
            .strip_suffix('\n')
            .expect("incomplete server address")
            .parse::<SocketAddrV4>()
            .expect("invalid server address");
        assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(addr.port(), 0);
        assert!(
            server.child.try_wait().unwrap().is_none(),
            "server exited during startup"
        );
        server.url = format!("ws://{addr}");
        server
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
