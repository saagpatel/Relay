//! "Try direct connections between homes". Like the lock rule the setting is a
//! file that every start of a transfer looks for, so no window can pass on an
//! old one. Here a doubt means off: then nobody is told an address.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use tauri::{AppHandle, Manager};

const FILE: &str = "connect-homes";
const ON: &[u8] = b"on";

/// Only if the file has exactly this word in it.
fn is_on(folder: &Path) -> bool {
    fs::read(folder.join(FILE)).is_ok_and(|word| word == ON)
}

/// Off is written down as well, not shown by a missing file: a word is on the
/// disk once its file is flushed, so off survives a power cut.
fn switch(folder: &Path, on: bool) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let mut file = File::create(folder.join(FILE))?;
    file.write_all(if on { ON } else { b"off" })?;
    file.sync_all()
}

/// The setting for a transfer that starts now.
#[tauri::command]
pub fn get_connect_homes(app: AppHandle) -> bool {
    let folder = app.path().app_data_dir();
    folder.is_ok_and(|folder| is_on(&folder))
}

#[tauri::command]
pub fn set_connect_homes(app: AppHandle, on: bool) -> Result<(), String> {
    let folder = app.path().app_data_dir().map_err(|e| e.to_string())?;
    switch(&folder, on).map_err(|e| e.to_string())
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
}
