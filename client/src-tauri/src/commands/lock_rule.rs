//! "Require post-quantum lock". The rule is a file: while it is there, the lock is required.
//! Every start of a transfer looks for it, so the rule holds for all open copies of Relay
//! from their next transfer on, and no window can pass on an old one.
//!
//! The file is in the app's data folder and in its settings folder, which are one on a Mac. On
//! Linux either can be on a disk of its own, and when that is away, an empty folder is in its
//! place. One of the two files is enough.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager, Runtime};

const FILE: &str = "require-post-quantum";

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
        Ok(mut names) => {
            // A name in other letters counts if this disk takes it for the same one.
            let found =
                || !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound);
            let is_it = |e: &OsStr| e == name || (e.eq_ignore_ascii_case(name) && found());
            names.all(|entry| entry.is_ok_and(|e| !is_it(&e.file_name())))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => is_absent(folder),
        Err(_) => false,
    }
}

/// Makes the empty file, or takes the one that is there, and writes it out for good. Windows
/// needs that for the name to last. On other systems the folder is flushed as well, see below.
fn make_marker(path: &Path) -> io::Result<()> {
    match File::create_new(path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            // Whatever else is there counts as well, but a pipe would wait for a reader.
            if fs::symlink_metadata(path)?.is_file() {
                File::options().write(true).open(path)?.sync_all()?;
            }
            Ok(())
        }
        made => made?.sync_all(),
    }
}

