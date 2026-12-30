//! The user's Trash as in the freedesktop spec 1.0. Everything goes through open folders, so
//! that nobody can swap a folder for a symlink halfway. A move is always a rename, never a
//! copy, so it only works on the filesystem that the Trash is on.

mod info;

use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rustix::fs::{self as unix, AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags};
use rustix::fs::{ResolveFlags, Stat};
use rustix::io::Errno;

use crate::apps::App;
use crate::failure::Failure;
use crate::platform::{BLOCK, FileId, Home, Mount};
use crate::store::{Action, Status, Store, StoreError, What};
use crate::walker::{Scan, Walk};

/// For looking things up in a folder, which needs no right to list it.
const LOOK_UP: OFlags = OFlags::PATH.union(OFlags::DIRECTORY);
const LIST: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY);
const NO_SYMLINKS: ResolveFlags = ResolveFlags::NO_SYMLINKS;
/// Nor into another filesystem.
const INSIDE: ResolveFlags = NO_SYMLINKS.union(ResolveFlags::NO_XDEV);

/// The Trash of this user on the drive of their home. Nothing else moves or deletes their files.
pub struct Trash<'a> {
    home: PathBuf,
    path: PathBuf,
    mounts: &'a [Mount],
}

struct Folders {
    files: OwnedFd,
    info: OwnedFd,
}

#[derive(Clone, Debug)]
pub struct TrashItem {
    pub name: OsString,
    /// Where it was. `None` if the Trash doesn't say, so it can't be restored.
    pub original: Option<PathBuf>,
    /// Local time, like `2026-12-31T23:59:59`.
    pub deleted: Option<String>,
    pub bytes: u64,
    /// `None` if only the information about it is left.
    pub id: Option<FileId>,
    pub is_folder: bool,
}

#[derive(Debug)]
pub enum TrashError {
    BadPath,
    InTrash,
    Symlink,
    OtherDrive,
    NoTrash(Errno),
    Exists,
    NoParent,
    NoOrigin,
    Changed,
    ChangedSinceScan,
    Gone,
    Denied,
    OldKernel,
    Other(Errno),
    /// Nothing was done.
    Log(StoreError),
}

type Result<T, E = TrashError> = std::result::Result<T, E>;

impl<'a> Trash<'a> {
    pub fn new(home: &Home, mounts: &'a [Mount]) -> Self {
        Self {
            home: home.path.clone(),
            path: resolved(home.data().join("Trash")),
            mounts,
        }
    }

