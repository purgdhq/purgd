//! What is on the disk? Walks folders in parallel and adds up their sizes.
//!
//! Only metadata is read. Files are never opened and symlinks never followed.

mod sensitive;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::num::NonZeroU32;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;
use std::{iter, mem, thread};

use crate::platform::{FileId, Home, Mount, id_of, other_places};
use sensitive::Sensitive;
pub use sensitive::user_homes;

/// Files that take up at least this much are listed.
pub const LARGE_FILE: u64 = 100_000_000;

/// A folder with one of these is a project, or a Python environment.
const PROJECT_MARKERS: &str =
    ".git Cargo.toml package.json pyproject.toml go.mod pom.xml build.gradle pyvenv.cfg";

/// What to walk.
pub struct Walk<'a> {
    pub roots: &'a [PathBuf],
    /// All mounts. A mount point is only entered if it is one of the roots.
    pub mounts: &'a [Mount],
    /// Home folders. Sensitive folders inside them are only sized.
    pub homes: &'a [Home],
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
    /// Index in [`Scan::folders`] of the folder that it is in.
    pub folder: u32,
    pub id: FileId,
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
    /// In seconds since 1970, like `finished`.
    pub started: i64,
    pub finished: i64,
    /// Every folder, parents before what is inside them. Nothing inside a
    /// sensitive folder is listed, here or below.
    pub folders: Vec<Folder>,
    /// By folder. A file with several names is listed once, in the folder where it
    /// counts.
    pub large_files: Vec<LargeFile>,
    pub projects: Vec<Project>,
    /// Mount points that were not entered, and other places with the same files as
    /// a root.
    pub boundaries: Vec<PathBuf>,
    /// Btrfs subvolumes that are not mounted. Not entered either, so their files
    /// are not in any size here.
    pub subvolumes: Vec<PathBuf>,
    /// Folders that could not be read, or only in part.
    pub unreadable: Vec<PathBuf>,
    /// The same inside sensitive folders, where paths are not listed.
    pub unreadable_sensitive: usize,
    /// Folders where something could not be read, so that the size is too low. For a
    /// sensitive folder this is about everything inside.
    pub incomplete: HashSet<u32>,
    /// Files with several names, by device and inode. Their space is only free again
    /// once all names are gone. Some systems have millions, so little is kept.
    pub(crate) links: HashMap<u64, HashMap<u64, Link>>,
    pub(crate) names: Vec<Name>,
    /// The walk was stopped early, so sizes are too low.
    pub stopped: bool,
}

/// A folder waiting to be read.
struct Job {
    path: PathBuf,
    /// Device and inode, to notice if another folder takes its place.
    id: FileId,
    /// Its own, without what is inside.
    totals: Totals,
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

#[derive(Debug)]
pub(crate) struct Link {
    pub disk: u64,
    /// Names that were not found.
    pub missing: u32,
    /// Index in [`Scan::names`] of the name that counts.
    first: u32,
}

#[derive(Debug)]
pub(crate) struct Name {
    folder: u32,
    /// The file's next name.
    next: Option<NonZeroU32>,
}

struct Walker<'a> {
    walk: &'a Walk<'a>,
    boundaries: HashSet<PathBuf>,
    sensitive: Sensitive,
    state: Mutex<State>,
    changed: Condvar,
}

/// What reading one folder gave.
#[derive(Default)]
struct Found {
    totals: Totals,
    folders: Vec<Job>,
    /// With the number of names.
    links: Vec<(FileId, Totals, u64)>,
    large_files: Vec<LargeFile>,
    markers: Vec<&'static str>,
    boundaries: Vec<PathBuf>,
    subvolumes: Vec<PathBuf>,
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

    pub(crate) fn links(&self) -> impl Iterator<Item = (FileId, &Link)> {
        let links = self.links.iter();
        links
            .flat_map(|(device, links)| links.iter().map(|(inode, link)| ((*device, *inode), link)))
    }

