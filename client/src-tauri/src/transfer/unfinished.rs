//! What a broken transfer leaves behind, so that it can go on later.
//!
//! It stays inside the folder the person chose:
//!
//!   .relay-unfinished/<32 hex digits of the manifest hash>/record.jsonl
//!   .relay-unfinished/<32 hex digits of the manifest hash>/<file index>.part
//!
//! The record names every part before the part is made, so nothing here is ever
//! unknown. Only this module deletes: the parts that a record of ours names, the
//! record, and then the folders if they are empty. It never looks for files by
//! their names, it never follows a link, and before it deletes it looks whether
//! the record at that path is still the one it has open and locked. Where files
//! cannot be told apart like that (not Unix), nothing is kept.

use std::collections::BTreeMap;
use std::fs::{File, Metadata, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::protocol::messages::FileInfo;
use crate::protocol::reassembler::hex;

const FOLDER: &str = ".relay-unfinished";
const RECORD: &str = "record.jsonl";

/// A second name of the record, for a moment, to see whether the disk has them.
const TRIAL: &str = "record.trial";

/// A real record is far smaller: this is more than 100,000 files. Another
/// program's file is not read into memory, and ours stops growing here.
const RECORD_LIMIT: u64 = 32 * 1024 * 1024;

/// A broken transfer can go on for this long. After that the next receive into
/// the same folder deletes it, if keeping is on then.
pub const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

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

/// The same question to the disk, for a folder that exists: many disks take
/// other spellings (a long s, a ligature) for the same name.
pub fn leads_into_reserved(root: &Path, folder: &Path) -> bool {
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

/// Whether these folders are on one disk. A part gets its real name by a second
/// link to the same file, which cannot reach another disk.
pub fn on_one_disk<'a>(root: &Path, mut folders: impl Iterator<Item = &'a Path>) -> bool {
    let disk = |path: &Path| Some(identity(&std::fs::metadata(path).ok()?)?.0);
    let ours = disk(root);
    ours.is_some() && folders.all(|folder| disk(folder) == ours)
}

/// What makes two offers the same transfer: names, paths, sizes and order.
pub fn manifest_hash(files: &[FileInfo]) -> [u8; 32] {
    let mut hash = Sha256::new();
    let mut add = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    add(b"relay/3.0.1 manifest");
    for file in files {
        add(file.name.as_bytes());
        // A missing path and an empty one are not the same.
        add(&[u8::from(file.relative_path.is_some())]);
        add(file.relative_path.as_deref().unwrap_or("").as_bytes());
        add(&file.size.to_be_bytes());
    }
    hash.finalize().into()
}

/// One line of a record.
#[derive(Debug, Serialize, Deserialize)]
struct Line {
    /// Seconds since 1970.
    at: u64,
    #[serde(flatten)]
    what: What,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum What {
    /// The first line: this folder is ours, and for this transfer.
    Relay { manifest: String },
    /// `<index>.part` is about to be made.
    Part { index: u16 },
    /// This file is verified and about to get its real name.
    Saved { index: u16, sha256: String },
    /// The connection broke. The seven days count from the last line.
    Kept {},
}

/// A transfer that is kept if it breaks. Dropping it deletes what it holds,
/// which is what Cancel does; `keep` leaves everything in place. A program that
/// ends without a word also leaves everything in place.
#[derive(Debug)]
pub struct Unfinished {
    folder: PathBuf,
    /// Locked while a transfer uses it.
    record: File,
    /// The parts that the record names. One that is in work stays open: some disks
    /// number a file anew when it is written to, but path and open file agree.
    parts: BTreeMap<u16, Option<File>>,
    saved: BTreeMap<u16, String>,
    last: u64,
    /// The record could not be written, so it does not tell everything.
    incomplete: bool,
    keep: bool,
    /// The transfer was accepted: from here on Cancel or an error ends it.
    pub begun: bool,
}

impl Unfinished {
    /// Go on with what an earlier try left, or start.
    pub fn take_up(root: &Path, manifest: &[u8; 32]) -> AppResult<Option<Self>> {
        match read_record(&folder_for(root, manifest), &hex(manifest))? {
            Found::Ours(earlier) => Ok(Some(earlier)),
            _ => Self::start(root, manifest),
        }
    }

    /// Start keeping this transfer in `root`, the folder the person chose. What
    /// an earlier try left is deleted. `None` when another transfer of the same
    /// files is running in this folder.
    pub fn start(root: &Path, manifest: &[u8; 32]) -> AppResult<Option<Self>> {
        if cfg!(not(unix)) {
            return Ok(None);
        }
        match read_record(&folder_for(root, manifest), &hex(manifest))? {
            Found::Ours(earlier) => drop(earlier),
            Found::InUse => return Ok(None),
            Found::Nothing => {}
        }
        let folder = folder_for(root, manifest);
        make_folder(&root.join(FOLDER))?;
        make_folder(&folder)?;
        let path = folder.join(RECORD);
        let record = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(&path)?;
        match record.try_lock() {
            Ok(()) => {}
            // Somebody was faster and has it now.
            Err(TryLockError::WouldBlock) => return Ok(None),
            // This disk cannot lock. The empty record was made just now.
            Err(TryLockError::Error(e)) => {
                if is_the_same(&path, &record) && remove(&path) {
                    remove_folders(&folder);
                }
                return Err(e.into());
            }
        }
        let mut new = Self {
            folder,
            record,
            parts: BTreeMap::new(),
            saved: BTreeMap::new(),
            last: 0,
            incomplete: false,
            keep: false,
            begun: false,
        };
        if !new.is_still_ours() {
            return Ok(None);
        }
        new.try_second_name()?;
        new.write(What::Relay {
            manifest: hex(manifest),
        })?;
        Ok(Some(new))
    }

    /// A finished file gets its real name as a second name of its part. Nothing
    /// is kept on a disk without them (exFAT, FAT), or that numbers by name.
    fn try_second_name(&self) -> AppResult<()> {
        let trial = self.folder.join(TRIAL);
        std::fs::hard_link(self.folder.join(RECORD), &trial)?;
        let same = is_the_same(&trial, &self.record);
        let good = remove(&trial) && same;
        let why = "this disk does not keep two names for one file";
        good.then_some(()).ok_or(AppError::Transfer(why.into()))
    }

    /// Make the part of file `index`. The record names it first. `None` when that
    /// is not possible, or when a file is there that is not ours: then nothing
    /// of this transfer is kept any more, and that file is not touched.
    pub fn new_part(&mut self, index: u16) -> Option<(PathBuf, File)> {
        let path = self.folder.join(part_name(index));
        if !self.is_still_ours() || path.symlink_metadata().is_ok() {
            return self.give_up(index, "something else is in its place");
        }
        let named = self.parts.contains_key(&index) && !self.saved.contains_key(&index);
        if !named && !self.note(What::Part { index }) {
            return None;
        }
        let made = OpenOptions::new().write(true).create_new(true).open(&path);
        match made.and_then(|file| Ok((file.try_clone()?, file))) {
            Ok((ours, file)) => {
                self.parts.insert(index, Some(ours));
                // What was saved under this number before starts again.
                self.saved.remove(&index);
                Some((path, file))
            }
            Err(e) => self.give_up(index, &e.to_string()),
        }
    }

    fn give_up<T>(&mut self, index: u16, why: &str) -> Option<T> {
        warn!("this transfer cannot be kept any more: {why}");
        self.parts.remove(&index);
        self.incomplete = true;
        None
    }

    /// Files that got their real name in an earlier try, with their SHA-256.
    pub fn saved_files(&self) -> &BTreeMap<u16, String> {
        &self.saved
    }

    /// Whether there is anything to look at.
    pub fn has_something(&self) -> bool {
        !self.parts.is_empty() || !self.saved.is_empty()
    }

    /// Open the part of file `index` from an earlier try, if it can be gone on
    /// with. A part with a second name is the finished file as well, which
    /// belongs to the person: nobody writes into that. A link is not followed.
    pub fn open_part(&mut self, index: u16) -> Option<(PathBuf, File)> {
        let path = self.folder.join(part_name(index));
        let named = self.parts.contains_key(&index) && !self.saved.contains_key(&index);
        if !named || !self.is_still_ours() || !is_real_file(&path) {
            return None;
        }
        let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if !is_the_same(&path, &file) || !has_one_name(&meta) {
            return None;
        }
        self.parts.insert(index, Some(file.try_clone().ok()?));
        Some((path, file))
    }

    /// Let go of the part of file `index`. The file starts again.
    pub fn forget_part(&mut self, index: u16) -> AppResult<()> {
        if !self.parts.contains_key(&index) {
            return Ok(());
        }
        if self.was_part_replaced(index) {
            self.give_up::<()>(index, "a part was replaced");
            return Ok(());
        }
        if !self.is_still_ours() || !remove(&self.folder.join(part_name(index))) {
            return Err(AppError::Transfer("an old part is in the way".into()));
        }
        Ok(())
    }

    /// Note that file `index` is verified, before it gets its real name.
    pub fn saved(&mut self, index: u16, sha256: &[u8; 32]) {
        let sha256 = hex(sha256);
        let what = What::Saved {
            index,
            sha256: sha256.clone(),
        };
        if self.note(what) {
            self.saved.insert(index, sha256);
        }
    }

    /// File `index` has its real name, and its part is gone.
    pub fn published(&mut self, index: u16) {
        self.parts.remove(&index);
    }

    /// The connection broke: leave everything for a later try. Without a whole
    /// record, or with nothing in it, there is nothing to go on with.
    pub fn keep(mut self) {
        let something = !self.parts.is_empty() || !self.saved.is_empty();
        self.keep = something && self.note(What::Kept {});
        if self.keep {
            info!("kept an unfinished transfer ({} parts)", self.parts.len());
        }
    }

    /// Write a line, or give up keeping. A good transfer does not end here.
    fn note(&mut self, what: What) -> bool {
        if !self.incomplete {
            if let Err(e) = self.write(what) {
                warn!("this transfer cannot be kept any more: {e}");
                self.incomplete = true;
            }
        }
        !self.incomplete
    }

    fn write(&mut self, what: What) -> AppResult<()> {
        let at = now();
        let line = serde_json::to_string(&Line { at, what })
            .map_err(|e| AppError::Serialization(format!("record: {e}")))?;
        if self.record.metadata()?.len() + line.len() as u64 >= RECORD_LIMIT {
            return Err(AppError::Transfer("the record is full".into()));
        }
        // One call, so a line is there or it is torn, and never two at once.
        self.record.write_all(format!("{line}\n").as_bytes())?;
        self.last = at;
        Ok(())
    }

    /// Whether this path still leads to the record that is open and locked here.
    /// The folder could have been moved, replaced or covered by another disk.
    fn is_still_ours(&self) -> bool {
        let parent = self.folder.parent().unwrap_or(&self.folder);
        is_real_folder(parent)
            && is_real_folder(&self.folder)
            && is_the_same(&self.folder.join(RECORD), &self.record)
    }

    /// Whether something else lies where this program made or opened a part.
    fn was_part_replaced(&self, index: u16) -> bool {
        let path = self.folder.join(part_name(index));
        let ours = self.parts.get(&index).and_then(Option::as_ref);
        ours.is_some_and(|ours| path.symlink_metadata().is_ok() && !is_the_same(&path, ours))
    }

    /// The only place that deletes a transfer.
    fn delete(&self) {
        let mut all = true;
        for index in self.parts.keys() {
            // Asked again each time: a long list takes a while.
            if !self.is_still_ours() {
                break;
            }
            // Another program put its own file there while the transfer ran.
            if self.was_part_replaced(*index) {
                warn!("a part was replaced; it is not deleted");
                continue;
            }
            all &= remove(&self.folder.join(part_name(*index)));
        }
        if !self.is_still_ours() {
            warn!("the unfinished transfer is not where it was; nothing more is deleted");
            return;
        }
        // The program ended in the middle of `try_second_name`.
        let trial = self.folder.join(TRIAL);
        if is_the_same(&trial, &self.record) {
            remove(&trial);
        }
        // The record goes last: as long as a part of ours is there, something
        // names it.
        if all && remove(&self.folder.join(RECORD)) {
            remove_folders(&self.folder);
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.keep {
            self.delete();
        }
    }
}

/// The only call that deletes a file. The path is a name from a record of ours.
fn remove(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            warn!("could not delete an unfinished part: {e}");
            false
        }
        _ => true,
    }
}

/// Both fail when somebody else put something there. Then it stays.
fn remove_folders(folder: &Path) {
    if std::fs::remove_dir(folder).is_ok() {
        if let Some(parent) = folder.parent() {
            std::fs::remove_dir(parent).ok();
        }
    }
}

/// Delete transfers in `root` that broke more than seven days ago. Anything
/// that is not ours, or in use, stays.
pub fn delete_expired(root: &Path) {
    delete_expired_at(root, now());
}

fn delete_expired_at(root: &Path, now: u64) {
    if !is_real_folder(&root.join(FOLDER)) {
        return;
    }
    let Ok(folders) = std::fs::read_dir(root.join(FOLDER)) else {
        return;
    };
    for entry in folders.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // The record must be for the folder it lies in.
        if let Ok(Found::Ours(mut old)) = read_record(&entry.path(), &name) {
            old.keep = now.saturating_sub(old.last) < KEEP_FOR.as_secs();
            // The clock was ahead then. The seven days begin now.
            if old.last > now {
                old.note(What::Kept {});
            }
        }
        // On a network drive an empty folder can stay behind: the record is
        // still open when it is deleted. Only an empty one goes.
        if is_name_of_ours(&name) && is_real_folder(&entry.path()) {
            remove_folders(&entry.path());
        }
    }
}

