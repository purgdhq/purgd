//! The walk itself, with a thread for each processor.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::ops::Bound;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex};
use std::{mem, thread};

use rustix::fs::{AtFlags, Dir, Mode, OFlags, Stat, fstat, lstat, open, statat};
use rustix::io::Errno;

use super::sensitive::Sensitive;
use super::{
    Folder, LARGE_FILE, LargeFile, Link, Name, OTHER_MARKERS, Project, Scan, Totals, Walk, now,
};
use crate::catalog::{BUILT_IN, is_like};
use crate::platform::{FileId, id_of, is_hidden, other_places, stat};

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
    /// With the number of other names.
    links: Vec<(FileId, Totals, u32)>,
    large_files: Vec<LargeFile>,
    open: Vec<FileId>,
    noted: Vec<(u64, OsString)>,
    has_program: bool,
    markers: Vec<&'static str>,
    subvolumes: Vec<PathBuf>,
    unreadable: bool,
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
            match lstat(root) {
                Ok(meta) if stat::is_folder(&meta) => {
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
                if self.read_folder(&job, &mut found).is_err() {
                    found.unreadable = true;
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
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let folder = open(&job.path, flags, Mode::empty())?;
        if stat::id_of(&fstat(&folder)?) != job.id {
            return Err(io::Error::other("replaced during the scan"));
        }
        let (mut folder, mut result) = (Dir::new(folder)?, Ok(()));
        while let Some(entry) = folder.read() {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            match statat(folder.fd()?, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(meta) => self.read_entry(job, OsStr::from_bytes(name.to_bytes()), &meta, found),
                Err(Errno::NOENT) => {}
                Err(error) => result = Err(error.into()),
            }
        }
        result
    }

    fn read_entry(&self, job: &Job, name: &OsStr, meta: &Stat, found: &mut Found) {
        let (id, totals) = (stat::id_of(meta), Totals::of(meta));
        if !job.sensitive {
            let mut markers = self.markers.iter();
            found
                .markers
                .extend(markers.find(|marker| name == **marker));
        }
        if job.is_noted && !job.sensitive && stat::is_file(meta) {
            found.see_program(name);
        }
        // Of a private folder only the whole size is known.
        let way = match job.way == Way::Inside || job.sensitive {
            true => Way::Inside,
            false => self.way(&job.path.join(name)),
        };
        if way == Way::Elsewhere {
            return;
        }
        if stat::is_folder(meta) {
            let path = job.path.join(name);
            if self.boundaries.contains(&path) {
                return;
            }
            if meta.st_dev != job.id.0 {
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
        if job.is_noted && !job.sensitive && stat::is_file(meta) {
            found.note(name, meta);
        }
        if meta.st_nlink > 1 {
            let others = u32::try_from(meta.st_nlink - 1).unwrap_or(u32::MAX);
            found.links.push((id, totals, others));
        } else {
            found.totals.add(totals);
        }
    }
}

impl Found {
    fn see_program(&mut self, name: &OsStr) {
        if !self.has_program {
            let name = name.to_string_lossy().to_lowercase();
            let mut programs = BUILT_IN.copies.programs.iter();
            self.has_program = programs.any(|program| is_like(&name, program));
        }
    }

    fn note(&mut self, name: &OsStr, meta: &Stat) {
        if meta.st_size > 0 && meta.st_nlink == 1 && !is_hidden(name) {
            self.noted.push((meta.st_size as u64, name.to_owned()));
        }
    }
}

impl Job {
    fn new(path: PathBuf, meta: &Stat, sensitive: bool, way: Way) -> Self {
        Self {
            path,
            id: stat::id_of(meta),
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
        for (id, totals, others) in found.links {
            self.add_link(id, job.folder, totals, others);
        }
        let open = found.open.into_iter().map(|id| (job.folder, id));
        self.scan.open.extend(open);
        if found.unreadable {
            self.scan.incomplete.insert(job.folder);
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
    fn add_link(&mut self, (device, inode): FileId, folder: u32, totals: Totals, missing: u32) {
        let scan = &mut self.scan;
        scan.folders[folder as usize].totals.touch(totals);
        let new = u32::try_from(scan.names.len()).expect("fewer than 4 billion names");
        let links = scan.links.entry(device).or_default();
        let Some(link) = links.get_mut(&inode) else {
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
    use crate::platform::Home;
    use purgd_fixtures::Fixture;

    #[test]
    fn folder_swapped_for_a_symlink_is_not_followed() {
        let fixture = Fixture::new().dir("folder").symlink_outside("swapped");
        let meta = lstat(fixture.root().join("folder")).unwrap();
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