    /// Only if it still is the one with this `id`. Its space is not free yet.
    /// If it is an app, the log has to say so, as it can leave something behind.
    pub fn trash(
        &self,
        store: &Store,
        path: &Path,
        id: FileId,
        item: &str,
        app: Option<&App>,
    ) -> Result<Action> {
        logged(store, What::Clean, path, |action| {
            action.item = Some(item.to_owned());
            action.app = app.cloned();
            let (parent, name) = split(path)?;
            if path.starts_with(&self.path) || self.path.starts_with(path) {
                return Err(TrashError::InTrash);
            }
            let folder = open(CWD, parent, LOOK_UP, NO_SYMLINKS)?;
            let stat = unix::statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
                return Err(TrashError::Symlink);
            }
            if id_of(&stat) != id {
                return Err(TrashError::ChangedSinceScan);
            }
            action.bytes = if is_folder(&stat) {
                let scan = self.measure(path.to_owned());
                scan.folders.first().map_or(0, |folder| folder.totals.disk)
            } else {
                disk(&stat)
            };
            let date = store.local_time(action.time).map_err(TrashError::Log)?;
            let trash = self.open(true).map_err(TrashError::NoTrash)?;
            action.name = Some(trash.put(&folder, name, &info::write(path, &date))?);
            Ok(())
        })
    }

    /// Also what is left of incomplete items.
    pub fn list(&self) -> Result<Vec<TrashItem>> {
        let trash = match self.open(false) {
            Err(Errno::NOENT) => return Ok(Vec::new()),
            result => result.map_err(TrashError::NoTrash)?,
        };
        let scan = self.measure(self.path.join("files"));
        let folders = scan.folders.iter().filter(|f| f.parent == Some(0));
        let folders: HashMap<_, _> = folders.map(|f| (&*f.name, f.totals.disk)).collect();
        let mut names = list_folder(&trash.files)?;
        for name in list_folder(&trash.info)? {
            let name = name.to_bytes().strip_suffix(info::SUFFIX);
            names.extend(name.and_then(|name| CString::new(name).ok()));
        }
        names.sort_unstable();
        names.dedup();
        let items = names.into_iter().map(|name| {
            let stat = unix::statat(&trash.files, &name, AtFlags::SYMLINK_NOFOLLOW).ok();
            let name = OsString::from_vec(name.into_bytes());
            let (original, deleted) = trash.read_info(&name);
            let bytes = folders.get(&*name).copied();
            TrashItem {
                bytes: bytes.or(stat.as_ref().map(disk)).unwrap_or(0),
                is_folder: stat.as_ref().is_some_and(is_folder),
                id: stat.map(|stat| id_of(&stat)),
                name,
                original,
                deleted,
            }
        });
        Ok(items.collect())
    }

    /// Where the item is now, with the sizes of its folders. Its own is the first.
    pub fn look_inside(&self, item: &TrashItem) -> Result<(PathBuf, Scan)> {
        let path = self.path.join("files").join(&item.name);
        let scan = self.measure(path.clone());
        match scan.folders.first() {
            Some(folder) if Some(folder.id) == item.id => Ok((path, scan)),
            _ => Err(TrashError::Changed),
        }
    }

    pub fn restore(&self, store: &Store, item: &TrashItem) -> Result<Action> {
        self.change(store, What::Restore, item, |trash, action| {
            let original = item.original.as_deref().ok_or(TrashError::NoOrigin)?;
            item.id.ok_or(TrashError::Gone)?;
            let (parent, name) = split(original)?;
            let folder = self.open_or_create(parent)?;
            rename_new(&trash.files, &item.name, &folder, name)?;
            action.bytes = item.bytes;
            // If this fails, the list shows it as an item without files.
            let _ = trash.remove_info(&item.name);
            Ok(())
        })
    }

    /// The caller must have shown exactly this item to the user, who said yes.
    pub fn delete(&self, store: &Store, item: &TrashItem) -> Result<Action> {
        self.change(store, What::Delete, item, |trash, action| {
            if item.id.is_some() {
                remove(&trash.files, &item.name, &mut action.bytes)?;
            }
            match trash.remove_info(&item.name) {
                Err(Errno::NOENT) => Ok(()),
                result => Ok(result?),
            }
        })
    }

    /// Only if its name still means the same item.
    fn change(
        &self,
        store: &Store,
        what: What,
        item: &TrashItem,
        act: impl FnOnce(&Folders, &mut Action) -> Result<()>,
    ) -> Result<Action> {
        let now = self.path.join("files").join(&item.name);
        let path = item.original.as_ref().unwrap_or(&now);
        logged(store, what, path, |action| {
            action.name = Some(item.name.clone());
            let trash = self.open(false).map_err(TrashError::NoTrash)?;
            match unix::statat(&trash.files, &item.name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if Some(id_of(&stat)) != item.id => {
                    return Err(TrashError::Changed);
                }
                Err(error) if error != Errno::NOENT || item.id.is_some() => {
                    return Err(error.into());
                }
                _ => {}
            }
            act(&trash, action)
        })
    }

    fn open(&self, can_create: bool) -> Result<Folders, Errno> {
        let folder = |name| {
            let path = self.path.join(name);
            if can_create {
                let mut folders = DirBuilder::new();
                folders.recursive(true).mode(0o700);
                folders.create(&path).map_err(errno)?;
            }
            open(CWD, &path, LIST, NO_SYMLINKS)
        };
        Ok(Folders {
            files: folder("files")?,
            info: folder("info")?,
        })
    }

    /// Creates what is missing, but only in the home.
    fn open_or_create(&self, path: &Path) -> Result<OwnedFd> {
        let inside = match open(CWD, path, LOOK_UP, NO_SYMLINKS) {
            Err(Errno::NOENT) => path.strip_prefix(&self.home),
            result => return Ok(result?),
        };
        let mut folder = open(CWD, &self.home, LOOK_UP, NO_SYMLINKS)?;
        for name in inside.map_err(|_| TrashError::NoParent)? {
            match unix::mkdirat(&folder, name, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            folder = open(folder, Path::new(name), LOOK_UP, NO_SYMLINKS)?;
        }
        Ok(folder)
    }

    fn measure(&self, folder: PathBuf) -> Scan {
        Walk {
            roots: &[folder],
            mounts: self.mounts,
            only: None,
            homes: &[],
            noted: &[],
            open: &BTreeMap::new(),
            stop: &AtomicBool::new(false),
            progress: &|_| {},
        }
        .run()
    }
}

