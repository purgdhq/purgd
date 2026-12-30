//! Only metadata is read. Files are never opened and symlinks never followed.

mod sensitive;
mod work;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::Metadata;
use std::iter;
use std::num::NonZeroU32;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use crate::platform::{FileId, Home, Mount, entries, id_of, on_disk};
pub use sensitive::user_homes;

pub const LARGE_FILE: u64 = 100_000_000;

/// These make a folder a project too, but purgd knows no build output for them.
const OTHER_MARKERS: [&str; 2] = [".git", "go.mod"];

/// A scan to run. Everything it finds is in [`Scan`].
pub struct Walk<'a> {
    pub roots: &'a [PathBuf],
    /// Only goes to these places in the roots, and reads all that is in them.
    pub only: Option<&'a BTreeSet<PathBuf>>,
    /// A mount point is only entered if it is one of the roots.
    pub mounts: &'a [Mount],
    /// Sensitive folders inside them are only sized.
    pub homes: &'a [Home],
    /// Files in these are noted, as they can be there twice.
    pub noted: &'a [PathBuf],
    /// Programs by the file that they have open.
    pub open: &'a BTreeMap<FileId, BTreeSet<String>>,
    pub stop: &'a AtomicBool,
    /// Called now and then, from any thread.
    pub progress: &'a (dyn Fn(Totals) + Sync),
}

/// For what nobody stops.
pub(crate) static NEVER: AtomicBool = AtomicBool::new(false);

