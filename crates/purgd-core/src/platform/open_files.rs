use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::mounts::{mount_holding, unescape};
use super::{Mount, MountKind, PlatformError, parse_mounts, read_file};

/// Device and inode as `stat` reports them. Two paths to one file have the same.
pub type FileId = (u64, u64);

/// Files on network mounts are left out: looking at one on a dead server would hang.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenFiles {
    /// Program names by open file, mapped file and working folder.
    pub in_use: BTreeMap<FileId, BTreeSet<String>>,
    /// How much space the open files take that no folder has a name for any more.
    pub deleted: BTreeMap<FileId, u64>,
    pub read: usize,
    /// Usually because they belong to another user or run in a container.
    pub incomplete: usize,
    /// Those of them that belong to this user, by name. `systemd --user` always does.
    pub unchecked: BTreeSet<String>,
}

struct Program<'a> {
    dir: &'a Path,
    name: String,
    root: PathBuf,
    /// Empty if they are not known.
    mounts: &'a [Mount],
    /// A program can hold files opened before it moved to another namespace.
    own_mounts: &'a [Mount],
}

impl OpenFiles {
    pub fn current() -> Result<Self, PlatformError> {
        Self::read(Path::new("/proc"))
    }

    pub fn read(proc: &Path) -> Result<Self, PlatformError> {
        let error = |source| PlatformError::Read {
            path: proc.to_owned(),
            source,
        };
        let own_namespace = fs::read_link(proc.join("self/ns/mnt")).map_err(error)?;
        let own_mounts = parse_mounts(&read_file(&proc.join("self/mountinfo"))?)?;
        let user = fs::metadata(proc.join("self")).map_err(error)?.uid();
        // What purgd itself has open never stands in the way.
        let own = fs::read_link(proc.join("self")).unwrap_or_default();
        let mut found = Self::default();
        for entry in fs::read_dir(proc).map_err(error)? {
            let entry = entry.map_err(error)?;
            let name = entry.file_name();
            if name == own || !name.as_bytes().iter().all(u8::is_ascii_digit) {
                continue;
            }
            let dir = entry.path();
            let result = fs::read_link(dir.join("ns/mnt")).and_then(|namespace| {
                found.read_program(&dir, namespace == own_namespace, &own_mounts)
            });
            match result {
                Ok(()) => found.read += 1,
                Err(e) if is_gone(&e) || !dir.exists() => {}
                Err(_) => {
                    found.incomplete += 1;
                    if belongs_to(&dir, user) {
                        let name = fs::read(dir.join("comm")).unwrap_or_default();
                        let name = String::from_utf8_lossy(name.trim_ascii_end());
                        found.unchecked.insert(name.into_owned());
                    }
                }
            }
        }
        Ok(found)
    }

    /// Records what it can, then returns an error if that was not everything.
    fn read_program(&mut self, dir: &Path, same: bool, own_mounts: &[Mount]) -> io::Result<()> {
        let name = fs::read(dir.join("comm"))?;
        let their_mounts = if same { Vec::new() } else { mounts_of(dir) };
        let program = Program {
            dir,
            name: String::from_utf8_lossy(name.trim_ascii_end()).into_owned(),
            root: if same { "/".into() } else { dir.join("root") },
            mounts: if same { own_mounts } else { &their_mounts },
            own_mounts,
        };
        let maps = fs::read(dir.join("maps"))?;
        let lines = maps.split(|&b| b == b'\n').filter_map(parse_map_line);
        // A file is usually mapped in several pieces, one line each.
        let mapped: BTreeSet<_> = lines.filter(|(_, _, path)| is_file(path)).collect();

        let mut results = vec![self.read_working_folder(&program)];
        for file in &mapped {
            results.push(self.read_mapped(file, &program));
        }
        for fd in fs::read_dir(dir.join("fd"))? {
            results.push(self.read_fd(&fd?.file_name(), &program));
        }
        let mut errors = results.into_iter().filter_map(Result::err);
        errors.find(|e| !is_gone(e)).map_or(Ok(()), Err)
    }

    /// Looks the folder up by path. Following the `cwd` link could hang: after
    /// `umount -l` it still leads to the dead server, but its path doesn't.
    fn read_working_folder(&mut self, program: &Program) -> io::Result<()> {
        let folder = fs::read_link(program.dir.join("cwd"))?;
        match program.look_up(&folder) {
            Ok(Some(meta)) => self.add(id_of(&meta), program),
            Err(e) if deleted_path(&folder).is_none() => return Err(e),
            _ => {}
        }
        Ok(())
    }

