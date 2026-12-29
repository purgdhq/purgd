//! Which file it is, and how much space it takes.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;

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

/// Joins major and minor the way `stat` does on Linux.
pub(crate) fn device_number((major, minor): (u32, u32)) -> u64 {
    let (major, minor) = (u64::from(major), u64::from(minor));
    (major & !0xfff) << 32 | (major & 0xfff) << 8 | (minor & !0xff) << 12 | minor & 0xff
}
