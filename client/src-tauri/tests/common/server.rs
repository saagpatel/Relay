// Keep the real Go signaling server alive until the test drops this guard.
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct TestServer {
    child: Child,
    pub url: String,
}

impl TestServer {
    pub fn start() -> Self {
        let binary = super::common::server_binary();
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);
        let child = Command::new(binary)
            .args(["-addr", &addr.to_string(), "-session-ttl", "30s"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to start signaling server");
        let mut server = Self {
            child,
            url: format!("ws://{addr}"),
        };

        // Allow the same half second for startup, but proceed as soon as it listens.
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if let Some(status) = server.child.try_wait().unwrap() {
                panic!("signaling server exited during startup: {status}");
            }
            if TcpStream::connect_timeout(&addr, Duration::from_millis(10)).is_ok() {
                return server;
            }
            assert!(Instant::now() < deadline, "signaling server did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
