use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::PlatformError;

/// Files and working folders in use by running programs, with program names.
///
/// This covers open file descriptors and working folders only: a program's own
/// executable and memory-mapped libraries are not listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenFiles {
    pub files: BTreeMap<PathBuf, BTreeSet<String>>,
    pub working_folders: BTreeMap<PathBuf, BTreeSet<String>>,
    /// Deleted files that still take up space until the program closes them.
    pub deleted: Vec<DeletedFile>,
    /// Programs that were read in full.
    pub read: usize,
    /// Programs that could not be read in full, usually because they belong to
    /// another user. Files they have open may be missing here.
    pub unreadable: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedFile {
    /// Where the file was before it was deleted.
    pub path: PathBuf,
    pub size: u64,
    pub programs: BTreeSet<String>,
}

impl OpenFiles {
    pub fn current() -> Result<Self, PlatformError> {
        Self::read(Path::new("/proc"))
    }

    /// Reads a folder laid out like `/proc`.
    pub fn read(proc: &Path) -> Result<Self, PlatformError> {
        let mut found = Self::default();
        // Keyed by device and inode: one deleted file can be open many times.
        let mut deleted = BTreeMap::new();
        let list_error = |e| PlatformError::read(proc, e);

        for entry in fs::read_dir(proc).map_err(list_error)? {
            let entry = entry.map_err(list_error)?;
            if !entry.file_name().as_bytes().iter().all(u8::is_ascii_digit) {
                continue;
            }
            match found.read_program(&entry.path(), &mut deleted) {
                Ok(()) => found.read += 1,
                Err(e) if is_gone(&e) => {}
                Err(_) => found.unreadable += 1,
            }
        }
        found.deleted = deleted.into_values().collect();
        Ok(found)
    }

    /// Records what it can before returning an error.
    fn read_program(
        &mut self,
        dir: &Path,
        deleted: &mut BTreeMap<(u64, u64), DeletedFile>,
    ) -> io::Result<()> {
        let name = fs::read(dir.join("comm"))?;
        let name = String::from_utf8_lossy(name.trim_ascii_end()).into_owned();

        let folder = fs::read_link(dir.join("cwd"));
        if let Ok(folder) = &folder {
            let users = self.working_folders.entry(folder.clone()).or_default();
            users.insert(name.clone());
        }

        let mut problem = None;
        for fd in fs::read_dir(dir.join("fd"))? {
            let fd = fd?.path();
            match fs::read_link(&fd) {
                Ok(target) => self.record(&fd, target, &name, deleted),
                Err(e) if is_gone(&e) => {}
                Err(e) => problem = Some(e),
            }
        }
        match folder {
            Err(e) if !is_gone(&e) => Err(e),
            _ => problem.map_or(Ok(()), Err),
        }
    }

    fn record(
        &mut self,
        fd: &Path,
        target: PathBuf,
        name: &str,
        deleted: &mut BTreeMap<(u64, u64), DeletedFile>,
    ) {
        // Sockets and pipes look like `socket:[123]`; memfds live in memory.
        if !target.is_absolute() || target.as_os_str().as_bytes().starts_with(b"/memfd:") {
            return;
        }
        if let Some(path) = target.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            // Follows the link on purpose: for an fd, that is the open file itself.
            if let Ok(meta) = fs::metadata(fd) {
                deleted
                    .entry((meta.dev(), meta.ino()))
                    .or_insert_with(|| DeletedFile {
                        path: OsStr::from_bytes(path).into(),
                        size: meta.len(),
                        programs: BTreeSet::new(),
                    })
                    .programs
                    .insert(name.to_owned());
            }
        }
        // Kept for deleted files too: a live file's name can really end in " (deleted)".
        self.files
            .entry(target)
            .or_default()
            .insert(name.to_owned());
    }
}

/// The program ended, or closed the file, while we were looking.
fn is_gone(error: &io::Error) -> bool {
    const ESRCH: i32 = 3;
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(ESRCH)
}
