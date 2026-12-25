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
/// there. The disk is asked as well: many take other spellings (a long s, a
/// ligature) for the same name.
pub fn leads_into_reserved(root: &Path, folder: &Path) -> bool {
    if folder.strip_prefix(root).is_ok_and(is_reserved) {
        return true;
    }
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

    /// The disk decides whether another spelling is the same folder. On a Mac it
    /// is for these two; on most Linux disks it is not.
    #[test]
    fn other_spellings_of_the_reserved_name_are_found_by_the_disk() {
        for (spelling, inside) in [
            (".relay-unfini\u{17f}hed", ""),
            ("holiday/.relay-un\u{fb01}nished", "x/y"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join(spelling);
            std::fs::create_dir_all(folder.join(inside)).unwrap();
            let same = folder.with_file_name(FOLDER).exists();
            let found = leads_into_reserved(root.path(), &folder.join(inside));
            assert_eq!(found, same, "{spelling}");
            let real = root.path().join("a").join(FOLDER);
            std::fs::create_dir_all(real.join("b")).unwrap();
            assert!(leads_into_reserved(root.path(), &real.join("b")));
            assert!(!leads_into_reserved(root.path(), &root.path().join("a")));
        }
    }
}
