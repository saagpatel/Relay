//! "Require post-quantum lock". The rule is a file: while it is there, the lock is required.
//! Every start of a transfer looks for it, so the rule holds for all open copies of Relay
//! from their next transfer on, and no window can pass on an old one.
//!
//! The file is in the person's home folder and nowhere else. The folders for data and settings
//! can be on disks that come and go, and two files would have to be kept in step.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, Runtime};

const FILE: &str = ".relay-require-post-quantum";

/// The folder of the rule, which the app is given once when it starts.
pub struct RuleFolder(pub PathBuf);

/// Off only when the folder was read to its end and the file is not in it.
fn is_on(folder: &Path) -> bool {
    !is_absent(&folder.join(FILE))
}

/// Whether there is certainly nothing at this path, not even a link that leads nowhere. The names
/// of a folder are read in one go, because a disk can go away or come back between two looks. If
/// the folder cannot be found, its own name has to be missing in the folder above, and so on.
/// Any other error means that nobody knows.
fn is_absent(path: &Path) -> bool {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    match fs::read_dir(folder) {
        Ok(mut names) => names.all(|entry| entry.is_ok_and(|e| e.file_name() != name)),
        Err(error) if error.kind() == ErrorKind::NotFound => is_absent(folder),
        Err(_) => false,
    }
}

/// Makes the empty file, or takes the one that is there, and writes it out for good. Windows
/// needs that for the name to last. Elsewhere the folder is flushed as well.
fn make(file: &Path) -> io::Result<()> {
    match File::create_new(file) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            // Whatever else is there counts as well, but a pipe would wait for a reader.
            if fs::symlink_metadata(file)?.is_file() {
                File::options().write(true).open(file)?.sync_all()?;
            }
            Ok(())
        }
        made => made?.sync_all(),
    }
}

fn switch(folder: &Path, on: bool) -> io::Result<()> {
    let file = folder.join(FILE);
    let was_on = is_on(folder);
    // A name lasts once its folder is on the disk.
    let flush = || match cfg!(unix) {
        true => File::open(folder)?.sync_all(),
        false => Ok(()),
    };
    let change = || {
        if on {
            make(&file)?;
        } else {
            match fs::remove_file(&file) {
                // It was off already, maybe since a try whose flush failed. So flush it now.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                removed => removed?,
            }
        }
        flush()?;
        match is_on(folder) == on {
            true => Ok(()),
            false => Err(io::Error::other("the rule could not be changed")),
        }
    };
    let changed = change();
    if changed.is_err() && was_on && !on {
        // The lock stays required until switching it off has worked to the end.
        let _ = make(&file).and_then(|()| flush());
    }
    // The person has to know where to look.
    changed.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))
}

/// The rule for a transfer that starts now.
#[tauri::command]
pub fn get_require_post_quantum<R: Runtime>(app: AppHandle<R>) -> bool {
    app.try_state::<RuleFolder>()
        .is_none_or(|folder| is_on(&folder.0))
}

/// A slow disk must not stop the window, so this runs beside it.
#[tauri::command]
pub async fn set_require_post_quantum<R: Runtime>(
    app: AppHandle<R>,
    required: bool,
) -> Result<(), String> {
    let folder = app.try_state::<RuleFolder>().map(|folder| folder.0.clone());
    let folder = folder.ok_or("the home folder was not found")?;
    tauri::async_runtime::spawn_blocking(move || switch(&folder, required))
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
        fs::write(dir.path().join("another file"), "").unwrap();
        assert!(!is_on(dir.path()));
        // Twice, because another copy of Relay may have done it already.
        for on in [false, true, true, false, false, true] {
            switch(dir.path(), on).unwrap();
            assert_eq!(is_on(dir.path()), on);
        }
        let missing = dir.path().join("not there");
        assert!(!is_on(&missing) && switch(&missing, true).is_err());
    }

    #[test]
    fn whatever_else_is_there_means_on() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(is_on(dir.path()));
        switch(dir.path(), true).unwrap();
        let error = switch(dir.path(), false).unwrap_err().to_string();
        assert!(error.contains(FILE), "{error}");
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
    fn a_change_that_is_not_flushed_is_told_and_never_ends_the_rule() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let rights =
            |mode| fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        // Files can be made and removed here, but the folder cannot be read or flushed.
        rights(0o300);
        let root = File::open(dir.path()).is_ok();
        for on in [true, false, false] {
            assert_eq!(switch(dir.path(), on).is_ok(), root);
        }
        rights(0o700);
        assert_eq!(is_on(dir.path()), !root);
        // The same when it was off before.
        switch(dir.path(), false).unwrap();
        assert!(!is_on(dir.path()));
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
