//! Whoever gets a log to look at a problem must not learn an address from it. Here the server
//! puts one into its error, and the start commands themselves run against it. The log is
//! captured for the whole process, so this file holds one test only.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use relay_lib::commands::lock_rule::RuleFolder;
use relay_lib::commands::receive::start_receive;
use relay_lib::commands::send::start_send;
use relay_lib::commands::transfer::create_stores;
use relay_lib::transfer::code::TransferCode;
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::Listener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const ADDRESS: &str = "198.51.100.7";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Gives out a nameplate where one is asked for, then says who is at which address.
async fn serve(listener: tokio::net::TcpListener) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(async move {
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let nameplate = r#"{"type":"allocated","code":"7"}"#.to_string();
            let unknown = format!(r#"{{"type":"seen {ADDRESS}"}}"#);
            let error = format!(r#"{{"type":"error","message":"no room for {ADDRESS}:4433"}}"#);
            let first = ws.next().await.unwrap().unwrap().to_string();
            let allocates = first.contains("sender");
            for text in [unknown, nameplate]
                .into_iter()
                .skip(!allocates as usize * 2)
            {
                ws.send(Message::text(text)).await.unwrap();
            }
            // The sender's start is over with the nameplate, and its log goes on after that.
            ws.send(Message::text(error)).await.unwrap();
            while let Some(Ok(_)) = ws.next().await {}
        });
    }
}

#[tokio::test]
async fn what_the_server_says_is_shown_but_not_logged() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_env_filter("relay=debug")
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Some(format!("ws://{}", listener.local_addr().unwrap()));
    tokio::spawn(serve(listener));

    let folder = tempfile::tempdir().unwrap();
    let (sessions, accepts) = create_stores();
    let app = mock_builder()
        .manage(sessions)
        .manage(accepts)
        .manage(RuleFolder(folder.path().into()))
        .build(mock_context(noop_assets()))
        .unwrap();
    let (tx, mut shown) = mpsc::unbounded_channel();
    app.listen_any("transfer:progress", move |event| {
        let _ = tx.send(event.payload().to_string());
    });

    let photo = folder.path().join("photo.jpg");
    std::fs::write(&photo, "a photo").unwrap();
    let files = vec![photo.display().to_string()];
    start_send(app.handle().clone(), files, url.clone())
        .await
        .unwrap();
    let code = TransferCode::generate(7).to_code_string();
    let save_dir = folder.path().display().to_string();
    start_receive(app.handle().clone(), code, save_dir, url)
        .await
        .unwrap();

    for _ in 0..2 {
        let error = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let event = shown.recv().await.unwrap();
                if event.contains(r#""error""#) {
                    return event;
                }
            }
        });
        let error = error.await.expect("no error was shown");
        assert!(error.contains(ADDRESS), "{error}");
    }
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for pipeline in ["send", "receive"] {
        let line = format!("{pipeline} pipeline failed: signaling or relay error");
        assert!(log.contains(&line), "{log}");
    }
    assert!(log.contains("ignoring another message"), "{log}");
    assert!(!log.contains(ADDRESS), "{log}");
}
