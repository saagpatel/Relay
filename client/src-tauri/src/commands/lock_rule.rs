//! "Require post-quantum lock". The rule is kept in a file of its own, and every start of a
//! transfer reads that file. So it holds for all open copies of Relay from their next
//! transfer on, and no window can pass on an old one.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::Path;

use tauri::{AppHandle, Manager};

const FILE: &str = "require-post-quantum";

/// Off only when nothing was ever saved, or exactly "false". Whatever else is there, or
/// cannot be read, means that the lock is required.
fn read(folder: &Path) -> bool {
    let file = folder.join(FILE);
    match fs::read(&file) {
        Ok(saved) => saved != b"false",
        // A link that leads nowhere is not nothing.
        Err(error) => error.kind() != ErrorKind::NotFound || fs::symlink_metadata(&file).is_ok(),
    }
}

/// The file is replaced in one step, so nobody ever reads half of it.
fn save(folder: &Path, required: bool) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let new = folder.join(format!("{FILE}-{}", uuid::Uuid::new_v4()));
    let write = || {
        let mut file = File::create_new(&new)?;
        file.write_all(if required { b"true" } else { b"false" })?;
        file.sync_all()?;
        drop(file);
        fs::rename(&new, folder.join(FILE))?;
        // The new name survives a power cut only once the folder is on the disk, too.
        if cfg!(unix) {
            File::open(folder)?.sync_all()?;
        }
        Ok(())
    };
    write().inspect_err(|_| drop(fs::remove_file(&new)))
}

/// The rule for a transfer that starts now, and what the settings show.
#[tauri::command]
pub fn get_require_post_quantum(app: AppHandle) -> bool {
    match app.path().app_data_dir() {
        Ok(folder) => read(&folder),
        Err(_) => true,
    }
}

#[tauri::command]
pub fn set_require_post_quantum(app: AppHandle, required: bool) -> Result<(), String> {
    let folder = app.path().app_data_dir().map_err(|e| e.to_string())?;
    save(&folder, required).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nothing_or_exactly_false_means_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!read(dir.path()));
        assert!(!read(&dir.path().join("not there yet")));
        for (saved, required) in [
            ("false", false),
            ("true", true),
            ("", true),
            ("False", true),
        ] {
            fs::write(dir.path().join(FILE), saved).unwrap();
            assert_eq!(read(dir.path()), required, "{saved:?}");
        }
        fs::remove_file(dir.path().join(FILE)).unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(read(dir.path()), "it cannot be read");
        // A save that fails says so and leaves nothing behind.
        assert!(save(dir.path(), false).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_means_required() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join("away"), dir.path().join(FILE)).unwrap();
        assert!(read(dir.path()));
    }

    const FOLDER: &str = "RELAY_TEST_LOCK_RULE_FOLDER";

    /// Not a test of its own: the other copy of Relay in the test below.
    #[test]
    #[ignore = "started by another test"]
    fn another_copy_saves() {
        let folder = std::env::var_os(FOLDER).unwrap();
        save(Path::new(&folder), true).unwrap();
    }

    #[test]
    fn a_change_in_another_process_holds_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), false).unwrap();
        assert!(!read(dir.path()));
        let other = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "commands::lock_rule::tests::another_copy_saves",
            ])
            .env(FOLDER, dir.path())
            .output()
            .unwrap();
        assert!(other.status.success(), "{other:?}");
        assert!(read(dir.path()));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
