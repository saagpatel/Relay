//! What a broken transfer will leave behind one day, so that it can go on later.
//! It will lie in a folder of this name inside the folder the person chose.
//! Nothing makes it yet.

use std::fs::{File, Metadata};
use std::io::ErrorKind;
use std::path::Path;

const FOLDER: &str = ".relay-unfinished";

/// Whether an offered path names the place where parts are kept, at any depth:
/// a folder inside this one can be the chosen one next time.
pub fn is_reserved(relative: &Path) -> bool {
    // Upper case folds the spellings that a Mac's disk folds: a long s is an S
    // there and a ligature is its letters.
    let folded = |name: &str| name.to_uppercase();
    relative
        .components()
        .any(|c| folded(&c.as_os_str().to_string_lossy()) == folded(FOLDER))
}

/// The same question for a folder that exists, by its real path: a link can lead
/// there. The name decides on every disk. The disk is asked as well, in case it
/// takes a spelling for the same name that `is_reserved` does not know.
pub fn leads_into_reserved(root: &Path, folder: &Path) -> bool {
    folder.strip_prefix(root).is_ok_and(is_reserved) || is_reserved_on_disk(root, folder)
}

/// Whether the disk says that `folder`, or one above it, is the reserved one.
fn is_reserved_on_disk(root: &Path, folder: &Path) -> bool {
    folder
        .ancestors()
        .take_while(|above| *above != root)
        .any(|above| {
            let reserved = above.with_file_name(FOLDER);
            let same =
                |a: &Metadata, b: &Metadata| identity(a).is_some_and(|id| identity(b) == Some(id));
            match (above.symlink_metadata(), reserved.symlink_metadata()) {
                (Ok(above), Ok(reserved)) => same(&above, &reserved),
                _ => false,
            }
        })
}

/// Whether another program put a different file at `path`, or took ours away.
/// An error means that nobody could look.
pub(crate) fn was_replaced(path: &Path, open: &File) -> std::io::Result<bool> {
    if cfg!(not(unix)) {
        // Files cannot be told apart there.
        return Ok(false);
    }
    match std::fs::symlink_metadata(path) {
        Ok(there) => Ok(identity(&there) != identity(&open.metadata()?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// Device and number of a file or folder: equal only for the same one.
#[cfg(unix)]
fn identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(_: &Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_path_that_cannot_be_looked_at_is_an_error_and_not_a_swap() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (dir.path().join("ours"), dir.path().join("theirs"));
        let open = File::create_new(&ours).unwrap();
        std::fs::write(&theirs, "").unwrap();
        assert!(!was_replaced(&ours, &open).unwrap());
        assert!(was_replaced(&theirs, &open).unwrap());
        assert!(was_replaced(&dir.path().join("gone"), &open).unwrap());
        // Nobody can look below a file.
        assert!(was_replaced(&theirs.join("x"), &open).is_err());
    }

    /// By the name alone, so on every disk and system: none of these exists.
    #[test]
    fn a_real_path_into_the_reserved_folder_is_known_by_its_name() {
        let root = Path::new("/r");
        for inside in [
            "/r/.relay-unfinished",
            "/r/.relay-unfinished/x",
            "/r/holiday/.Relay-Unfinished/x/y",
            "/r/.relay-unfini\u{17f}hed",
            "/r/holiday/.relay-un\u{fb01}nished/x",
        ] {
            assert!(leads_into_reserved(root, Path::new(inside)), "{inside}");
        }
        for outside in ["/r", "/r/holiday", "/r/relay-unfinished/x"] {
            assert!(!leads_into_reserved(root, Path::new(outside)), "{outside}");
        }
        // What lies above the chosen folder does not count.
        let root = Path::new("/r/.relay-unfinished/x");
        assert!(!leads_into_reserved(root, &root.join("holiday")));
    }

    /// The disk alone. Whether it takes another spelling for the same folder is
    /// its own affair: most Macs do for these two, most Linux disks do not.
    #[cfg(unix)]
    #[test]
    fn the_disk_knows_the_reserved_folder_by_any_name_it_takes_for_it() {
        for spelling in [FOLDER, ".relay-unfini\u{17f}hed", ".relay-un\u{fb01}nished"] {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("holiday").join(spelling);
            std::fs::create_dir_all(folder.join("x")).unwrap();
            let same = folder.with_file_name(FOLDER).exists();
            assert!(same || spelling != FOLDER);
            for inside in [&folder, &folder.join("x")] {
                assert_eq!(is_reserved_on_disk(root.path(), inside), same, "{spelling}");
            }
            // The reserved folder is there, and this one is beside it.
            std::fs::create_dir_all(folder.with_file_name(FOLDER)).unwrap();
            let beside = folder.with_file_name("beside");
            std::fs::create_dir(&beside).unwrap();
            assert!(!is_reserved_on_disk(root.path(), &beside));
        }
    }
}
