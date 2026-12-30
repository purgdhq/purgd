//! Which file it is, and how much space it takes.

use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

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

pub(crate) fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}
