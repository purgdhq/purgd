//! Looks at every file of what is about to go. There can be millions, so it can be stopped.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{FsWord, OFlags};

use super::fiemap;
use crate::failure::{Failure, Reason};
use crate::platform::{OpenFiles, id_of, on_disk};
use crate::trash::TrashError;
use crate::walker::NEVER;

/// How it goes, for as long as it takes.
#[derive(Clone, Copy)]
pub struct Watch<'w> {
    /// Then it ends with an error.
    pub stop: &'w AtomicBool,
    /// Called for each file and folder.
    pub on_file: &'w dyn Fn(),
}

/// Until the end, and nobody looks.
impl Default for Watch<'_> {
    fn default() -> Self {
        Self {
            stop: &NEVER,
            on_file: &|| {},
        }
    }
}

/// Space in these that other files share without having the same inode. Everything, if
/// that can't be found out. Leaves out what is in `others`, but not in `paths`.
pub(super) fn shared<'p>(
    paths: impl IntoIterator<Item = &'p PathBuf>,
    others: &HashSet<PathBuf>,
    watch: Watch,
) -> u64 {
    const BTRFS: FsWord = 0x9123_683e;
    const XFS: FsWord = 0x5846_5342;
    let mut shared = 0;
    let mut names = HashMap::new();
    for path in paths {
        let is_sharing = |fs: rustix::fs::StatFs| [BTRFS, XFS].contains(&fs.f_type);
        if !rustix::fs::statfs(path).is_ok_and(is_sharing) {
            continue;
        }
        let mut look = |path: &Path, meta: &Metadata| {
            let found: &mut u64 = names.entry(id_of(meta)).or_default();
            *found += 1;
            // With names elsewhere it isn't in the size to begin with.
            if meta.is_file() && *found == meta.nlink() {
                let bytes = open_quietly(path).and_then(|file| Ok(fiemap::shared_bytes(&file)?));
                shared += bytes.unwrap_or(on_disk(meta));
            }
        };
        let meta = fs::symlink_metadata(path);
        if meta
            .and_then(|meta| look_at_all(path, &meta, others, watch, &mut look))
            .is_err()
        {
            return u64::MAX;
        }
    }
    shared
}

/// Then removing it frees nothing.
pub(crate) fn shares_all(file: &Path, meta: &Metadata) -> bool {
    shared([&file.to_owned()], &HashSet::new(), Watch::default()) >= on_disk(meta)
}

/// Without changing when it was last read, where that is allowed.
pub(crate) fn open_quietly(path: &Path) -> io::Result<File> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)
    };
    open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))
}

pub(crate) fn check_unused(path: &Path, open: &OpenFiles, watch: Watch) -> Result<(), Reason> {
    check_all(path, open, watch, &mut |_, _| {})
}

/// Fails if a program uses any of it. `look` sees everything too.
pub(super) fn check_all(
    path: &Path,
    open: &OpenFiles,
    watch: Watch,
    look: &mut dyn FnMut(&Path, &Metadata),
) -> Result<(), Reason> {
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::from(TrashError::Gone))?;
    let mut programs = BTreeSet::new();
    let mut look = |path: &Path, meta: &Metadata| {
        programs.extend(open.in_use.get(&id_of(meta)).into_iter().flatten());
        look(path, meta);
    };
    look_at_all(path, &meta, &HashSet::new(), watch, &mut look)
        .map_err(|error| Failure::new(format!("It can't be checked: {error}."), ""))?;
    if programs.is_empty() {
        return Ok(());
    }
    Err(Reason::InUse(programs.into_iter().cloned().collect()))
}

/// Never follows symlinks, and leaves out what is in `others`.
fn look_at_all(
    path: &Path,
    meta: &Metadata,
    others: &HashSet<PathBuf>,
    watch: Watch,
    look: &mut dyn FnMut(&Path, &Metadata),
) -> io::Result<()> {
    if watch.stop.load(Ordering::Relaxed) {
        return Err(io::Error::other("it was stopped"));
    }
    (watch.on_file)();
    look(path, meta);
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let inner = entry.metadata()?;
            if inner.dev() != meta.dev() {
                return Err(io::Error::other("another drive or subvolume is inside it"));
            }
            let path = entry.path();
            if !others.contains(&path) {
                look_at_all(&path, &inner, others, watch, look)?;
            }
        }
    }
    Ok(())
}
