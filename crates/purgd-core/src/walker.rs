//! Only metadata is read. Files are never opened and symlinks never followed.

mod sensitive;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::num::NonZeroU32;
use std::ops::Bound;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;
use std::{iter, mem, thread};

use crate::catalog::{BUILT_IN, is_like};
use crate::platform::{FileId, Home, Mount, id_of, is_hidden, on_disk, other_places};
use sensitive::Sensitive;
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

struct Job {
    path: PathBuf,
    /// Device and inode, to notice if another folder takes its place.
    id: FileId,
    /// Its own, without what is inside.
    totals: Totals,
    /// The folder that sizes are added to.
    folder: u32,
    sensitive: bool,
    is_noted: bool,
    way: Way,
}

/// Where a path is, for a walk that only goes to some places.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// In a place that was asked for.
    Inside,
    /// On the way to one.
    Towards,
    Elsewhere,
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
    pub missing: u32,
    /// Index in [`Scan::names`] of the name that counts.
    first: u32,
}

#[derive(Debug)]
pub(crate) struct Name {
    folder: u32,
    next: Option<NonZeroU32>,
}

struct Walker<'a> {
    walk: &'a Walk<'a>,
    /// A folder with one of these is a project.
    markers: BTreeSet<&'static str>,
    /// Mount points, and other places with the same files as a root. They are not entered.
    boundaries: HashSet<PathBuf>,
    sensitive: Sensitive,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct Found {
    totals: Totals,
    folders: Vec<Job>,
    /// With the number of names.
    links: Vec<(FileId, Totals, u64)>,
    large_files: Vec<LargeFile>,
    open: Vec<FileId>,
    noted: Vec<(u64, OsString)>,
    has_program: bool,
    markers: Vec<&'static str>,
    subvolumes: Vec<PathBuf>,
    unreadable: bool,
    refused: bool,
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
        for entry in fs::read_dir(&path).into_iter().flatten().flatten() {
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
        let noted = &mut state.scan.noted.files;
        noted.sort_unstable_by_key(|file| Reverse(file.length));
        state.scan.add_up();
        state.scan.started = started;
        state.scan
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

impl<'a> Walker<'a> {
    fn new(walk: &'a Walk) -> Self {
        let mounted = walk.mounts.iter().map(|mount| &mount.mount_point);
        let mut boundaries = HashSet::from_iter(other_places(walk.mounts, walk.roots));
        // A root inside another root is walked on its own.
        boundaries.extend(walk.roots.iter().chain(mounted).cloned());
        let builds = BUILT_IN.build.iter().map(|build| &*build.marker);
        let pins = BUILT_IN.version.iter().flat_map(|tool| &tool.pins);
        let pins = pins.map(|pin| &**pin);
        Self {
            walk,
            markers: builds.chain(OTHER_MARKERS).chain(pins).collect(),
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
            let ways = root.ancestors().map(|path| self.way(path));
            let way = match ways.clone().any(|way| way == Way::Inside) {
                true => Way::Inside,
                false => self.way(root),
            };
            if way == Way::Elsewhere {
                continue;
            }
            match fs::symlink_metadata(root) {
                Ok(meta) if meta.is_dir() => {
                    let sensitive = root.ancestors().any(is_sensitive);
                    let mut job = Job::new(root.clone(), &meta, sensitive, way);
                    let mut noted = self.walk.noted.iter();
                    job.is_noted = noted.any(|place| root.starts_with(place));
                    state.add_folder(job, None);
                }
                _ => state.scan.unreadable.push(root.clone()),
            }
        }
    }

    /// For what is not already inside.
    fn way(&self, path: &Path) -> Way {
        let Some(only) = self.walk.only else {
            return Way::Inside;
        };
        // What is in a folder comes right after the folder itself.
        let next = only.range::<Path, _>((Bound::Included(path), Bound::Unbounded));
        match next.map(PathBuf::as_path).next() {
            Some(place) if place == path => Way::Inside,
            Some(place) if place.starts_with(path) => Way::Towards,
            _ => Way::Elsewhere,
        }
    }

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
                if let Err(error) = self.read_folder(&job, &mut found) {
                    found.unreadable = true;
                    found.refused = error.kind() == ErrorKind::PermissionDenied;
                }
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
            let mut markers = self.markers.iter();
            found
                .markers
                .extend(markers.find(|marker| name == **marker));
        }
        // Of a private folder only the whole size is known.
        let way = match job.way == Way::Inside || job.sensitive {
            true => Way::Inside,
            false => self.way(&job.path.join(name)),
        };
        if way == Way::Elsewhere {
            return;
        }
        if meta.is_dir() {
            let path = job.path.join(name);
            if self.boundaries.contains(&path) {
                return;
            }
            if meta.dev() != job.id.0 {
                found.subvolumes.push(path);
            } else {
                let sensitive = job.sensitive || self.sensitive.matches(&path, id, job.id);
                let is_inside = job.is_noted && !is_hidden(name);
                let is_noted = is_inside || self.walk.noted.contains(&path);
                let new = Job::new(path, meta, sensitive, way);
                found.folders.push(Job { is_noted, ..new });
            }
            return;
        }
        if self.walk.open.contains_key(&id) {
            found.open.push(id);
        }
        if totals.disk >= LARGE_FILE && !job.sensitive {
            let path = job.path.join(name);
            let file = LargeFile::new(path, job.folder, id, totals);
            found.large_files.push(file);
        }
        if job.is_noted && !job.sensitive && meta.is_file() {
            found.note(name, meta);
        }
        if meta.nlink() > 1 {
            found.links.push((id, totals, meta.nlink()));
        } else {
            found.totals.add(totals);
        }
    }
}