    /// The folder of each name that a file has. It counts in the first.
    pub(crate) fn folders_of(&self, link: &Link) -> impl Iterator<Item = u32> {
        let name = |i: u32| &self.names[i as usize];
        let next = move |last: &&Name| last.next.map(|next| name(next.get()));
        iter::successors(Some(name(link.first)), next).map(|name| name.folder)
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

    /// Keeps `newest`. A file can grow between being added and removed.
    fn remove(&mut self, other: Self) {
        self.disk = self.disk.saturating_sub(other.disk);
        self.apparent = self.apparent.saturating_sub(other.apparent);
        self.files = self.files.saturating_sub(other.files);
    }
}

impl Walk<'_> {
    pub fn run(&self) -> Scan {
        let started = now();
        let walker = Walker::new(self);
        walker.add_roots();
        thread::scope(|scope| {
            for _ in 0..thread::available_parallelism().map_or(1, usize::from) {
                scope.spawn(|| walker.work());
            }
        });
        let mut state = walker.state.into_inner().unwrap();
        state.scan.stopped = self.stop.load(Ordering::Relaxed);
        let mut seen = HashSet::new();
        let place = |file: &LargeFile| (file.path.parent().map(PathBuf::from), file.path.clone());
        state.scan.large_files.sort_by_cached_key(place);
        let mut files = mem::take(&mut state.scan.large_files);
        // The name that counts can be in a sensitive folder, and then it is not listed.
        let counts = |file: &LargeFile| {
            let link = state.scan.links.get(&file.id.0);
            let first = link.and_then(|links| state.scan.folders_of(links.get(&file.id.1)?).next());
            first.is_none_or(|folder| folder == file.folder)
        };
        files.retain(|file| counts(file) && seen.insert(file.id));
        state.scan.large_files = files;
        state.scan.add_up();
        (state.scan.started, state.scan.finished) = (started, now());
        state.scan
    }
}

pub(crate) fn now() -> i64 {
    let time = SystemTime::UNIX_EPOCH.elapsed();
    time.map_or(0, |time| time.as_secs() as i64)
}