    fn read_fd(&mut self, fd: &OsStr, program: &Program) -> io::Result<()> {
        let link = program.dir.join("fd").join(fd);
        let target = fs::read_link(&link)?;
        if !is_file(&target) {
            return Ok(());
        }
        let info = fs::read_to_string(program.dir.join("fdinfo").join(fd))?;
        let mut lines = info.lines().filter_map(|line| line.strip_prefix("mnt_id:"));
        let id = lines.next().and_then(|id| id.trim().parse().ok());
        if can_stat(program.any_mount(|mount| Some(mount.id) == id))? {
            // Follows the link on purpose: here it leads to the open file itself.
            let meta = fs::metadata(&link)?;
            if meta.is_file() && meta.nlink() == 0 {
                self.deleted.insert(id_of(&meta), on_disk(&meta));
            }
            self.add(id_of(&meta), program);
        }
        Ok(())
    }

    fn read_mapped(&mut self, file: &MappedFile, program: &Program) -> io::Result<()> {
        let (device, inode, path) = file;
        let mount = program.any_mount(|mount| mount.device == *device);
        if !can_stat(mount)? {
            return Ok(());
        }
        let mut id = (device_number(*device), *inode);
        // On these two, `maps` shows another device than `stat`.
        if mount.is_some_and(|m| matches!(&*m.fs_type, "btrfs" | "overlay")) {
            let meta = program.look_up(path)?.filter(|meta| meta.ino() == *inode);
            id = id_of(&meta.ok_or_else(|| io::Error::other("mapped file was replaced"))?);
        }
        self.add(id, program);
        Ok(())
    }

    fn add(&mut self, id: FileId, program: &Program) {
        let names = self.in_use.entry(id).or_default();
        names.insert(program.name.clone());
    }
}

impl Program<'_> {
    fn any_mount(&self, test: impl Fn(&Mount) -> bool) -> Option<&Mount> {
        let mut mounts = self.mounts.iter().chain(self.own_mounts);
        mounts.find(|mount| test(mount))
    }

    /// `None` on a network mount.
    fn look_up(&self, path: &Path) -> io::Result<Option<Metadata>> {
        if !can_stat(mount_holding(self.mounts, path))? {
            return Ok(None);
        }
        let inside = path.strip_prefix("/").unwrap_or(path);
        match fs::symlink_metadata(self.root.join(inside)) {
            Err(e) if is_gone(&e) => Err(io::Error::other("nothing at this path")),
            result => result.map(Some),
        }
    }
}

/// The owner of its folder can be root instead, for programs that hide their memory.
fn belongs_to(dir: &Path, user: u32) -> bool {
    let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
    let mut lines = status.lines().filter_map(|line| line.strip_prefix("Uid:"));
    let id = lines.next().and_then(|ids| ids.split_whitespace().next());
    id.is_some_and(|id| id.parse() == Ok(user))
}

/// None for a program in a `chroot`: its list starts at that folder, but paths in `/proc` don't.
fn mounts_of(dir: &Path) -> Vec<Mount> {
    let sees_all = fs::read_link(dir.join("root")).is_ok_and(|root| root == Path::new("/"));
    let text = fs::read(dir.join("mountinfo")).ok().filter(|_| sees_all);
    text.and_then(|text| parse_mounts(&text).ok())
        .unwrap_or_default()
}

/// An unknown mount is an error, as it could be a network mount.
fn can_stat(mount: Option<&Mount>) -> io::Result<bool> {
    let mount = mount.ok_or_else(|| io::Error::other("file on an unknown mount"))?;
    Ok(mount.kind != MountKind::Network)
}

/// Device, inode and path.
type MappedFile = ((u32, u32), u64, PathBuf);

/// Parses `start-end perms offset major:minor inode   path`.
fn parse_map_line(line: &[u8]) -> Option<MappedFile> {
    let mut fields = line.splitn(6, |&b| b == b' ').skip(3);
    let (major, minor) = str::from_utf8(fields.next()?).ok()?.split_once(':')?;
    let number = |text| u32::from_str_radix(text, 16).ok();
    let inode = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    let path = OsString::from_vec(unescape(fields.next()?.trim_ascii_start()));
    Some(((number(major)?, number(minor)?), inode, path.into()))
}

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

/// The kernel names shared memory like a deleted file, but it was never on a disk.
fn is_file(target: &Path) -> bool {
    const MEMORY: &str = "/memfd:|/dmabuf:|/SYSV|/dev/zero (|/[aio] (|/i915 (|/drm mm object (";
    let name = target.as_os_str().as_bytes();
    let mut memory = MEMORY.split('|').map(str::as_bytes);
    target.is_absolute() && !memory.any(|prefix| name.starts_with(prefix))
}

fn deleted_path(target: &Path) -> Option<PathBuf> {
    let path = target.as_os_str().as_bytes().strip_suffix(b" (deleted)")?;
    Some(OsStr::from_bytes(path).into())
}

/// The program ended, or closed the file, while we were looking.
fn is_gone(error: &io::Error) -> bool {
    const ESRCH: i32 = 3;
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(ESRCH)
}