impl<'a> Walk<'a> {
    /// All of these, with nothing known about the computer.
    pub fn new(roots: &'a [PathBuf]) -> Self {
        static NOTHING_OPEN: BTreeMap<FileId, BTreeSet<String>> = BTreeMap::new();
        Self {
            roots,
            only: None,
            mounts: &[],
            homes: &[],
            noted: &[],
            open: &NOTHING_OPEN,
            stop: &NEVER,
            progress: &|_| {},
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub disk: u64,
    /// Everything that is not a folder. A file with several names counts once.
    pub files: u64,
    /// When anything was last modified, in seconds since 1970.
    pub newest: i64,
    /// When anything was last changed in any way, in nanoseconds since 1970. No program can set
    /// this. So if it is still the same, all of it is, but only if it was over when purgd looked:
    /// with a clock that was ahead, later changes can stay below it.
    pub changed: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Folder {
    /// The whole path for a root, otherwise the last part.
    pub name: Box<OsStr>,
    pub id: FileId,
    pub parent: Option<u32>,
    /// Of everything inside, and the folder itself.
    pub totals: Totals,
    pub sensitive: bool,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LargeFile {
    pub path: PathBuf,
    pub folder: u32,
    pub id: FileId,
    pub disk: u64,
    pub modified: i64,
    pub changed: i64,
}

/// Files that can be copies of each other. There can be a million, so little is kept.
#[derive(Debug, Default)]
pub(crate) struct Noted {
    /// The largest first.
    pub files: Vec<NotedFile>,
    /// Each ends with a zero, which no name has in it.
    names: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct NotedFile {
    pub length: u64,
    pub folder: u32,
    /// Where its name starts.
    name: u32,
}

impl Noted {
    fn add(&mut self, folder: u32, length: u64, name: &OsStr) {
        // Names of 4 GB are more than anybody has.
        if let Ok(start) = u32::try_from(self.names.len()) {
            self.names.extend(name.as_bytes());
            self.names.push(0);
            self.files.push(NotedFile {
                length,
                folder,
                name: start,
            });
        }
    }

    pub fn name(&self, file: &NotedFile) -> &OsStr {
        let name = self.names[file.name as usize..].split(|byte| *byte == 0);
        OsStr::from_bytes(name.into_iter().next().unwrap_or_default())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Project {
    pub folder: u32,
    pub markers: Vec<&'static str>,
}

#[derive(Debug, Default)]
pub struct Scan {
    /// In seconds since 1970.
    pub started: i64,
    /// Parents before what is inside them. Nothing inside a sensitive folder is listed.
    pub folders: Vec<Folder>,
    /// By folder. A file with several names is listed once, in the folder where it counts.
    pub large_files: Vec<LargeFile>,
    pub projects: Vec<Project>,
    /// Btrfs subvolumes that are not mounted. Not entered, so their files are not in any size here.
    pub subvolumes: Vec<PathBuf>,
    pub unreadable: Vec<PathBuf>,
    /// Only a number, as paths in sensitive folders are not listed.
    pub unreadable_sensitive: usize,
    /// Something in these could not be read. For a sensitive folder, that is anywhere inside.
    pub incomplete: HashSet<u32>,
    /// On the way to a place that was asked for, so most of what is in them was left out.
    pub(crate) passed: HashSet<u32>,
    /// Files that a program has open, with the folder they are in.
    pub(crate) open: Vec<(u32, FileId)>,
    /// A folder is in here for each one that this user may not open: itself, or the sensitive one
    /// that it is in.
    pub refused: Vec<u32>,
    /// By device and inode. Their space is only free again once all names are gone. Some systems
    /// have millions, so little is kept.
    pub(crate) links: HashMap<u64, HashMap<u64, Link>>,
    pub(crate) names: Vec<Name>,
    pub(crate) noted: Noted,
    /// Folders with files of a program, where files are noted.
    pub(crate) programs: HashSet<u32>,
}

#[derive(Debug)]
pub(crate) struct Link {
    pub disk: u64,
    pub missing: u32,
    /// Index in [`Scan::names`] of the name that counts.
    first: u32,
}

#[derive(Debug)]
pub(crate) struct Name {
    folder: u32,
    next: Option<NonZeroU32>,
}

impl LargeFile {
    fn new(path: PathBuf, folder: u32, id: FileId, totals: Totals) -> Self {
        Self {
            path,
            folder,
            id,
            disk: totals.disk,
            modified: totals.newest,
            changed: totals.changed,
        }
    }
}

impl Scan {
    pub fn path(&self, folder: u32) -> PathBuf {
        let folder = &self.folders[folder as usize];
        match folder.parent {
            Some(parent) => self.path(parent).join(&*folder.name),
            None => PathBuf::from(&folder.name),
        }
    }

    /// The number of a folder that was read whole.
    pub(crate) fn find(&self, path: &Path) -> Option<u32> {
        self.find_any(path).filter(|at| !self.passed.contains(at))
    }

    /// Also of one where only some places inside were read.
    pub(crate) fn find_any(&self, path: &Path) -> Option<u32> {
        let folders = || (0..).zip(&self.folders);
        let roots = folders().filter(|(_, folder)| folder.parent.is_none());
        let roots = roots.filter(|(_, folder)| path.starts_with(&*folder.name));
        let (mut at, root) = roots.max_by_key(|(_, folder)| folder.name.len())?;
        for name in path.strip_prefix(&*root.name).ok()? {
            // What is in a folder always comes after it.
            let mut after = folders().skip(at as usize);
            let inner = after.find(|(_, inner)| inner.parent == Some(at) && *inner.name == *name);
            at = inner?.0;
        }
        Some(at)
    }

    /// Lists the files right in this folder that are large enough. Those with several names count in
    /// only one place, which may be another one.
    pub(crate) fn add_files(&mut self, folder: u32, is_large: &dyn Fn(u64) -> bool) {
        if !is_large(LARGE_FILE - 1) {
            return;
        }
        let path = self.path(folder);
        let mut files = Vec::new();
        for entry in entries(&path) {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let totals = Totals::of(&meta);
            if meta.is_file()
                && meta.nlink() == 1
                && totals.disk < LARGE_FILE
                && is_large(totals.disk)
            {
                files.push(LargeFile::new(entry.path(), folder, id_of(&meta), totals));
            }
        }
        files.sort();
        self.large_files.extend(files);
    }

    pub(crate) fn links(&self) -> impl Iterator<Item = (FileId, &Link)> {
        let links = self.links.iter();
        links
            .flat_map(|(device, links)| links.iter().map(|(inode, link)| ((*device, *inode), link)))
    }

    /// It counts in the first.
    pub(crate) fn folders_of(&self, link: &Link) -> impl Iterator<Item = u32> {
        let name = |i: u32| &self.names[i as usize];
        let next = move |last: &&Name| last.next.map(|next| name(next.get()));
        iter::successors(Some(name(link.first)), next).map(|name| name.folder)
    }

    /// Going backwards, a folder is complete before it is added to its parent.
    fn add_up(&mut self) {
        for i in (0..self.folders.len()).rev() {
            let Folder { parent, totals, .. } = self.folders[i];
            if let Some(parent) = parent {
                self.folders[parent as usize].totals.add(totals);
            }
        }
    }
}

impl Totals {
    fn of(meta: &Metadata) -> Self {
        Self {
            disk: on_disk(meta),
            files: u64::from(!meta.is_dir()),
            newest: meta.mtime(),
            changed: last_change(meta),
        }
    }

    fn add(&mut self, other: Self) {
        self.disk += other.disk;
        self.files += other.files;
        self.touch(other);
    }

    fn touch(&mut self, other: Self) {
        self.newest = self.newest.max(other.newest);
        self.changed = self.changed.max(other.changed);
    }

    /// Keeps `newest` and `changed`. A file can grow between being added and removed.
    fn remove(&mut self, other: Self) {
        self.disk = self.disk.saturating_sub(other.disk);
        self.files = self.files.saturating_sub(other.files);
    }
}

/// In nanoseconds since 1970.
pub(crate) fn clock() -> i64 {
    let time = SystemTime::UNIX_EPOCH.elapsed();
    time.map_or(0, |time| time.as_nanos() as i64)
}

pub(crate) fn last_change(meta: &Metadata) -> i64 {
    meta.ctime() * 1_000_000_000 + meta.ctime_nsec()
}

/// In seconds.
pub(crate) const DAY: i64 = 24 * 60 * 60;

pub fn now() -> i64 {
    clock() / 1_000_000_000
}
