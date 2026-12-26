// The Go signaling server for the tests that need it.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Build the current checkout. Never silently reuse a stale binary on failure.
pub fn server_binary() -> PathBuf {
    // Once: a second build would replace the file while a server runs from it.
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    let find = || {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server");
        let built = dir.join("relay-server");
        let status = Command::new("go")
            .args(["build", "-o", "relay-server", "."])
            .current_dir(&dir)
            .status();
        if status.is_ok_and(|status| status.success()) && built.is_file() {
            return built;
        }
        std::env::var_os("RELAY_SERVER_BIN")
            .and_then(|path| std::fs::canonicalize(path).ok())
            .filter(|path| path.is_file())
            .expect("could not build the Go server and no RELAY_SERVER_BIN file was supplied")
    };
    FOUND.get_or_init(find).clone()
}
