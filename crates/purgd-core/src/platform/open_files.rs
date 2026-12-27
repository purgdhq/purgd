use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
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
    /// The same files and folders by identity, plus those of programs that see
    /// other paths, as in a container.
    pub by_id: BTreeMap<FileId, BTreeSet<String>>,
    /// Deleted files that still take up space until the program closes them.
    pub deleted: Vec<DeletedFile>,
    /// Programs that were read in full.
    pub read: usize,
    /// Programs that could not be read in full, usually because they belong to
    /// another user. What they use is unknown.
    pub unreadable: usize,
    /// Programs that see other paths, as in a container, and use files that
    /// could not be identified. `by_id` has only part of what they use.
    pub other_namespace: usize,
}

/// Tells whether two paths lead to the same file, as `stat` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileId {
    pub device: u64,
    pub inode: u64,
}

impl From<&Metadata> for FileId {
    fn from(meta: &Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
        }
    }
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
            let namespace = match fs::read_link(dir.join("ns/mnt")) {
                Ok(namespace) => namespace,
                Err(e) if is_gone(&e) => continue,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            let same_paths = namespace == own_namespace;
            match reader.read_program(&dir, same_paths) {
                Ok(()) => read += 1,
                Err(e) if is_gone(&e) => {}
                Err(_) if same_paths => unreadable += 1,
                Err(_) => other_namespace += 1,
            }
        }
        Ok(Self {
            deleted: reader.deleted_files(),
            files: reader.files,
            working_folders: reader.working_folders,
            by_id: reader.by_id,
            read,
            unreadable,
            other_namespace,
        })
    }
}

struct Program<'a> {
    /// Its folder in `/proc`.
    dir: &'a Path,
    name: String,
    /// Whether its paths mean the same files here.
    same_paths: bool,
}

#[derive(Default)]
struct Reader {
    files: BTreeMap<PathBuf, BTreeSet<String>>,
    working_folders: BTreeMap<PathBuf, BTreeSet<String>>,
    by_id: BTreeMap<FileId, BTreeSet<String>>,
    /// Keyed by identity: one deleted file can be open many times.
    deleted: BTreeMap<FileId, DeletedFile>,
    /// Deleted files found in memory maps, keyed by path and inode. The device
    /// is left out because on btrfs a map shows a different one than `stat`.
    deleted_maps: BTreeMap<(PathBuf, u64), BTreeSet<String>>,
}

impl Reader {
    /// Records what it can, then returns the first error.
    fn read_program(&mut self, dir: &Path, same_paths: bool) -> io::Result<()> {
        let name = fs::read(dir.join("comm"))?;
        let program = Program {
            dir,
            name: String::from_utf8_lossy(name.trim_ascii_end()).into_owned(),
            same_paths,
        };
        [
            self.read_working_folder(&program),
            self.read_link(&dir.join("exe"), &program),
            self.read_open_files(&program),
            self.read_maps(&program),
        ]
        .into_iter()
        .find(|result| matches!(result, Err(e) if !is_gone(e)))
        .unwrap_or(Ok(()))
    }

    fn read_working_folder(&mut self, program: &Program) -> io::Result<()> {
        let link = program.dir.join("cwd");
        let folder = fs::read_link(&link)?;
        if program.same_paths {
            let programs = self.working_folders.entry(folder).or_default();
            programs.insert(program.name.clone());
        }
        self.add_id(&fs::metadata(link)?, program);
        Ok(())
    }

    fn read_open_files(&mut self, program: &Program) -> io::Result<()> {
        let mut result = Ok(());
        for fd in fs::read_dir(program.dir.join("fd"))? {
            match self.read_link(&fd?.path(), program) {
                Err(e) if !is_gone(&e) => result = Err(e),
                _ => {}
            }
        }
        result
    }

    /// Records the file behind `exe` or an `fd` link.
    fn read_link(&mut self, link: &Path, program: &Program) -> io::Result<()> {
        let target = fs::read_link(link)?;
        if !is_file_path(&target) {
            return Ok(());
        }
        if program.same_paths {
            self.add_file(target.clone(), &program.name);
        }
        // Follows the link on purpose: here it leads to the open file itself.
        self.add_open(&target, &fs::metadata(link)?, program);
        Ok(())
    }

    fn read_maps(&mut self, program: &Program) -> io::Result<()> {
        let maps = fs::read(program.dir.join("maps"))?;
        // A file is usually mapped in several pieces, one line each.
        let mapped: BTreeMap<_, _> = maps
            .split(|&b| b == b'\n')
            .filter_map(parse_map_line)
            .filter(|map| is_file_path(&map.path))
            .map(|map| ((map.path, map.inode), map.range))
            .collect();
        let mut result = Ok(());
        for ((target, inode), range) in mapped {
            if program.same_paths {
                self.add_file(target.clone(), &program.name);
            }
            match fs::metadata(program.dir.join("map_files").join(range)) {
                Ok(meta) => self.add_open(&target, &meta, program),
                // The path is enough here; only a deleted file has none.
                Err(_) if program.same_paths => {
                    if let Some(path) = deleted_path(&target) {
                        let programs = self.deleted_maps.entry((path, inode)).or_default();
                        programs.insert(program.name.clone());
                    }
                }
                Err(e) if is_gone(&e) => {}
                Err(e) => result = Err(e),
            }
        }
        result
    }

    fn add_open(&mut self, target: &Path, meta: &Metadata, program: &Program) {
        self.add_id(meta, program);
        if let Some(path) = deleted_path(target).filter(|_| program.same_paths) {
            self.deleted
                .entry(meta.into())
                .or_insert_with(|| DeletedFile {
                    path,
                    size: Some(meta.len()),
                    programs: BTreeSet::new(),
                })
                .programs
                .insert(program.name.clone());
        }
    }

    fn add_id(&mut self, meta: &Metadata, program: &Program) {
        let programs = self.by_id.entry(meta.into()).or_default();
        programs.insert(program.name.clone());
    }

    /// Deleted files are added too: a live file's name can really end in " (deleted)".
    fn add_file(&mut self, path: PathBuf, name: &str) {
        self.files.entry(path).or_default().insert(name.to_owned());
    }

    /// Joins deleted files that are open with those that are only mapped.
    fn deleted_files(&mut self) -> Vec<DeletedFile> {
        let mut mapped = std::mem::take(&mut self.deleted_maps);
        let mut files = Vec::new();
        for (id, mut file) in std::mem::take(&mut self.deleted) {
            if let Some(programs) = mapped.remove(&(file.path.clone(), id.inode)) {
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

struct MapLine {
    path: PathBuf,
    inode: u64,
    /// The name of this piece in `/proc/PID/map_files`.
    range: String,
}

/// Parses `start-end perms offset device inode   path`.
fn parse_map_line(line: &[u8]) -> Option<MapLine> {
    let mut fields = line.splitn(6, |&b| b == b' ');
    let (start, end) = str::from_utf8(fields.next()?).ok()?.split_once('-')?;
    // `maps` pads short addresses with zeros, `map_files` doesn't.
    let address = |text| u64::from_str_radix(text, 16).ok();
    let range = format!("{:x}-{:x}", address(start)?, address(end)?);
    let inode = str::from_utf8(fields.nth(3)?).ok()?.parse().ok()?;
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
    Some(MapLine {
        path: OsString::from_vec(unescaped).into(),
        inode,
        range,
    })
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
