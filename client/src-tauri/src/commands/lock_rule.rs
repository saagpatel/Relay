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

/// Off only when the folder was read to its end and the file is not in it. Any error means that
/// nobody knows, and then the lock is required. The names are read in one go, because a disk can
/// go away or come back between two looks.
fn is_on(folder: &Path) -> bool {
    match fs::read_dir(folder) {
        Ok(mut names) => !names.all(|entry| entry.is_ok_and(|e| e.file_name() != FILE)),
        Err(_) => true,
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
    // A name lasts once its folder is on the disk.
    switch_and(folder, on, || match cfg!(unix) {
        true => File::open(folder)?.sync_all(),
        false => Ok(()),
    })
}

fn switch_and(folder: &Path, on: bool, flush: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let file = folder.join(FILE);
    let mut removed = false;
    let mut change = || {
        if on {
            make(&file)?;
        } else {
            match fs::remove_file(&file) {
                // It was off already, maybe since a try whose flush failed. So flush it now.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                done => {
                    // Also after an error: a network disk can lose the answer, not the delete.
                    removed = true;
                    done?;
                }
            }
        }
        flush()?;
        match is_on(folder) == on {
            true => Ok(()),
            false => Err(io::Error::other("the rule could not be changed")),
        }
    };
    let Err(error) = change() else { return Ok(()) };
    // The lock stays required until switching it off has worked to the end. The person has to
    // know where to look, and whether the rule still holds.
    let lost = match removed && make(&file).and_then(|()| flush()).is_err() {
        true => ". The lock may no longer be required",
        false => "",
    };
    let told = format!("{}: {error}{lost}", file.display());
    Err(io::Error::new(error.kind(), told))
}

/// The rule for a transfer that starts now. Looking it up must not stop the window either.
#[tauri::command(async)]
pub fn get_require_post_quantum<R: Runtime>(app: AppHandle<R>) -> bool {
    app.try_state::<RuleFolder>()
        .is_none_or(|folder| is_on(&folder.0))
}

/// A slow disk must not stop the window, so this runs beside it. Two calls at once can end in
/// either order, so a window has to wait for the answer to one before it makes the next.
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
        // A home folder is always there. If not, nobody knows the rule.
        let missing = dir.path().join("not there");
        assert!(is_on(&missing) && switch(&missing, true).is_err());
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

    #[test]
    fn switching_off_that_fails_puts_the_rule_back_or_says_that_it_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let fails = || Err(io::Error::other("no flush"));
        switch(dir.path(), true).unwrap();
        let off = |flush: &dyn Fn() -> io::Result<()>| {
            switch_and(dir.path(), false, flush)
                .unwrap_err()
                .to_string()
        };
        // Only the first flush fails: the rule is back for good.
        let first = std::cell::Cell::new(true);
        let once = || {
            if first.replace(false) {
                fails()
            } else {
                Ok(())
            }
        };
        assert!(!off(&once).contains("no longer"));
        assert!(is_on(dir.path()));
        // None works, so nobody knows whether it lasts.
        assert!(off(&fails).contains("may no longer be required"));
        assert!(is_on(dir.path()));
        // What was off stays off, and is an error all the same.
        fs::remove_file(&file).unwrap();
        assert!(!off(&fails).contains("no longer") && !is_on(dir.path()));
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