impl Folders {
    /// Moves something in under a free name, which it returns.
    fn put(&self, folder: &OwnedFd, name: &OsStr, info: &[u8]) -> Result<OsString, Errno> {
        let mut number = 0;
        loop {
            number += 1;
            let chosen = info::free_name(name, number);
            let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
            // This reserves the name.
            let mode = Mode::RUSR | Mode::WUSR;
            let file = match unix::openat(&self.info, info::name(&chosen), flags, mode) {
                Err(Errno::EXIST) => continue,
                result => File::from(result?),
            };
            // On the disk before the move: after a power loss, nobody would know where it was.
            let written = (&file).write_all(info).and_then(|()| file.sync_all());
            let moved = written.map_err(errno);
            match moved.and_then(|()| rename_new(folder, name, &self.files, &chosen)) {
                Ok(()) => return Ok(chosen),
                Err(error) => {
                    self.remove_info(&chosen)?;
                    if error != Errno::EXIST {
                        return Err(error);
                    }
                }
            }
        }
    }

    fn read_info(&self, item: &OsStr) -> (Option<PathBuf>, Option<String>) {
        // A pipe with this name must not block.
        let flags = OFlags::RDONLY | OFlags::NONBLOCK;
        let mut text = Vec::new();
        let file = open(&self.info, Path::new(&info::name(item)), flags, INSIDE);
        let _ = file.map(|file| File::from(file).read_to_end(&mut text));
        info::read(&text)
    }

    fn remove_info(&self, item: &OsStr) -> Result<(), Errno> {
        unix::unlinkat(&self.info, info::name(item), AtFlags::empty())
    }
}

/// The log knows about it before it starts.
fn logged(
    store: &Store,
    what: What,
    path: &Path,
    act: impl FnOnce(&mut Action) -> Result<()>,
) -> Result<Action> {
    let mut action = Action::new(what, path, 0, Status::Started);
    let row = match store.log(None, &action) {
        Ok(row) => Some(row),
        // Deleting makes room for the log.
        Err(StoreError::Full) if what == What::Delete => None,
        Err(error) => return Err(TrashError::Log(error)),
    };
    let result = act(&mut action);
    action.result = match &result {
        Ok(()) => Status::Done,
        Err(error) => Status::Failed(error.into()),
    };
    let saved = store.log(row, &action);
    result?;
    // It was done all the same.
    action.unlogged = saved.err().map(|error| error.to_string());
    Ok(action)
}

/// A folder that is being emptied.
struct Level {
    name: CString,
    id: FileId,
    disk: u64,
    left: Vec<CString>,
}

/// Only the innermost folder is open: there can be more folders in each other than files that a
/// program may open.
fn remove(files: &OwnedFd, name: &OsStr, freed: &mut u64) -> Result<()> {
    let mut inside = files.try_clone().map_err(errno)?;
    let mut levels = vec![Level {
        name: CString::default(),
        id: id_of(&unix::fstat(files)?),
        disk: 0,
        left: vec![CString::new(name.as_bytes()).map_err(|_| TrashError::BadPath)?],
    }];
    while let Some(level) = levels.last_mut() {
        if let Some(name) = level.left.pop() {
            let stat = unix::statat(&inside, &name, AtFlags::SYMLINK_NOFOLLOW)?;
            if is_folder(&stat) {
                inside = open_to_empty(&inside, &name, &stat)?;
                levels.push(Level {
                    name,
                    id: id_of(&unix::fstat(&inside)?),
                    disk: disk(&stat),
                    left: list_folder(&inside)?,
                });
                continue;
            }
            unix::unlinkat(&inside, &name, AtFlags::empty())?;
            // A file with other names stays.
            if stat.st_nlink == 1 {
                *freed += disk(&stat);
            }
        } else if let (Some(empty), Some(around)) = (levels.pop(), levels.last()) {
            inside = open_around(&inside, around.id)?;
            unix::unlinkat(&inside, &empty.name, AtFlags::REMOVEDIR)?;
            *freed += empty.disk;
        }
    }
    Ok(())
}