enum Found {
    Nothing,
    InUse,
    Ours(Unfinished),
}

/// Read the record in `folder`. It is ours only if its first line says so and
/// names a manifest that begins with `manifest`.
fn read_record(folder: &Path, manifest: &str) -> AppResult<Found> {
    let path = folder.join(RECORD);
    let parent = folder.parent().unwrap_or(folder);
    if !is_real_folder(parent) || !is_real_folder(folder) || !is_real_file(&path) {
        return Ok(Found::Nothing);
    }
    let mut record = OpenOptions::new().read(true).append(true).open(&path)?;
    match record.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(Found::InUse),
        Err(TryLockError::Error(e)) => return Err(e.into()),
    }
    let mut text = String::new();
    let read = (&mut record).take(RECORD_LIMIT).read_to_string(&mut text);
    if !read.is_ok_and(|n| (n as u64) < RECORD_LIMIT) {
        return Ok(Found::Nothing);
    }
    // Only the end can be torn. It names a part that was never made, and goes,
    // so that the next line does not run into it. Any other line that cannot be
    // read is not from here, or from a later version: leave it all alone.
    let whole = text.rfind('\n').map_or(0, |end| end + 1);
    let lines: Result<Vec<Line>, _> = text[..whole].lines().map(serde_json::from_str).collect();
    let Ok(lines) = lines else {
        return Ok(Found::Nothing);
    };
    let started = match lines.first() {
        Some(Line {
            at,
            what: What::Relay { manifest: ours },
        }) if is_name_of_ours(manifest) && ours.starts_with(manifest) => *at,
        // The program ended before the first line.
        None if text.is_empty() && is_name_of_ours(manifest) => 0,
        _ => return Ok(Found::Nothing),
    };
    let mut found = Unfinished {
        folder: folder.to_path_buf(),
        record,
        parts: BTreeMap::new(),
        saved: BTreeMap::new(),
        last: started,
        incomplete: false,
        // Until it is clear that this is the file that was locked.
        keep: true,
        begun: false,
    };
    for line in lines {
        found.last = line.at;
        match line.what {
            What::Relay { .. } | What::Kept {} => {}
            What::Part { index } => {
                found.parts.insert(index, None);
                found.saved.remove(&index);
            }
            What::Saved { index, sha256 } => {
                found.saved.insert(index, sha256);
            }
        }
    }
    // It was deleted, and perhaps made anew, between open and lock.
    if !found.is_still_ours() {
        return Ok(Found::InUse);
    }
    found.record.set_len(whole as u64)?;
    found.keep = false;
    Ok(Found::Ours(found))
}