impl Found {
    fn note(&mut self, name: &OsStr, meta: &Metadata) {
        if !self.has_program {
            let name = name.to_string_lossy().to_lowercase();
            let mut programs = BUILT_IN.copies.programs.iter();
            self.has_program = programs.any(|program| is_like(&name, program));
        }
        if meta.len() > 0 && meta.nlink() == 1 && !is_hidden(name) {
            self.noted.push((meta.len(), name.to_owned()));
        }
    }
}

impl Job {
    fn new(path: PathBuf, meta: &Metadata, sensitive: bool, way: Way) -> Self {
        Self {
            path,
            id: id_of(meta),
            totals: Totals::of(meta),
            folder: 0,
            sensitive,
            is_noted: false,
            way,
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
        let open = found.open.into_iter().map(|id| (job.folder, id));
        self.scan.open.extend(open);
        if found.unreadable {
            self.scan.incomplete.insert(job.folder);
        }
        if found.refused {
            self.scan.refused.push(job.folder);
        }
        if job.sensitive {
            self.scan.unreadable_sensitive += usize::from(found.unreadable);
            return;
        }
        self.scan.large_files.extend(found.large_files);
        for (length, name) in found.noted {
            self.scan.noted.add(job.folder, length, &name);
        }
        if found.has_program {
            self.scan.programs.insert(job.folder);
        }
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
        if job.way == Way::Towards && !job.sensitive {
            self.scan.passed.insert(job.folder);
        }
        self.add_totals(job.folder, job.totals);
        self.queue.push(job);
    }

    /// A file with several names counts once, in the folder with the smallest path,
    /// so that every run gives the same sizes. If a smaller one turns up, it moves.
    fn add_link(&mut self, (device, inode): FileId, folder: u32, totals: Totals, names: u64) {
        let scan = &mut self.scan;
        scan.folders[folder as usize].totals.touch(totals);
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
        let walk = Walk::new(&[]);
        // Found as `folder`, but by the time it is read a symlink is there.
        let job = Job::new(fixture.root().join("swapped"), &meta, false, Way::Inside);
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
            homes: &[home],
            ..Walk::new(std::slice::from_ref(&root))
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