/// After an error the rule may have changed all the same, and nobody knows whether it
/// would survive a power cut. So ask `is_on` then.
fn switch(folder: &Path, on: bool) -> io::Result<()> {
    let done = if on {
        // Only this one folder, never those above it: each of them would have to be flushed, too.
        match fs::create_dir(folder) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => make_marker(&folder.join(FILE)),
        }
    } else if is_absent(folder) {
        return Ok(());
    } else {
        fs::remove_file(folder.join(FILE))
    };
    match done {
        // It was like that already, maybe since a try whose flush failed. So flush it now.
        Err(error) if !on && error.kind() == ErrorKind::NotFound => {}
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

/// Changes the rule in every folder. Only one copy of Relay does that at a time. When switching
/// off fails halfway, the lock is still required, so the rule goes back into every folder.
fn switch_all(folders: &[PathBuf], on: bool) -> io::Result<()> {
    // Held to the end, also over the checks. Some network disks cannot lock; the look at all
    // folders after the change is what is left there. Windows has one folder and needs no lock.
    let _only_one = one_at_a_time(folders);
    let changed = change(folders, on);
    if changed.is_err() && !on && folders.iter().any(|folder| is_on(folder)) {
        // The error of the change is the one to tell.
        let _ = change(folders, true);
    }
    changed
}

/// A lock on the folder above the first one, which every copy of Relay has.
fn one_at_a_time(folders: &[PathBuf]) -> Option<File> {
    let above = File::open(folders.first()?.parent()?).ok()?;
    above.lock().ok()?;
    Some(above)
}

/// Also after an error in one folder it goes on with the others. Then it looks at all of them
/// again, because a disk may have been away.
fn change(folders: &[PathBuf], on: bool) -> io::Result<()> {
    // The person has to know where to look.
    let named = |folder: &Path, e: io::Error| {
        io::Error::new(e.kind(), format!("{}: {e}", folder.display()))
    };
    let done: Vec<_> = folders
        .iter()
        .map(|folder| switch(folder, on).map_err(|e| named(folder, e)))
        .collect();
    done.into_iter().collect::<io::Result<()>>()?;
    match folders.iter().find(|folder| is_on(folder) != on) {
        Some(folder) => Err(named(
            folder,
            io::Error::other("the rule changed meanwhile"),
        )),
        None => Ok(()),
    }
}

/// Whether one of the folders requires the lock. The first is looked at again at the end, because
/// its disk may have come back just when the other one went away. Disks that come and go several
/// times within these milliseconds are not covered.
fn is_required(folders: &[PathBuf], mut is_on: impl FnMut(&Path) -> bool) -> bool {
    folders
        .iter()
        .chain(folders.first())
        .any(|folder| is_on(folder))
}

fn folders<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Vec<PathBuf>> {
    let mut folders = vec![app.path().app_data_dir()?, app.path().app_config_dir()?];
    folders.dedup();
    Ok(folders)
}

/// The rule for a transfer that starts now.
#[tauri::command]
pub fn get_require_post_quantum<R: Runtime>(app: AppHandle<R>) -> bool {
    folders(&app).map_or(true, |all| is_required(&all, is_on))
}

#[tauri::command]
pub fn set_require_post_quantum<R: Runtime>(
    app: AppHandle<R>,
    required: bool,
) -> Result<(), String> {
    let folders = folders(&app).map_err(|e| e.to_string())?;
    switch_all(&folders, required).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_switched_on() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not there");
        for missing in [folder.clone(), folder.join("yet")] {
            assert!(!is_on(&missing));
            switch(&missing, false).unwrap();
        }
        assert!(
            switch(&folder.join("yet"), true).is_err(),
            "one folder at most is made"
        );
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
        switch(dir.path(), true).unwrap();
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
        fs::write(dir.path().join("other"), "").unwrap();
        assert!(!is_on(dir.path()), "another file");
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
        for on in [true, false] {
            // Files can be made and removed here, but the folder cannot be read or flushed.
            rights(0o300);
            let root = File::open(dir.path()).is_ok();
            // The second time there is nothing left to change, but it is still not flushed.
            for _ in 0..2 {
                assert_eq!(switch(dir.path(), on).is_ok(), root);
                assert!(
                    on || root || is_on(dir.path()),
                    "nobody can look, so it is required"
                );
            }
            rights(0o700);
            assert_eq!(is_on(dir.path()), on);
            switch(dir.path(), on).unwrap();
        }
    }

    #[test]
    fn an_empty_folder_in_place_of_a_disk_does_not_switch_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let folders = ["data", "settings"].map(|name| dir.path().join(name));
        let on = || folders.iter().any(|folder| is_on(folder));
        for away in &folders {
            switch_all(&folders, true).unwrap();
            fs::remove_dir_all(away).unwrap();
            assert!(on());
            fs::create_dir(away).unwrap();
            assert!(on());
            switch_all(&folders, false).unwrap();
            assert!(!on());
        }
        // Switching off that fails in one of them leaves the rule in both.
        fs::create_dir(folders[0].join(FILE)).unwrap();
        fs::write(folders[1].join(FILE), "").unwrap();
        let error = switch_all(&folders, false).unwrap_err().to_string();
        assert!(error.contains(&*folders[0].to_string_lossy()), "{error}");
        assert!(is_on(&folders[1]) && on());
    }

    #[test]
    fn a_disk_that_comes_while_the_other_goes_does_not_hide_the_rule() {
        let folders = ["data", "settings"].map(PathBuf::from);
        let mut looks = 0;
        let required = is_required(&folders, |folder| {
            looks += 1;
            // First only the settings are there, then only the data.
            folder == folders[usize::from(looks == 1)]
        });
        assert!(required);
        assert!(!is_required(&folders, |_| false));
    }

    #[cfg(unix)]
    #[test]
    fn only_one_copy_changes_it_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let folders = ["data", "settings"].map(|name| dir.path().join(name));
        let first = one_at_a_time(&folders).unwrap();
        std::thread::scope(|scope| {
            let second = scope.spawn(|| switch_all(&folders, true));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!second.is_finished() && !folders.iter().any(|folder| is_on(folder)));
            drop(first);
            second.join().unwrap().unwrap();
        });
        for _ in 0..40 {
            std::thread::scope(|scope| {
                let folders = &folders;
                [true, false, true]
                    .map(|on| scope.spawn(move || switch_all(folders, on)))
                    .map(|copy| copy.join().unwrap().unwrap())
            });
            assert_eq!(is_on(&folders[0]), is_on(&folders[1]));
        }
    }

    /// What is left on a disk that cannot lock.
    #[test]
    fn without_a_lock_two_copies_that_both_hear_yes_agree() {
        let dir = tempfile::tempdir().unwrap();
        let folders = ["data", "settings"].map(|name| dir.path().join(name));
        change(&folders, true).unwrap();
        for _ in 0..80 {
            let both = std::thread::scope(|scope| {
                let folders = &folders;
                [true, false]
                    .map(|on| scope.spawn(move || change(folders, on).is_ok()))
                    .map(|copy| copy.join().unwrap())
            });
            if both == [true, true] {
                assert_eq!(is_on(&folders[0]), is_on(&folders[1]));
            }
        }
    }

    #[test]
    fn a_name_in_other_letters_counts_only_where_the_disk_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join(FILE.to_uppercase());
        fs::write(&other, "").unwrap();
        let same = dir.path().join(FILE).exists();
        assert_eq!(is_on(dir.path()), same);
        switch(dir.path(), false).unwrap();
        assert_eq!(other.exists(), !same);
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
