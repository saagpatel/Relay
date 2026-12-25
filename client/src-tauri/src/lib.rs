pub mod commands;
pub mod crypto;
pub mod error;
pub mod network;
pub mod protocol;
pub mod transfer;

use commands::{connect_homes, lock_rule, receive, send, transfer as transfer_cmds};
use tauri::Manager;

/// Relay's own lines only: they name nobody's address. The network libraries
/// under it do. The tests of the log use this too, so a wider one is noticed.
pub fn log_filter() -> tracing_subscriber::EnvFilter {
    "relay=debug".into()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(log_filter())
        .init();

    let (session_store, accept_store) = transfer_cmds::create_stores();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(session_store)
        .manage(accept_store)
        .setup(|app| {
            // Without a home folder the post-quantum lock is always required. A relative one
            // would depend on where the app was started.
            if let Some(home) = app.path().home_dir().ok().filter(|home| home.is_absolute()) {
                app.manage(lock_rule::RuleFolder(home));
            }
            if let Ok(folder) = app.path().app_data_dir() {
                app.manage(connect_homes::SettingFolder(folder));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            send::start_send,
            receive::start_receive,
            receive::accept_transfer,
            transfer_cmds::cancel_transfer,
            connect_homes::get_connect_homes,
            connect_homes::set_connect_homes,
            lock_rule::get_require_post_quantum,
            lock_rule::set_require_post_quantum,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

pub fn planted_lint(x: u8) -> u8 {
    return x;
}
