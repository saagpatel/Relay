//! "Try direct connections between homes". Like the lock rule the setting is a
//! file that every start of a transfer looks for, so no window can pass on an
//! old one. Here a doubt means off: then nobody is told an address.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, Runtime};

const FILE: &str = "connect-homes";
const ON: &[u8] = b"on";

/// The folder of the setting, which the app is given once when it starts.
pub struct SettingFolder(pub PathBuf);

/// Anything but a file there is not opened: a pipe would wait for the other end.
fn is_no_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|there| !there.is_file())
}

/// Only if the file has exactly this word in it.
fn is_on(folder: &Path) -> bool {
    let path = folder.join(FILE);
    !is_no_file(&path) && fs::read(path).is_ok_and(|word| word == ON)
}

/// Off is written down as well, not shown by a missing file: a word is on the
/// disk once its file is flushed, so off survives a power cut.
fn switch(folder: &Path, on: bool) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let path = folder.join(FILE);
    if is_no_file(&path) {
        return Err(io::Error::other(
            "something else has the name of the setting",
        ));
    }
    let mut file = File::create(path)?;
    file.write_all(if on { ON } else { b"off" })?;
    file.sync_all()
}

/// The setting for a transfer that starts now. Like the lock rule it is read beside the window
/// and the transfers that are running, which a slow disk must not hold up.
#[tauri::command]
pub async fn get_connect_homes<R: Runtime>(app: AppHandle<R>) -> bool {
    let Some(folder) = app.try_state::<SettingFolder>().map(|f| f.0.clone()) else {
        return false;
    };
    let look = tauri::async_runtime::spawn_blocking(move || is_on(&folder));
    look.await.unwrap_or(false)
}

#[tauri::command]
pub async fn set_connect_homes<R: Runtime>(app: AppHandle<R>, on: bool) -> Result<(), String> {
    let folder = app.try_state::<SettingFolder>().map(|f| f.0.clone());
    let folder = folder.ok_or("the folder for settings was not found")?;
    tauri::async_runtime::spawn_blocking(move || switch(&folder, on))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_switched_on() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not there/yet");
        assert!(!is_on(&folder));
        for on in [false, true, true, false, false, true] {
            switch(&folder, on).unwrap();
            assert_eq!(is_on(&folder), on);
        }
    }

    #[test]
    fn anything_but_the_word_means_off() {
        let dir = tempfile::tempdir().unwrap();
        for other in ["", "o", "on\n", "off"] {
            fs::write(dir.path().join(FILE), other).unwrap();
            assert!(!is_on(dir.path()), "{other:?}");
        }
        fs::remove_file(dir.path().join(FILE)).unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(!is_on(dir.path()));
        for on in [true, false] {
            assert!(switch(dir.path(), on).is_err(), "it was not saved");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_does_not_hang_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join(FILE);
        let made = std::process::Command::new("mkfifo").arg(pipe).status();
        assert!(made.unwrap().success());
        let (tx, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send((is_on(dir.path()), switch(dir.path(), true).is_err())));
        let limit = std::time::Duration::from_secs(10);
        assert_eq!(done.recv_timeout(limit), Ok((false, true)));
    }
}
