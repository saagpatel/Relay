//! "Require post-quantum lock". The rule is a file: while it is there, the lock is required.
//! Every start of a transfer looks for it, so the rule holds for all open copies of Relay
//! from their next transfer on, and no window can pass on an old one.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

use tauri::{AppHandle, Manager};

const FILE: &str = "require-post-quantum";

/// Off only when there is certainly nothing at this name. Whatever is there, or an error
/// while looking, means that the lock is required. So does a folder that is a link to a
/// disk that is away: the first name on the way up that exists has to be a real folder.
fn is_on(folder: &Path) -> bool {
    let nothing_at = |path: &Path| {
        fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    };
    let first = folder.ancestors().find(|path| !nothing_at(path));
    !nothing_at(&folder.join(FILE)) || !first.is_some_and(Path::is_dir)
}

/// After an error the rule may have changed all the same, and nobody knows whether it
/// would survive a power cut. So ask `is_on` then.
fn switch(folder: &Path, on: bool) -> io::Result<()> {
    let done = if on {
        fs::create_dir_all(folder)?;
        File::create_new(folder.join(FILE)).map(drop)
    } else {
        fs::remove_file(folder.join(FILE))
    };
    match done {
        // It was like that already.
        Err(error) if on && error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) if !on && error.kind() == ErrorKind::NotFound && !is_on(folder) => return Ok(()),
        done => done?,
    }
    // A name lasts once the folder it is in is on the disk. The folder may be new, too.
    if cfg!(unix) {
        for changed in folder.ancestors().take(2) {
            File::open(changed)?.sync_all()?;
        }
    }
    Ok(())
}

/// The rule for a transfer that starts now.
#[tauri::command]
pub fn get_require_post_quantum(app: AppHandle) -> bool {
    match app.path().app_data_dir() {
        Ok(folder) => is_on(&folder),
        Err(_) => true,
    }
}

#[tauri::command]
pub fn set_require_post_quantum(app: AppHandle, required: bool) -> Result<(), String> {
    let folder = app.path().app_data_dir().map_err(|e| e.to_string())?;
    switch(&folder, required).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_switched_on() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not there/yet");
        assert!(!is_on(&folder));
        switch(&folder, false).unwrap();
        assert!(!folder.exists());
        // Twice, because another copy of Relay may have done it already.
        for on in [true, true, false, false, true] {
            switch(&folder, on).unwrap();
            assert_eq!(is_on(&folder), on);
        }
    }

    #[test]
    fn whatever_else_is_there_means_on() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(is_on(dir.path()));
        assert!(switch(dir.path(), false).is_err());
        assert!(is_on(dir.path()));
    }

    #[cfg(unix)]
    #[test]
    fn only_certainly_nothing_means_off() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(dir.path().join("away"), dir.path().join(FILE)).unwrap();
        assert!(is_on(dir.path()), "a link that leads nowhere");
        switch(dir.path(), false).unwrap();
        assert!(!is_on(dir.path()));
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(is_on(&file), "nobody can look into a file");
        // The folder itself, or one above it, is on a disk that is away.
        let away = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path().join("disk"), &away).unwrap();
        for folder in [away.clone(), away.join("deeper")] {
            assert!(is_on(&folder), "{folder:?}");
            assert!(switch(&folder, false).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_error_after_the_change_is_told_and_the_rule_can_still_be_asked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights =
            |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        // Files can be made and removed here, but the folder cannot be opened to flush it.
        rights(0o300);
        let root = File::open(dir.path()).is_ok();
        for on in [true, false] {
            assert_eq!(switch(dir.path(), on).is_ok(), root);
            assert_eq!(is_on(dir.path()), on);
        }
        rights(0o700);
    }

    const FOLDER: &str = "RELAY_TEST_LOCK_RULE_FOLDER";

    /// Not a test of its own: the other copy of Relay in the test below.
    #[test]
    #[ignore = "started by another test"]
    fn another_copy_switches_it_on() {
        let folder = std::env::var_os(FOLDER).unwrap();
        switch(Path::new(&folder), true).unwrap();
    }

    #[test]
    fn a_change_in_another_process_holds_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_on(dir.path()));
        let other = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "commands::lock_rule::tests::another_copy_switches_it_on",
            ])
            .env(FOLDER, dir.path())
            .output()
            .unwrap();
        assert!(other.status.success(), "{other:?}");
        assert!(is_on(dir.path()));
    }
}