impl<'a> Walker<'a> {
    fn new(walk: &'a Walk) -> Self {
        let mounted = walk.mounts.iter().map(|mount| &mount.mount_point);
        let mut boundaries = HashSet::from_iter(other_places(walk.mounts, walk.roots));
        // A root inside another root is walked on its own.
        boundaries.extend(walk.roots.iter().chain(mounted).cloned());
        Self {
            walk,
            boundaries,
            sensitive: Sensitive::new(walk.homes, walk.mounts),
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn add_roots(&self) {
        let is_sensitive =
            |path| fs::metadata(path).is_ok_and(|m| self.sensitive.folders.contains(&id_of(&m)));
        let mut state = self.state.lock().unwrap();
        for root in self.walk.roots {
            match fs::symlink_metadata(root) {
                Ok(meta) if meta.is_dir() => {
                    let sensitive = root.ancestors().any(is_sensitive);
                    let job = Job::new(root.clone(), &meta, sensitive);
                    state.add_folder(job, None);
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
                let mut found = Found::default();
                found.unreadable = self.read_folder(&job, &mut found).is_err();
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

    /// Reads what it can, then returns the first error.
    fn read_folder(&self, job: &Job, found: &mut Found) -> io::Result<()> {
        // A folder can be swapped for a symlink after it was found. So open it,
        // check that it is still the same one, and list what was opened.
        let folder = File::open(job.path.join("."))?;
        if id_of(&folder.metadata()?) != job.id {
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
        let (id, totals) = (id_of(meta), Totals::of(meta));
        if !job.sensitive {
            let mut markers = PROJECT_MARKERS.split(' ');
            found.markers.extend(markers.find(|marker| name == *marker));
        }
        if meta.is_dir() {
            let path = job.path.join(name);
            if self.boundaries.contains(&path) {
                found.boundaries.push(path);
            } else if meta.dev() != job.id.0 {
                found.subvolumes.push(path);
            } else {
                let sensitive = job.sensitive || self.sensitive.matches(&path, id, job.id);
                found.folders.push(Job::new(path, meta, sensitive));
            }
            return;
        }
        if totals.disk >= LARGE_FILE && !job.sensitive {
            found.large_files.push(LargeFile {
                path: job.path.join(name),
                folder: job.folder,
                id,
                disk: totals.disk,
                modified: totals.newest,
            });
        }
        if meta.nlink() > 1 {
            found.links.push((id, totals, meta.nlink()));
        } else {
            found.totals.add(totals);
        }
    }
}

impl Job {
    fn new(path: PathBuf, meta: &Metadata, sensitive: bool) -> Self {
        Self {
            path,
            id: id_of(meta),
            totals: Totals::of(meta),
            folder: 0,
            sensitive,
        }
    }
}

impl State {
    fn merge(&mut self, job: Job, found: Found) {
        self.done += 1;
        self.add_totals(job.folder, found.totals);
        for mut child in found.folders {
            if job.sensitive {
                self.add_totals(job.folder, child.totals);
                child.folder = job.folder;
                self.queue.push(child);
            } else {
                self.add_folder(child, Some(job.folder));
            }
        }
        for (id, totals, names) in found.links {
            self.add_link(id, job.folder, totals, names);
        }
        if found.unreadable {
            self.scan.incomplete.insert(job.folder);
        }
        if job.sensitive {
            self.scan.unreadable_sensitive += usize::from(found.unreadable);
            return;
        }
        self.scan.large_files.extend(found.large_files);
        self.scan.boundaries.extend(found.boundaries);
        self.scan.subvolumes.extend(found.subvolumes);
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
    fn add_folder(&mut self, mut job: Job, parent: Option<u32>) {
        job.folder = u32::try_from(self.scan.folders.len()).expect("fewer than 4 billion folders");
        let name = parent.and_then(|_| job.path.file_name());
        self.scan.folders.push(Folder {
            name: name.unwrap_or(job.path.as_os_str()).into(),
            id: job.id,
            parent,
            totals: Totals::default(),
            sensitive: job.sensitive,
        });
        self.add_totals(job.folder, job.totals);
        self.queue.push(job);
    }

    /// A file with several names counts once, in the folder with the smallest path,
    /// so that every run gives the same sizes. If a smaller one turns up, it moves.
    fn add_link(&mut self, (device, inode): FileId, folder: u32, totals: Totals, names: u64) {
        let scan = &mut self.scan;
        let newest = &mut scan.folders[folder as usize].totals.newest;
        *newest = totals.newest.max(*newest);
        let new = u32::try_from(scan.names.len()).expect("fewer than 4 billion names");
        let links = scan.links.entry(device).or_default();
        let Some(link) = links.get_mut(&inode) else {
            let missing = u32::try_from(names - 1).unwrap_or(u32::MAX);
            let link = Link {
                disk: totals.disk,
                missing,
                first: new,
            };
            links.insert(inode, link);
            scan.names.push(Name { folder, next: None });
            self.add_totals(folder, totals);
            return;
        };
        link.missing = link.missing.saturating_sub(1);
        let first = link.first as usize;
        let mut other = folder;
        let holder = scan.names[first].folder;
        if folder != holder && scan.path(folder) < scan.path(holder) {
            scan.folders[folder as usize].totals.add(totals);
            scan.folders[holder as usize].totals.remove(totals);
            other = mem::replace(&mut scan.names[first].folder, folder);
        }
        let next = mem::replace(&mut scan.names[first].next, NonZeroU32::new(new));
        scan.names.push(Name {
            folder: other,
            next,
        });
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
            mounts: &[],
            homes: &[],
            stop: &AtomicBool::new(false),
            progress: &|_| {},
        };
        // Found as `folder`, but by the time it is read a symlink is there.
        let job = Job::new(fixture.root().join("swapped"), &meta, false);
        let mut found = Found::default();
        let result = Walker::new(&walk).read_folder(&job, &mut found);
        assert!(result.is_err());
        assert_eq!(found.totals, Totals::default());
    }

    #[test]
    fn profile_created_after_the_start_is_sensitive() {
        let fixture = Fixture::new()
            .dir("home/snap")
            .dir("disk/settings")
            .symlink("home/.config", "../disk/settings")
            .symlink("home/moved", "../disk");
        let root = fixture.root();
        let data = root.join("home/moved/data");
        let home = Home::with_variables(root.join("home"), |name| {
            (name == "XDG_DATA_HOME").then(|| data.clone().into())
        });
        let walk = Walk {
            roots: std::slice::from_ref(&root),
            mounts: &[],
            homes: &[home],
            stop: &AtomicBool::new(false),
            progress: &|_| {},
        };
        let walker = Walker::new(&walk);
        let created = [
            "disk/data/keyrings",
            "disk/settings/chromium",
            "disk/settings/mozilla",
            "home/.local/share/keyrings",
            "home/.ssh",
            "home/.var/app/x/config/mozilla",
            "home/.var/app/x/data/zen",
            "home/snap/x/3/.config/opera",
            "home/snap/x/common/chromium",
        ];
        let ordinary = ["home/.cache/chromium", "home/mozilla", "home/a/.ssh"];
        for folder in created.iter().chain(&ordinary) {
            fs::create_dir_all(root.join(folder).join("inside")).unwrap();
        }
        walker.add_roots();
        walker.work();

        let scan = walker.state.into_inner().unwrap().scan;
        let folders = (0..).zip(&scan.folders);
        let sensitive = folders.filter(|(_, folder)| folder.sensitive);
        let mut sensitive: Vec<_> = sensitive.map(|(i, _)| scan.path(i)).collect();
        sensitive.sort();
        assert_eq!(sensitive, created.map(|path| root.join(path)));
    }
}
