//! "Try direct connections between homes". Like the lock rule the setting is a
//! file that every start of a transfer looks for, so no window can pass on an
//! old one. Here a doubt means off: then nobody is told an address.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

use tauri::{AppHandle, Manager};

const FILE: &str = "connect-homes";

fn is_on(folder: &Path) -> bool {
    folder.join(FILE).is_file()
}

fn switch(folder: &Path, on: bool) -> io::Result<()> {
    if on {
        fs::create_dir_all(folder)?;
        return File::create(folder.join(FILE)).map(drop);
    }
    match fs::remove_file(folder.join(FILE)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        done => done?,
    }
    // Off has to survive a power cut. The removal lasts once the folder is on the disk.
    if cfg!(unix) {
        File::open(folder)?.sync_all()?;
    }
    Ok(())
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
    fn anything_but_the_file_means_off() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(!is_on(dir.path()));
        assert!(switch(dir.path(), true).is_err());
    }
}