fn open_to_empty(folder: &OwnedFd, name: &CStr, stat: &Stat) -> Result<OwnedFd, Errno> {
    let path = Path::new(OsStr::from_bytes(name.to_bytes()));
    if !Mode::from_raw_mode(stat.st_mode).contains(Mode::RWXU) {
        // Some caches make their folders read-only. This way it can't follow a
        // symlink; if it fails, so does the next step.
        let locked = open(folder, path, LOOK_UP, INSIDE)?;
        let locked = format!("/proc/self/fd/{}", locked.as_raw_fd());
        let _ = fs::set_permissions(locked, Permissions::from_mode(0o700));
    }
    open(folder, path, LIST, INSIDE)
}

/// Only if it is the folder we came from: someone can have moved the one inside elsewhere.
fn open_around(inside: &OwnedFd, id: FileId) -> Result<OwnedFd> {
    let around = unix::openat(inside, "..", LOOK_UP | OFlags::CLOEXEC, Mode::empty())?;
    match id_of(&unix::fstat(&around)?) == id {
        true => Ok(around),
        false => Err(TrashError::Changed),
    }
}

/// Renames, but never replaces anything.
fn rename_new(from: &OwnedFd, name: &OsStr, to: &OwnedFd, new: &OsStr) -> Result<(), Errno> {
    match unix::renameat_with(from, name, to, new, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL) => rename_new_old(from, name, to, new),
        result => result,
    }
}

/// For filesystems without NOREPLACE, such as ZFS before 2.2. A link never replaces
/// anything, and a folder only an empty one.
fn rename_new_old(from: &OwnedFd, name: &OsStr, to: &OwnedFd, new: &OsStr) -> Result<(), Errno> {
    if is_folder(&unix::statat(from, name, AtFlags::SYMLINK_NOFOLLOW)?) {
        return match unix::statat(to, new, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => unix::renameat(from, name, to, new),
            result => result.and(Err(Errno::EXIST)),
        };
    }
    unix::linkat(from, name, to, new, AtFlags::empty())?;
    unix::unlinkat(from, name, AtFlags::empty())
}

fn open(
    folder: impl AsFd,
    path: &Path,
    flags: OFlags,
    resolve: ResolveFlags,
) -> Result<OwnedFd, Errno> {
    let flags = flags | OFlags::CLOEXEC;
    unix::openat2(folder, path, flags, Mode::empty(), resolve)
}

fn list_folder(folder: &OwnedFd) -> Result<Vec<CString>, Errno> {
    let names = Dir::read_from(folder)?.map(|entry| Ok(entry?.file_name().to_owned()));
    let is_real = |name: &Result<CString, Errno>| {
        !matches!(name.as_ref().map(|name| name.to_bytes()), Ok(b"." | b".."))
    };
    names.filter(is_real).collect()
}

/// The user may have a symlink to the Trash or to a folder around it. What isn't there yet is
/// created in the folder where the symlink leads.
fn resolved(path: PathBuf) -> PathBuf {
    let real = path.ancestors().find_map(|around| {
        let missing = path.strip_prefix(around).ok()?;
        let around = around.canonicalize().ok()?;
        Some(around.components().chain(missing.components()).collect())
    });
    real.unwrap_or(path)
}

fn split(path: &Path) -> Result<(&Path, &OsStr)> {
    let is_plain = path.is_absolute() && !path.components().any(|c| c == Component::ParentDir);
    let parts = path.parent().zip(path.file_name());
    parts.filter(|_| is_plain).ok_or(TrashError::BadPath)
}

fn is_folder(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
}

fn id_of(stat: &Stat) -> FileId {
    (stat.st_dev, stat.st_ino)
}

fn disk(stat: &Stat) -> u64 {
    stat.st_blocks as u64 * BLOCK
}

fn errno(error: io::Error) -> Errno {
    Errno::from_io_error(&error).unwrap_or(Errno::IO)
}

