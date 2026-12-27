//! What is on the disk? Walks folders in parallel and adds up their sizes.
//!
//! Only metadata is read. Files are never opened and symlinks never followed.

mod sensitive;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;

use sensitive::is_sensitive;
pub use sensitive::user_homes;

/// Files that take up at least this much are listed.
pub const LARGE_FILE: u64 = 100_000_000;

const PROJECT_MARKERS: [&str; 7] = [
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
];

/// What to walk.
pub struct Walk<'a> {
    pub roots: &'a [PathBuf],
    /// Mount points not to enter although they are on the same device, such as
    /// bind mounts. Those on another device are found during the walk.
    pub boundaries: &'a [PathBuf],
    /// Home folders. Sensitive folders inside them are only sized.
    pub homes: &'a [PathBuf],
    /// Set this to stop early.
    pub stop: &'a AtomicBool,
    /// Called now and then, from any thread.
    pub progress: &'a (dyn Fn(Totals) + Sync),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Space taken up on the disk.
    pub disk: u64,
    /// The size that files report.
    pub apparent: u64,
    /// Everything that is not a folder. A file with several names counts once.
    pub files: u64,
    /// When anything was last modified, in seconds since 1970.
    pub newest: i64,
}

#[derive(Debug)]
pub struct Folder {
    /// The whole path for a root, otherwise the last part.
    name: Box<OsStr>,
    pub parent: Option<u32>,
    /// Of everything inside, and the folder itself.
    pub totals: Totals,
    pub sensitive: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LargeFile {
    pub path: PathBuf,
    pub disk: u64,
    pub modified: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Project {
    /// Index in [`Scan::folders`].
    pub folder: u32,
    pub markers: Vec<&'static str>,
}

#[derive(Debug, Default)]
pub struct Scan {
    /// Every folder, parents before what is inside them. Nothing inside a
    /// sensitive folder is listed, here or below.
    pub folders: Vec<Folder>,
    pub large_files: Vec<LargeFile>,
    pub projects: Vec<Project>,
    /// Mount points that were not entered.
    pub boundaries: Vec<PathBuf>,
    /// Folders that could not be read, or only in part.
    pub unreadable: Vec<PathBuf>,
    /// The same inside sensitive folders, where paths are not listed.
    pub unreadable_sensitive: usize,
    /// The walk was stopped early, so sizes are too low.
    pub stopped: bool,
}

/// A folder waiting to be read.
struct Job {
    path: PathBuf,
    /// Device and inode, to notice if another folder takes its place.
    id: (u64, u64),
    /// The folder that sizes are added to.
    folder: u32,
    sensitive: bool,
}

#[derive(Default)]
struct State {
    scan: Scan,
    /// Last in, first out, which keeps it short.
    queue: Vec<Job>,
    busy: usize,
    totals: Totals,
    done: usize,
}

struct Walker<'a> {
    walk: &'a Walk<'a>,
    boundaries: HashSet<&'a Path>,
    /// As given and with symlinks resolved: the walk meets a folder at its real path.
    homes: Vec<PathBuf>,
    /// Files with several names that were counted.
    counted: Mutex<HashSet<(u64, u64)>>,
    state: Mutex<State>,
    changed: Condvar,
}

/// What reading one folder gave.
#[derive(Default)]
struct Found {
    totals: Totals,
    folders: Vec<(Job, Totals)>,
    large_files: Vec<LargeFile>,
    markers: Vec<&'static str>,
    boundaries: Vec<PathBuf>,
    unreadable: bool,
}

impl Scan {
    pub fn path(&self, folder: u32) -> PathBuf {
        let folder = &self.folders[folder as usize];
        match folder.parent {
            Some(parent) => self.path(parent).join(&*folder.name),
            None => PathBuf::from(&folder.name),
        }
    }

    /// Adds every folder's totals to its parent's. Going backwards, a folder is
    /// complete before it is added.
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
            disk: meta.blocks() * 512,
            apparent: meta.len(),
            files: u64::from(!meta.is_dir()),
            newest: meta.mtime(),
        }
    }

    fn add(&mut self, other: Self) {
        self.disk += other.disk;
        self.apparent += other.apparent;
        self.files += other.files;
        self.newest = self.newest.max(other.newest);
    }
}

impl Walk<'_> {
    pub fn run(&self) -> Scan {
        let walker = Walker::new(self);
        walker.add_roots();
        thread::scope(|scope| {
            for _ in 0..thread::available_parallelism().map_or(1, usize::from) {
                scope.spawn(|| walker.work());
            }
        });
        let mut scan = walker.state.into_inner().unwrap().scan;
        scan.stopped = self.stop.load(Ordering::Relaxed);
        scan.add_up();
        scan
    }
}

