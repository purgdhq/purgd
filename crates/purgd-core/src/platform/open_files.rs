use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::PlatformError;

/// Files and working folders in use by running programs, with program names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenFiles {
    /// Open files, executables, and mapped files such as libraries.
    pub files: BTreeMap<PathBuf, BTreeSet<String>>,
    pub working_folders: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Deleted files that still take up space until the program closes them.
    pub deleted: Vec<DeletedFile>,
    /// Programs that were read in full.
    pub read: usize,
    /// Programs that could not be read in full, usually because they belong to
    /// another user. What they use is unknown.
    pub unreadable: usize,
    /// Programs that see different mounts, as in a container. Their paths may
    /// mean other files here, so what they use is unknown.
    pub other_namespace: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedFile {
    /// Where the file was before it was deleted.
    pub path: PathBuf,
    /// `None` if the file is only mapped: the kernel shows its size to root only.
    pub size: Option<u64>,
    pub programs: BTreeSet<String>,
}

impl OpenFiles {
    pub fn current() -> Result<Self, PlatformError> {
        Self::read(Path::new("/proc"))
    }

    /// Reads a folder laid out like `/proc`.
    pub fn read(proc: &Path) -> Result<Self, PlatformError> {
        let own = proc.join("self/ns/mnt");
        let own_namespace = fs::read_link(&own).map_err(|e| PlatformError::read(&own, e))?;
        let mut reader = Reader::default();
        let (mut read, mut unreadable, mut other_namespace) = (0, 0, 0);
        let list_error = |e| PlatformError::read(proc, e);

        for entry in fs::read_dir(proc).map_err(list_error)? {
            let entry = entry.map_err(list_error)?;
            if !entry.file_name().as_bytes().iter().all(u8::is_ascii_digit) {
                continue;
            }
            let dir = entry.path();
            let result = fs::read_link(dir.join("ns/mnt")).and_then(|namespace| {
                if namespace == own_namespace {
                    reader.read_program(&dir)?;
                    read += 1;
                } else {
                    other_namespace += 1;
                }
                Ok(())
            });
            if result.is_err_and(|e| !is_gone(&e)) {
                unreadable += 1;
            }
        }
        Ok(Self {
            deleted: reader.deleted_files(),
            files: reader.files,
            working_folders: reader.working_folders,
            read,
            unreadable,
            other_namespace,
        })
    }
}

#[derive(Default)]
struct Reader {
    files: BTreeMap<PathBuf, BTreeSet<String>>,
    working_folders: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Keyed by device and inode: one deleted file can be open many times.
    deleted: BTreeMap<(u64, u64), DeletedFile>,
    /// Deleted files found in memory maps, keyed by path and inode. The device
    /// is left out because on btrfs a map shows a different one than `stat`.
    deleted_maps: BTreeMap<(PathBuf, u64), BTreeSet<String>>,
}

impl Reader {
    /// Records what it can, then returns the first error.
    fn read_program(&mut self, dir: &Path) -> io::Result<()> {
        let name = fs::read(dir.join("comm"))?;
        let name = String::from_utf8_lossy(name.trim_ascii_end()).into_owned();
        [
            self.read_working_folder(dir, &name),
            self.read_link(&dir.join("exe"), &name),
            self.read_open_files(dir, &name),
            self.read_maps(dir, &name),
        ]
        .into_iter()
        .find(|result| matches!(result, Err(e) if !is_gone(e)))
        .unwrap_or(Ok(()))
    }

    fn read_working_folder(&mut self, dir: &Path, name: &str) -> io::Result<()> {
        let folder = fs::read_link(dir.join("cwd"))?;
        let programs = self.working_folders.entry(folder).or_default();
        programs.insert(name.to_owned());
        Ok(())
    }

    fn read_open_files(&mut self, dir: &Path, name: &str) -> io::Result<()> {
        let mut result = Ok(());
        for fd in fs::read_dir(dir.join("fd"))? {
            match self.read_link(&fd?.path(), name) {
                Err(e) if !is_gone(&e) => result = Err(e),
                _ => {}
            }
        }
        result
    }