fn folder_for(root: &Path, manifest: &[u8; 32]) -> PathBuf {
    root.join(FOLDER).join(&hex(manifest)[..32])
}

/// The beginning of a manifest hash, at least as long as our folder names.
fn is_name_of_ours(name: &str) -> bool {
    name.len() >= 32 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn part_name(index: u16) -> String {
    format!("{index}.part")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Make a folder, or take the one that is there if it is not a link.
fn make_folder(path: &Path) -> AppResult<()> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && is_real_folder(path) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn is_real_folder(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Whether another program put a different file at `path`, or took ours away.
pub(crate) fn was_replaced(path: &Path, open: &File) -> bool {
    // Elsewhere files cannot be told apart.
    cfg!(unix) && !is_the_same(path, open)
}

/// Whether the file at `path` is the one that is open here.
fn is_the_same(path: &Path, open: &File) -> bool {
    let (Ok(there), Ok(here)) = (std::fs::symlink_metadata(path), open.metadata()) else {
        return false;
    };
    identity(&there).is_some_and(|id| identity(&here) == Some(id))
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

#[cfg(unix)]
fn has_one_name(meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1
}

#[cfg(not(unix))]
fn has_one_name(_: &Metadata) -> bool {
    false
}

fn is_real_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 32] = [0xab; 32];
    /// Long after everything here.
    const LATER: u64 = u64::MAX / 2;

    fn file(name: &str, path: Option<&str>, size: u64) -> FileInfo {
        FileInfo {
            name: name.into(),
            size,
            relative_path: path.map(Into::into),
        }
    }

    /// Everything below a folder, with the folders, in order.
    fn tree(root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut todo = vec![root.to_path_buf()];
        while let Some(folder) = todo.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                found.push(path.strip_prefix(root).unwrap().display().to_string());
                if is_real_folder(&path) {
                    todo.push(path);
                }
            }
        }
        found.sort();
        found
    }

    /// Make a part with something in it.
    fn half(transfer: &mut Unfinished, index: u16) -> PathBuf {
        let (path, mut file) = transfer.new_part(index).unwrap();
        file.write_all(b"half").unwrap();
        path
    }

    /// A transfer that broke with one part and one saved file.
    fn broken(root: &Path, id: &[u8; 32]) -> PathBuf {
        let mut transfer = Unfinished::start(root, id).unwrap().unwrap();
        let part = half(&mut transfer, 3);
        transfer.saved(1, &[7; 32]);
        transfer.keep();
        part
    }

    #[test]
    fn the_manifest_changes_with_everything_that_was_offered() {
        let base = manifest_hash(&[file("a", None, 1), file("b", None, 2)]);
        let others = [
            vec![file("a", None, 1)],
            vec![file("b", None, 2), file("a", None, 1)],
            vec![file("a", None, 1), file("b", None, 3)],
            vec![file("a", Some("a"), 1), file("b", None, 2)],
            vec![file("a", Some(""), 1), file("b", None, 2)],
            vec![file("ab", None, 1), file("", None, 2)],
        ];
        for other in &others {
            assert_ne!(manifest_hash(other), base, "{other:?}");
        }
        assert_eq!(
            manifest_hash(&[file("a", None, 1), file("b", None, 2)]),
            base
        );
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

    #[test]
    fn a_dropped_transfer_leaves_nothing_and_a_broken_one_stays() {
        let root = tempfile::tempdir().unwrap();
        let mut dropped = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        half(&mut dropped, 0);
        // Named, but never made.
        assert!(dropped.note(What::Part { index: 9 }));
        dropped.parts.insert(9, None);
        drop(dropped);
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));

        let part = broken(root.path(), &ID);
        assert_eq!(std::fs::read(&part).unwrap(), b"half");
        let folder = folder_for(root.path(), &ID);
        let Found::Ours(mut again) = read_record(&folder, &hex(&ID)).unwrap() else {
            panic!("the record should be found");
        };
        assert!(again.parts.keys().eq([&3]));
        assert_eq!(again.saved, BTreeMap::from([(1, "07".repeat(32))]));
        again.keep = true;
        drop(again);
        // A new start of the same transfer clears the old try.
        drop(Unfinished::start(root.path(), &ID).unwrap());
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));
    }

    #[test]
    fn a_transfer_without_anything_in_it_is_not_kept() {
        let root = tempfile::tempdir().unwrap();
        Unfinished::start(root.path(), &ID).unwrap().unwrap().keep();
        assert!(tree(root.path()).is_empty());
    }

    #[test]
    fn two_transfers_of_the_same_files_do_not_touch_each_other() {
        let root = tempfile::tempdir().unwrap();
        let mut first = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        let part = half(&mut first, 0);
        assert!(Unfinished::start(root.path(), &ID).unwrap().is_none());
        delete_expired_at(root.path(), LATER);
        assert!(part.exists());
    }

    /// The lines of the record in the folder of `part`.
    fn lines(part: &Path) -> String {
        std::fs::read_to_string(part.with_file_name(RECORD)).unwrap()
    }

    #[test]
    fn a_transfer_expires_after_seven_days_and_not_before() {
        let root = tempfile::tempdir().unwrap();
        let part = broken(root.path(), &ID);
        assert!(lines(&part).trim_end().ends_with(r#""kept":{}}"#));
        let week = 7 * 24 * 60 * 60;
        delete_expired(root.path());
        delete_expired_at(root.path(), now() + week - 60);
        assert!(part.exists());
        delete_expired_at(root.path(), now() + week);
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));
    }

    #[test]
    fn a_clock_that_was_ahead_does_not_keep_it_for_ever() {
        let root = tempfile::tempdir().unwrap();
        let part = broken(root.path(), &ID);
        let ahead = format!("{}{{\"at\":{LATER},\"kept\":{{}}}}\n", lines(&part));
        std::fs::write(part.with_file_name(RECORD), ahead).unwrap();
        delete_expired(root.path());
        assert!(part.exists());
        delete_expired_at(root.path(), now() + KEEP_FOR.as_secs());
        assert!(!part.exists());
    }

    /// Another program put a part back without its record. It is not ours: it
    /// is neither written to nor deleted, and nothing is kept this time.
    #[test]
    fn a_foreign_file_in_the_place_of_a_part_stays() {
        let root = tempfile::tempdir().unwrap();
        let folder = folder_for(root.path(), &ID);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("0.part"), b"mine").unwrap();
        let mut transfer = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        let ours = half(&mut transfer, 1);
        assert!(transfer.new_part(0).is_none());
        assert!(!lines(&ours).contains(r#""part":{"index":0}"#));
        transfer.keep();
        assert_eq!(std::fs::read(folder.join("0.part")).unwrap(), b"mine");
        assert!(!ours.exists() && !folder.join(RECORD).exists());
    }

    /// A part that another program replaced while the transfer ran.
    #[test]
    fn a_part_that_was_replaced_is_not_deleted() {
        let root = tempfile::tempdir().unwrap();
        let mut transfer = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        let part = half(&mut transfer, 0);
        let theirs = root.path().join("theirs");
        std::fs::write(&theirs, b"mine").unwrap();
        std::fs::rename(&theirs, &part).unwrap();
        drop(transfer);
        assert_eq!(std::fs::read(&part).unwrap(), b"mine");
    }

    #[test]
    fn empty_folders_with_our_names_go_and_others_stay() {
        let root = tempfile::tempdir().unwrap();
        let folder = |name: &str| root.path().join(FOLDER).join(name);
        std::fs::create_dir_all(folder(&"ab".repeat(16))).unwrap();
        std::fs::create_dir_all(folder(&"cd".repeat(16))).unwrap();
        std::fs::create_dir_all(folder("holiday")).unwrap();
        std::fs::write(folder(&"cd".repeat(16)).join("mine"), b"mine").unwrap();
        delete_expired(root.path());
        assert!(!folder(&"ab".repeat(16)).exists());
        assert!(folder(&"cd".repeat(16)).join("mine").exists());
        assert!(folder("holiday").exists());
    }

    /// The program ended in the middle of the trial, before the first line.
    #[test]
    fn an_empty_record_does_not_block_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let folder = folder_for(root.path(), &ID);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(RECORD), b"").unwrap();
        std::fs::hard_link(folder.join(RECORD), folder.join(TRIAL)).unwrap();
        assert!(Unfinished::start(root.path(), &ID).unwrap().is_some());
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));
    }

    /// A record that cannot be written ends the keeping, not the transfer.
    #[test]
    fn a_full_record_gives_up_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        let mut transfer = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        half(&mut transfer, 0);
        transfer.record.set_len(RECORD_LIMIT).unwrap();
        assert!(transfer.new_part(1).is_none());
        transfer.saved(0, &[7; 32]);
        transfer.keep();
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));
    }

    #[test]
    fn a_huge_record_is_not_read() {
        let root = tempfile::tempdir().unwrap();
        let part = broken(root.path(), &ID);
        let record = OpenOptions::new()
            .write(true)
            .open(part.with_file_name(RECORD))
            .unwrap();
        record.set_len(1 << 40).unwrap();
        delete_expired_at(root.path(), LATER);
        assert!(part.exists());
    }

    /// The folder was replaced while the transfer ran. Neither the new one nor
    /// the one that was moved away is touched.
    #[test]
    fn a_folder_that_was_swapped_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let mut transfer = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        let part = half(&mut transfer, 3);
        std::fs::rename(root.path().join(FOLDER), root.path().join("moved")).unwrap();
        let theirs = broken(root.path(), &ID);
        assert_eq!(theirs, part);
        assert!(transfer.new_part(4).is_none());
        drop(transfer);
        assert!(theirs.exists());
        assert_eq!(tree(&root.path().join("moved")).len(), 3);
    }

    /// Another transfer deleted the record and began anew between our open and
    /// our lock: what is locked here is not what lies there.
    #[test]
    fn a_lock_on_a_record_that_is_gone_deletes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let part = broken(root.path(), &ID);
        let Found::Ours(old) = read_record(part.parent().unwrap(), &hex(&ID)).unwrap() else {
            panic!("the record should be found");
        };
        std::fs::remove_file(part.with_file_name(RECORD)).unwrap();
        std::fs::remove_file(&part).unwrap();
        let mut new = Unfinished::start(root.path(), &ID).unwrap().unwrap();
        assert_eq!(half(&mut new, 3), part);
        drop(old);
        assert!(part.exists() && part.with_file_name(RECORD).exists());
        assert!(new.is_still_ours());
    }

    /// Whatever else lies there, by whatever name, is not ours to delete.
    #[test]
    fn nothing_that_the_record_does_not_name_is_deleted() {
        let root = tempfile::tempdir().unwrap();
        let folder = broken(root.path(), &ID).parent().unwrap().to_path_buf();
        for foreign in ["4.part", "photo.jpg", "03.part"] {
            std::fs::write(folder.join(foreign), b"mine").unwrap();
        }
        // A folder that looks like ours, with a record that is not.
        let other = root.path().join(FOLDER).join("cd".repeat(16));
        std::fs::create_dir(&other).unwrap();
        let first = format!(r#"{{"at":1,"relay":{{"manifest":"{}"}}}}"#, "cd".repeat(32));
        let later =
            format!("{first}\n{{\"at\":1,\"new\":{{}}}}\n{{\"at\":1,\"part\":{{\"index\":3}}}}\n");
        let other_id = r#"{"at":1,"relay":{"manifest":"abab"}}"#.to_string() + "\n";
        // The third is ours but from a later version, with a line in the middle
        // that this one cannot read.
        for record in ["{}\n", "hello", &later, &other_id] {
            std::fs::write(other.join(RECORD), record).unwrap();
            std::fs::write(other.join("3.part"), b"mine").unwrap();
            delete_expired_at(root.path(), LATER);
            assert!(other.join("3.part").exists(), "{record}");
            assert_eq!(std::fs::read_to_string(other.join(RECORD)).unwrap(), record);
        }
        let ours = folder.strip_prefix(root.path()).unwrap().display();
        let left = tree(root.path());
        for foreign in ["4.part", "photo.jpg", "03.part"] {
            assert!(left.contains(&format!("{ours}/{foreign}")), "{left:?}");
        }
        for gone in ["3.part", RECORD] {
            assert!(!left.contains(&format!("{ours}/{gone}")), "{left:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_neither_followed_nor_used() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        // The part was swapped for a link: the link goes, its target stays.
        let precious = outside.path().join("precious");
        std::fs::write(&precious, b"mine").unwrap();
        let part = broken(root.path(), &ID);
        std::fs::remove_file(&part).unwrap();
        symlink(&precious, &part).unwrap();
        delete_expired_at(root.path(), LATER);
        assert_eq!(std::fs::read(&precious).unwrap(), b"mine");
        assert!(tree(root.path()).is_empty());

        // The whole folder is a link to somebody else's kept transfer.
        let theirs = broken(outside.path(), &ID);
        symlink(outside.path().join(FOLDER), root.path().join(FOLDER)).unwrap();
        delete_expired_at(root.path(), LATER);
        assert!(theirs.exists());
        assert!(Unfinished::start(root.path(), &ID).is_err());
        assert!(theirs.exists());
    }

    #[test]
    fn a_torn_last_line_is_left_out() {
        let root = tempfile::tempdir().unwrap();
        let folder = broken(root.path(), &ID).parent().unwrap().to_path_buf();
        let mut record = OpenOptions::new()
            .append(true)
            .open(folder.join(RECORD))
            .unwrap();
        record.write_all(br#"{"at":17,"part":{"ind"#).unwrap();
        drop(record);
        delete_expired_at(root.path(), LATER);
        assert!(tree(root.path()).is_empty(), "{:?}", tree(root.path()));
    }
}
