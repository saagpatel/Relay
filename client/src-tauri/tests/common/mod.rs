// The Go signaling server for the tests that need it.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Built from this checkout, so that the tests run the current source. Where that is not possible,
/// the one that `RELAY_SERVER_BIN` names, and at last one that was built before.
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
        if status.is_ok_and(|status| status.success()) {
            return built;
        }
        let named = std::env::var_os("RELAY_SERVER_BIN").map(PathBuf::from);
        let found = named.filter(|path| path.exists()).unwrap_or(built);
        assert!(found.exists(), "the Go server could not be built or found");
        found
    };
    FOUND.get_or_init(find).clone()
}