impl<'a> Walker<'a> {
    fn new(walk: &'a Walk) -> Self {
        // A root inside another root is walked on its own.
        let boundaries = walk.roots.iter().chain(walk.boundaries);
        let resolved = walk.homes.iter().map(|home| home.canonicalize());
        Self {
            walk,
            boundaries: boundaries.map(PathBuf::as_path).collect(),
            homes: walk
                .homes
                .iter()
                .cloned()
                .chain(resolved.flatten())
                .collect(),
            counted: Mutex::default(),
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn add_roots(&self) {
        let mut state = self.state.lock().unwrap();
        for root in self.walk.roots {
            match fs::symlink_metadata(root) {
                Ok(meta) if meta.is_dir() => {
                    let sensitive = root.ancestors().any(|path| is_sensitive(path, &self.homes));
                    let job = Job {
                        path: root.clone(),
                        id: (meta.dev(), meta.ino()),
                        folder: 0,
                        sensitive,
                    };
                    state.add_folder(job, Totals::of(&meta), None);
                }
                _ => state.scan.unreadable.push(root.clone()),
            }
        }
    }

    /// Reads folders until none are left and nobody can add more.
    fn work(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            if self.walk.stop.load(Ordering::Relaxed) {
                state.queue.clear();
            }
            if let Some(job) = state.queue.pop() {
                state.busy += 1;
                drop(state);
                let found = self.read(&job);
                state = self.state.lock().unwrap();
                state.busy -= 1;
                state.merge(job, found);
                let progress = state.done.is_multiple_of(1000).then_some(state.totals);
                self.changed.notify_all();
                if let Some(totals) = progress {
                    drop(state);
                    (self.walk.progress)(totals);
                    state = self.state.lock().unwrap();
                }
            } else if state.busy == 0 {
                return;
            } else {
                state = self.changed.wait(state).unwrap();
            }
        }
    }

    fn read(&self, job: &Job) -> Found {
        let mut found = Found::default();
        found.unreadable = self.read_entries(job, &mut found).is_err();
        found
    }

    /// Reads what it can, then returns the first error.
    fn read_entries(&self, job: &Job, found: &mut Found) -> io::Result<()> {
        // A folder can be swapped for a symlink after it was found. So open it,
        // check that it is still the same one, and list what was opened.
        let folder = File::open(job.path.join("."))?;
        let meta = folder.metadata()?;
        if (meta.dev(), meta.ino()) != job.id {
            return Err(io::Error::other("replaced during the scan"));
        }
        let mut result = Ok(());
        for entry in fs::read_dir(format!("/proc/self/fd/{}", folder.as_raw_fd()))? {
            let entry = entry?;
            // Doesn't follow symlinks, and looks inside the opened folder.
            match entry.metadata() {
                Ok(meta) => self.read_entry(job, &entry.file_name(), &meta, found),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => result = Err(e),
            }
        }
        result
    }

    fn read_entry(&self, job: &Job, name: &OsStr, meta: &Metadata, found: &mut Found) {
        let id = (meta.dev(), meta.ino());
        let totals = Totals::of(meta);
        if !job.sensitive {
            let marker = PROJECT_MARKERS.iter().find(|marker| name == **marker);
            found.markers.extend(marker);
        }
        if meta.is_dir() {
            let path = job.path.join(name);
            if meta.dev() != job.id.0 || self.boundaries.contains(&*path) {
                found.boundaries.push(path);
                return;
            }
            let sensitive = job.sensitive || is_sensitive(&path, &self.homes);
            let folder = job.folder;
            let job = Job {
                path,
                id,
                folder,
                sensitive,
            };
            found.folders.push((job, totals));
        } else if meta.nlink() < 2 || self.counted.lock().unwrap().insert(id) {
            found.totals.add(totals);
            if totals.disk >= LARGE_FILE && !job.sensitive {
                found.large_files.push(LargeFile {
                    path: job.path.join(name),
                    disk: totals.disk,
                    modified: totals.newest,
                });
            }
        }
    }
}

impl State {
    fn merge(&mut self, job: Job, found: Found) {
        self.done += 1;
        self.add_totals(job.folder, found.totals);
        for (child, totals) in found.folders {
            if job.sensitive {
                self.add_totals(job.folder, totals);
                self.queue.push(child);
            } else {
                self.add_folder(child, totals, Some(job.folder));
            }
        }
        if job.sensitive {
            self.scan.unreadable_sensitive += usize::from(found.unreadable);
            return;
        }
        self.scan.large_files.extend(found.large_files);
        self.scan.boundaries.extend(found.boundaries);
        if !found.markers.is_empty() {
            self.scan.projects.push(Project {
                folder: job.folder,
                markers: found.markers,
            });
        }
        if found.unreadable {
            self.scan.unreadable.push(job.path);
        }
    }

    /// Lists a folder and queues it for reading.
    fn add_folder(&mut self, mut job: Job, totals: Totals, parent: Option<u32>) {
        job.folder = u32::try_from(self.scan.folders.len()).expect("fewer than 4 billion folders");
        let name = parent.and_then(|_| job.path.file_name());
        self.scan.folders.push(Folder {
            name: name.unwrap_or(job.path.as_os_str()).into(),
            parent,
            totals: Totals::default(),
            sensitive: job.sensitive,
        });
        self.add_totals(job.folder, totals);
        self.queue.push(job);
    }

    fn add_totals(&mut self, folder: u32, totals: Totals) {
        self.scan.folders[folder as usize].totals.add(totals);
        self.totals.add(totals);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use purgd_fixtures::Fixture;

    #[test]
    fn folder_swapped_for_a_symlink_is_not_followed() {
        let fixture = Fixture::new().dir("folder").symlink_outside("swapped");
        let meta = fs::metadata(fixture.root().join("folder")).unwrap();
        let walk = Walk {
            roots: &[],
            boundaries: &[],
            homes: &[],
            stop: &AtomicBool::new(false),
            progress: &|_| {},
        };
        // Found as `folder`, but by the time it is read a symlink is there.
        let job = Job {
            path: fixture.root().join("swapped"),
            id: (meta.dev(), meta.ino()),
            folder: 0,
            sensitive: false,
        };
        let found = Walker::new(&walk).read(&job);
        assert!(found.unreadable);
        assert_eq!(found.totals, Totals::default());
    }
}
