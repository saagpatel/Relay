//! The real signaling server, built from this checkout and run on a free port.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

pub struct Server {
    child: Child,
    pub url: String,
}

/// Build the server once per process: a second build would replace the file
/// while the first server runs from it.
fn server_binary() -> Result<PathBuf, String> {
    static BUILT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            if let Ok(path) = std::env::var("RELAY_SERVER_BIN") {
                return Ok(PathBuf::from(path));
            }
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server");
            let built = Command::new("go")
                .args(["build", "-o", "relay-server", "."])
                .current_dir(&dir)
                .status()
                .is_ok_and(|s| s.success());
            if built {
                Ok(dir.join("relay-server"))
            } else {
                Err("could not build the Go server".into())
            }
        })
        .clone()
}

impl Server {
    pub fn start() -> Result<Self, String> {
        let binary = server_binary()?;
        // Another process can take the free port first, so try a few.
        for _ in 0..5 {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let addr = probe.local_addr().map_err(|e| e.to_string())?;
            drop(probe);
            // A long session limit, so that a night which hangs is seen to hang
            // instead of being ended by the server.
            let child = Command::new(&binary)
                .args(["-addr", &addr.to_string(), "-session-ttl", "1h"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("start server: {e}"))?;
            let mut server = Self {
                child,
                url: format!("ws://{addr}"),
            };
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(50));
                if !matches!(server.child.try_wait(), Ok(None)) {
                    break;
                }
                if TcpStream::connect(addr).is_ok() {
                    return Ok(server);
                }
            }
        }
        Err("the signaling server did not start".into())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_start_side_by_side_and_stop_when_dropped() {
        let first = Server::start().unwrap();
        let second = Server::start().unwrap();
        assert_ne!(first.url, second.url);
        let addr = second.url.trim_start_matches("ws://").to_string();
        TcpStream::connect(&addr).unwrap();
        drop(second);
        assert!(TcpStream::connect(&addr).is_err());
    }
}
