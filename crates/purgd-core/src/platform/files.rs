//! Which file it is, and how much space it takes.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, DirEntry, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Device and inode as `stat` reports them. Two paths to one file have the same.
pub type FileId = (u64, u64);

/// Which file it is, and what changes if somebody writes to it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileState {
    pub id: FileId,
    pub length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileState {
    pub(crate) fn of(meta: &Metadata) -> Self {
        Self {
            id: id_of(meta),
            length: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// The system counts in these, whatever the filesystem uses.
pub(crate) const BLOCK: u64 = 512;

/// The space that it takes, which can be less than its length.
/// About something in an open folder, which has no path to look at.
pub(crate) mod stat {
    use rustix::fs::{FileType, Stat};

    use super::{BLOCK, FileId};

    pub fn is_folder(stat: &Stat) -> bool {
        FileType::from_raw_mode(stat.st_mode) == FileType::Directory
    }

    pub fn is_file(stat: &Stat) -> bool {
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
    }

    pub fn id_of(stat: &Stat) -> FileId {
        (stat.st_dev, stat.st_ino)
    }

    pub fn disk(stat: &Stat) -> u64 {
        stat.st_blocks as u64 * BLOCK
    }
}

pub(crate) fn on_disk(meta: &Metadata) -> u64 {
    meta.blocks() * BLOCK
}

pub(crate) fn id_of(meta: &Metadata) -> FileId {
    (meta.dev(), meta.ino())
}

/// In seconds since 1970, or 0 if nobody knows.
pub(crate) fn modified(path: &Path) -> i64 {
    fs::symlink_metadata(path).map_or(0, |meta| meta.mtime())
}

/// What is in a folder. For where one that can't be read is as good as an empty one.
pub(crate) fn entries(folder: &Path) -> impl Iterator<Item = DirEntry> + use<> {
    fs::read_dir(folder).into_iter().flatten().flatten()
}

/// The space that these take with all in them, each file once. Without what can't be read.
pub(crate) fn space_of(mut paths: Vec<PathBuf>) -> u64 {
    let (mut seen, mut bytes) = (HashSet::new(), 0);
    while let Some(path) = paths.pop() {
        let meta = fs::symlink_metadata(&path).ok();
        let Some(meta) = meta.filter(|meta| seen.insert(id_of(meta))) else {
            continue;
        };
        bytes += on_disk(&meta);
        if meta.is_dir() {
            paths.extend(entries(&path).map(|entry| entry.path()));
        }
    }
    bytes
}

/// The names of the folders in it, without links.
pub(crate) fn folders_in(folder: &Path) -> Vec<String> {
    let is_folder = |entry: &DirEntry| entry.file_type().is_ok_and(|kind| kind.is_dir());
    let folders = entries(folder).filter(is_folder);
    let names = folders.filter_map(|entry| entry.file_name().into_string().ok());
    let mut names: Vec<_> = names.collect();
    names.sort_unstable();
    names
}

/// Not a link to one.
pub(crate) fn is_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// What can't be read counts as there.
pub(crate) fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

pub(crate) fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}