    /// Records the file behind `exe` or an `fd` link.
    fn read_link(&mut self, link: &Path, name: &str) -> io::Result<()> {
        let target = fs::read_link(link)?;
        if !is_file_path(&target) {
            return Ok(());
        }
        if let Some(path) = deleted_path(&target) {
            // Follows the link on purpose: here it leads to the open file itself.
            let meta = fs::metadata(link)?;
            self.deleted
                .entry((meta.dev(), meta.ino()))
                .or_insert_with(|| DeletedFile {
                    path,
                    size: Some(meta.len()),
                    programs: BTreeSet::new(),
                })
                .programs
                .insert(name.to_owned());
        }
        self.add_file(target, name);
        Ok(())
    }

    fn read_maps(&mut self, dir: &Path, name: &str) -> io::Result<()> {
        let maps = fs::read(dir.join("maps"))?;
        // A file is usually mapped in several pieces, one line each.
        let mapped: BTreeSet<_> = maps
            .split(|&b| b == b'\n')
            .filter_map(parse_map_line)
            .filter(|(path, _)| is_file_path(path))
            .collect();
        for (target, inode) in mapped {
            if let Some(path) = deleted_path(&target) {
                let programs = self.deleted_maps.entry((path, inode)).or_default();
                programs.insert(name.to_owned());
            }
            self.add_file(target, name);
        }
        Ok(())
    }

    /// Deleted files are added too: a live file's name can really end in " (deleted)".
    fn add_file(&mut self, path: PathBuf, name: &str) {
        self.files.entry(path).or_default().insert(name.to_owned());
    }

    /// Joins deleted files that are open with those that are only mapped.
    fn deleted_files(&mut self) -> Vec<DeletedFile> {
        let mut mapped = std::mem::take(&mut self.deleted_maps);
        let mut files = Vec::new();
        for ((_, inode), mut file) in std::mem::take(&mut self.deleted) {
            if let Some(programs) = mapped.remove(&(file.path.clone(), inode)) {
                file.programs.extend(programs);
            }
            files.push(file);
        }
        files.extend(mapped.into_iter().map(|((path, _), programs)| DeletedFile {
            path,
            size: None,
            programs,
        }));
        files
    }
}

/// Path and inode from `start-end perms offset device inode   path`.
fn parse_map_line(line: &[u8]) -> Option<(PathBuf, u64)> {
    let mut fields = line.splitn(6, |&b| b == b' ');
    let inode = str::from_utf8(fields.nth(4)?).ok()?.parse().ok()?;
    let path = fields.next()?.trim_ascii_start();
    // Here the kernel escapes newlines and nothing else.
    let mut unescaped = Vec::with_capacity(path.len());
    let mut rest = path;
    while let [first, tail @ ..] = rest {
        if let Some(tail) = rest.strip_prefix(b"\\012") {
            unescaped.push(b'\n');
            rest = tail;
        } else {
            unescaped.push(*first);
            rest = tail;
        }
    }
    Some((OsString::from_vec(unescaped).into(), inode))
}

/// Tells files from sockets, pipes, `[heap]` and shared memory. The kernel names
/// shared memory like a deleted file, although it was never on a disk.
fn is_file_path(target: &Path) -> bool {
    let name = target.as_os_str().as_bytes();
    let is_shared_memory = name.ends_with(DELETED)
        && [
            b"/memfd:".as_slice(),
            b"/SYSV",
            b"/dev/zero ",
            b"/[aio] ",
            b"/i915 ",
            b"/drm mm object ",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix));
    target.is_absolute() && !is_shared_memory
}

const DELETED: &[u8] = b" (deleted)";

/// The original path, if the kernel says the file was deleted.
fn deleted_path(target: &Path) -> Option<PathBuf> {
    let path = target.as_os_str().as_bytes().strip_suffix(DELETED)?;
    Some(OsStr::from_bytes(path).into())
}

/// The program ended, or closed the file, while we were looking.
fn is_gone(error: &io::Error) -> bool {
    const ESRCH: i32 = 3;
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(ESRCH)
}