impl From<Errno> for TrashError {
    fn from(error: Errno) -> Self {
        match error {
            Errno::LOOP => Self::Symlink,
            Errno::XDEV => Self::OtherDrive,
            Errno::EXIST => Self::Exists,
            Errno::NOENT => Self::Gone,
            Errno::ACCESS | Errno::PERM => Self::Denied,
            Errno::NOSYS => Self::OldKernel,
            _ => Self::Other(error),
        }
    }
}

impl From<&TrashError> for Failure {
    fn from(error: &TrashError) -> Self {
        let (error, next) = match error {
            TrashError::BadPath => ("Not a full path to a file or folder.", ""),
            TrashError::InTrash => ("It's in the Trash, or the Trash is in it.", ""),
            TrashError::Symlink => (
                "It is or goes through a symlink.",
                "Use the real path instead.",
            ),
            TrashError::OtherDrive => (
                "It's on another drive; purgd only moves to the Trash on your home drive.",
                "",
            ),
            TrashError::Exists => (
                "A file already exists there; rename it or move it first.",
                "",
            ),
            TrashError::NoParent => ("The folder it was in is gone.", "Create that first."),
            TrashError::NoOrigin => (
                "The Trash doesn't say where it was.",
                "Move it out yourself.",
            ),
            TrashError::Changed => ("It's something else now.", "List the Trash again."),
            TrashError::ChangedSinceScan => ("It's something else now.", "Scan again."),
            TrashError::Gone => ("It no longer exists.", ""),
            TrashError::Denied => (
                "You may not change it.",
                "Check who owns it and its folder.",
            ),
            TrashError::OldKernel => ("purgd needs Linux 5.6 or newer to clean safely.", ""),
            TrashError::NoTrash(error) => {
                let error = format!("Your Trash can't be used: {error}.");
                return Self::new(error, "Check its permissions.");
            }
            TrashError::Other(error) => {
                return Self::new(format!("It can't be changed: {error}."), "");
            }
            TrashError::Log(error) => {
                let next = error.to_string();
                return Self::new("Not done, as it can't be logged.", next);
            }
        };
        Self::new(error, next)
    }
}

impl From<TrashError> for Failure {
    fn from(error: TrashError) -> Self {
        Self::from(&error)
    }
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl std::error::Error for TrashError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Few computers with ZFS run the tests, so this is called directly.
    #[test]
    fn the_old_way_to_rename_replaces_nothing_either() {
        let fixture = purgd_fixtures::Fixture::new()
            .dir("a/folder")
            .dir("b/folder");
        let [a, b] = ["a", "b"].map(|name| fixture.root().join(name));
        for path in [a.join("file"), b.join("file"), a.join("new")] {
            fs::write(&path, path.as_os_str().as_bytes()).unwrap();
        }
        let [from, to] = [&a, &b].map(|path| open(CWD, path, LOOK_UP, NO_SYMLINKS).unwrap());
        let rename =
            |name: &str, new: &str| rename_new_old(&from, OsStr::new(name), &to, OsStr::new(new));
        for (name, new) in [("file", "file"), ("folder", "folder"), ("folder", "file")] {
            assert_eq!(rename(name, new), Err(Errno::EXIST), "{name}");
        }
        let text = fs::read(b.join("file")).unwrap();
        assert_eq!(text, b.join("file").as_os_str().as_bytes());
        rename("new", "new").unwrap();
        rename("folder", "other").unwrap();
        assert!(b.join("new").is_file() && b.join("other").is_dir());
        assert!(!a.join("new").exists() && !a.join("folder").exists());
    }

    #[test]
    fn a_folder_moved_elsewhere_is_not_a_way_out() {
        let fixture = purgd_fixtures::Fixture::new()
            .dir("item/inside")
            .dir("elsewhere");
        let path = |name: &str| fixture.root().join(name);
        let open = |name: &str| open(CWD, &path(name), LOOK_UP, NO_SYMLINKS).unwrap();
        let (item, inside) = (open("item"), open("item/inside"));
        let id = id_of(&unix::fstat(&item).unwrap());
        assert!(open_around(&inside, id).is_ok());
        fs::rename(path("item/inside"), path("elsewhere/inside")).unwrap();
        assert!(matches!(open_around(&inside, id), Err(TrashError::Changed)));
    }
}
