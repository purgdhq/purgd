//! Files that the user has twice, in the folders for their own files. A scan only reads parts of
//! them, which is enough to ask. Nothing is called the same before every byte was compared.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use serde::Deserialize;

use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Entry};
use crate::clean::shares_all;
use crate::downloads::{Image, Search, has_synced, is_mounted, is_named, is_unfinished};
use crate::downloads::{menu_entries, mounted_images};
use crate::failure::Failure;
use crate::platform::{FileState, id_of, on_disk};
use crate::walker::NotedFile;

/// The largest are compared first, as those matter most. What is left then was not compared.
pub(crate) const MOST_TIME: Duration = Duration::from_secs(3);
const PART: u64 = 4096;
/// How programs and scripts start. Every file from a USB stick may be run, so that says nothing.
const PROGRAMS: [&[u8]; 2] = [b"\x7fELF", b"#!"];
/// So many files in the same two folders are no accident, such as in a backup.
const WHOLE_FOLDER: usize = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Copies {
    /// Names in user-dirs.dirs. The file in the first of them stays.
    kept_in: Vec<String>,
    /// People put single files here, and sort them later. These come after the others.
    dropped_in: Vec<String>,
    /// A folder with one of these is of a program, which needs all its files.
    pub programs: Vec<String>,
    /// What it is once every byte was compared.
    pub exact: String,
    one: Entry,
    /// The row for all of them.
    pub all: Entry,
}

impl Copies {
    /// Which of the folders this is, the best one to keep a file in first.
    pub fn rank(&self, user_dir: &str) -> Option<usize> {
        let mut folders = self.kept_in.iter().chain(&self.dropped_in);
        folders.position(|name| name == user_dir)
    }
}

/// What a scan found out about copies, besides those that it offers.
#[derive(Default)]
pub(crate) struct LeftOut {
    /// How many files of each folder have the size of another one, but were not compared.
    pub not_compared: HashMap<u32, usize>,
    /// Whole folders are there twice.
    pub has_folders: bool,
}

/// A file that was read.
struct Candidate {
    path: PathBuf,
    folder: u32,
    /// Of the folder of the user that it is in.
    rank: usize,
    meta: Metadata,
}

struct Copy {
    file: Candidate,
    /// This one stays.
    other: PathBuf,
}

/// Adds what may be a copy to the findings.
pub(crate) fn add(search: &Search, findings: &mut Vec<Finding>, time: Duration) -> LeftOut {
    let Ok(home) = fs::metadata(&search.catalog.home) else {
        return LeftOut::default();
    };
    let mut finder = Finder {
        search,
        home,
        end: Instant::now() + time,
        menus: LazyCell::new(|| menu_entries(search.places)),
        images: LazyCell::new(|| mounted_images(search.places.root)),
        synced: HashMap::new(),
        ranks: HashMap::new(),
        not_compared: HashMap::new(),
    };
    let is_out = left_out_folders(search);
    let files = search.scan.noted.files.iter();
    let files: Vec<_> = files.filter(|file| !is_out[file.folder as usize]).collect();
    let mut copies = Vec::new();
    let same_size = files.chunk_by(|one, other| one.length == other.length);
    for files in same_size.filter(|files| files.len() > 1) {
        copies.extend(finder.same_in(files));
    }
    let not_compared = finder.not_compared;
    if search.stop.load(Ordering::Relaxed) {
        return LeftOut::default();
    }
    let before = copies.len();
    leave_out_folders(&mut copies, search.catalog);
    let has_folders = copies.len() < before;
    let places = findings.iter().enumerate();
    let places: HashMap<_, _> = places.map(|(i, found)| (found.path.clone(), i)).collect();
    for copy in copies {
        add_one(copy, &places, findings);
    }
    LeftOut {
        not_compared,
        has_folders,
    }
}

/// Takes its size off the folder of the user that it is in. Any other folder can go with all that
/// is inside, so there the copy still counts.
fn add_one(copy: Copy, places: &HashMap<PathBuf, usize>, findings: &mut Vec<Finding>) {
    let Copy { file, other } = copy;
    let Some(i) = file.path.ancestors().find_map(|path| places.get(path)) else {
        return;
    };
    let around = &mut findings[*i];
    let (disk, newest) = (on_disk(&file.meta), file.meta.mtime());
    let entry = Cow::Borrowed(&BUILT_IN.copies.one);
    let id = id_of(&file.meta);
    let copy = Finding {
        may_be_duplicate_of: Some(other),
        outer: Some(*i),
        ..Finding::new(Source::Copy, entry, file.path, id, disk, newest)
    };
    if around.source == Source::Unknown && around.path == copy.path {
        // Now purgd knows it, and its space was taken off already.
        let outer = around.outer;
        *around = Finding { outer, ..copy };
    } else if around.is_main_folder() {
        around.freed = around.freed.saturating_sub(disk);
        findings.push(copy);
    } else if around.source == Source::Unknown {
        findings.push(copy);
    }
    // Everything else around it is offered already, or has to stay.
}

/// For each folder of the scan, whether nothing in it counts: projects, and programs.
fn left_out_folders(search: &Search) -> Vec<bool> {
    let Search { scan, catalog, .. } = *search;
    let places = catalog.copy_places();
    let places: HashSet<_> = places
        .filter_map(|(_, path)| scan.find_any(&path))
        .collect();
    let projects = scan.projects.iter();
    let projects = projects.filter(|project| {
        // One file of a project in Downloads doesn't make all of it one.
        !places.contains(&project.folder) || project.markers.contains(&".git")
    });
    let mut left_out: HashSet<_> = projects.map(|project| project.folder).collect();
    left_out.extend(
        scan.programs
            .iter()
            .filter(|folder| !places.contains(folder)),
    );
    let mut is_out: Vec<bool> = Vec::with_capacity(scan.folders.len());
    for (i, folder) in (0..).zip(&scan.folders) {
        let is_around = || folder.parent.is_some_and(|parent| is_out[parent as usize]);
        // The home itself can be a project.
        let is_inside_one = !places.contains(&i) && is_around();
        is_out.push(left_out.contains(&i) || is_inside_one);
    }
    is_out
}

/// Which folder of the user a file is in. `None` if a rule of the user is about it, or if it is in
/// none of those.
pub(crate) fn place(path: &Path, catalog: &Catalog) -> Option<usize> {
    let found = catalog.find(path)?;
    (!found.is_user_rule).then(|| found.entry.copy_rank())?
}

/// Compares files until that takes too long.
struct Finder<'s, M, I> {
    search: &'s Search<'s>,
    home: Metadata,
    end: Instant,
    /// What the menus start, and the disk images that are mounted.
    menus: LazyCell<Option<String>, M>,
    images: LazyCell<Vec<Image>, I>,
    synced: HashMap<u32, bool>,
    /// By folder. `Err` if each file in it needs a look of its own.
    ranks: HashMap<u32, Result<Option<usize>, ()>>,
    not_compared: HashMap<u32, usize>,
}

impl<M: FnOnce() -> Option<String>, I: FnOnce() -> Vec<Image>> Finder<'_, M, I> {
    /// The copies among files with the same size.
    fn same_in(&mut self, files: &[&NotedFile]) -> Vec<Copy> {
        let length = files[0].length;
        let is_small = length <= 3 * PART;
        let first = if is_small { length } else { PART };
        let mut same: HashMap<u64, Vec<Candidate>> = HashMap::new();
        for file in files {
            if self.is_late() {
                self.leave_out(file.folder);
            } else if !self.is_synced(file.folder)
                && let Some((text, file)) = self.read(file, first)
            {
                same.entry(text).or_default().push(file);
            }
        }
        let mut copies = Vec::new();
        for files in same.into_values().filter(|files| files.len() > 1) {
            if is_small {
                copies.extend(self.all_but_one(files));
                continue;
            }
            let mut same: HashMap<u64, Vec<Candidate>> = HashMap::new();
            let last = length - PART;
            for file in files {
                let parts = [(last / 2, PART), (last, PART)];
                let is_late = self.is_late();
                match read_parts(&file.path, &parts) {
                    Ok(Some((text, _))) if !is_late => same.entry(text).or_default().push(file),
                    _ => self.leave_out(file.folder),
                }
            }
            copies.extend(same.into_values().flat_map(|files| self.all_but_one(files)));
        }
        copies
    }

    fn is_late(&self) -> bool {
        Instant::now() >= self.end || self.search.stop.load(Ordering::Relaxed)
    }

    fn leave_out(&mut self, folder: u32) {
        *self.not_compared.entry(folder).or_default() += 1;
    }

    /// `None` if it can't be read, or if it isn't one to compare.
    fn read(&mut self, file: &NotedFile, length: u64) -> Option<(u64, Candidate)> {
        let Search {
            scan,
            catalog,
            open,
            ..
        } = *self.search;
        let path = scan.path(file.folder).join(scan.noted.name(file));
        let rank = self.ranks.entry(file.folder).or_insert_with(|| {
            let folder = scan.path(file.folder);
            match catalog.names_files_in(&folder) {
                true => Err(()),
                false => Ok(place(&folder, catalog)),
            }
        });
        let rank = rank.unwrap_or_else(|()| place(&path, catalog))?;
        let Ok(read) = read_parts(&path, &[(0, length)]) else {
            self.leave_out(file.folder);
            return None;
        };
        let (text, meta) = read?;
        let is_fine = meta.len() == file.length
            && (meta.dev(), meta.uid()) == (self.home.dev(), self.home.uid())
            && !open.in_use.contains_key(&id_of(&meta));
        let folder = file.folder;
        let file = Candidate {
            path,
            folder,
            rank,
            meta,
        };
        is_fine.then_some((text, file))
    }

    /// The one that stays is the one in the best place.
    fn all_but_one(&mut self, files: Vec<Candidate>) -> Vec<Copy> {
        let mut free = Vec::new();
        for file in files {
            if self.is_late() {
                self.leave_out(file.folder);
            } else if !self.is_used(&file) {
                free.push(file);
            }
        }
        free.sort_by_cached_key(|file| {
            // One without a number comes before all with one.
            (
                file.rank,
                number(&file.path),
                file.meta.mtime(),
                file.path.clone(),
            )
        });
        let mut files = free.into_iter();
        let Some(Candidate { path: other, .. }) = files.next() else {
            return Vec::new();
        };
        let files =
            files.filter(|file| on_disk(&file.meta) > 0 && !shares_all(&file.path, &file.meta));
        let copies = files.map(|file| Copy {
            file,
            other: other.clone(),
        });
        copies.collect()
    }

    fn is_used(&self, file: &Candidate) -> bool {
        let name = file.path.file_name().unwrap_or_default();
        is_unfinished(&file.path)
            || is_mounted(&self.images, name, id_of(&file.meta))
            || self
                .menus
                .as_ref()
                .is_none_or(|menus| is_named(name, menus))
    }

    fn is_synced(&mut self, folder: u32) -> bool {
        if let Some(is_synced) = self.synced.get(&folder) {
            return *is_synced;
        }
        let Search { scan, catalog, .. } = *self.search;
        let path = scan.path(folder);
        let outer = scan.folders[folder as usize].parent;
        let is_synced = path.starts_with(&catalog.home)
            && (outer.is_some_and(|outer| self.is_synced(outer))
                || has_synced(&path, &catalog.home));
        self.synced.insert(folder, is_synced);
        is_synced
    }
}

/// A number for the text of these parts, each with where it starts and how long it is. `None` for
/// a program, as something can need it where it is.
fn read_parts(path: &Path, parts: &[(u64, u64)]) -> io::Result<Option<(u64, Metadata)>> {
    let (file, meta) = open_in_place(path)?;
    let mut hasher = DefaultHasher::new();
    let mut text = [0; 3 * PART as usize];
    for (start, length) in parts {
        let text = &mut text[..*length as usize];
        file.read_exact_at(text, *start)?;
        if *start == 0 && PROGRAMS.iter().any(|program| text.starts_with(program)) {
            return Ok(None);
        }
        text.hash(&mut hasher);
    }
    Ok(Some((hasher.finish(), meta)))
}

/// Whoever has a whole folder twice probably wants that.
fn leave_out_folders(copies: &mut Vec<Copy>, catalog: &Catalog) {
    let dropped = BUILT_IN.copies.kept_in.len();
    let dropped = catalog.copy_places().filter(|(rank, _)| *rank >= dropped);
    let dropped: Vec<_> = dropped.map(|(_, path)| path).collect();
    let folders = |copy: &Copy| {
        let (mut one, mut other) = (copy.file.path.clone(), copy.other.clone());
        while one.file_name() == other.file_name() && one.pop() && other.pop() {}
        [one, other]
    };
    let mut number: HashMap<_, usize> = HashMap::new();
    for copy in &*copies {
        *number.entry(folders(copy)).or_default() += 1;
    }
    copies.retain(|copy| {
        let folders = folders(copy);
        number[&folders] < WHOLE_FOLDER || dropped.contains(&folders[0])
    });
}

/// The one that a browser adds if there is a file with that name: `a (1).deb` or `a(1).deb`.
fn number(path: &Path) -> Option<u16> {
    let whole = path.file_name()?.to_str()?;
    let (start, rest) = whole.rsplit_once('(')?;
    let (digits, end) = rest.split_once(')')?;
    // Four digits are more likely a year.
    let is_number = (1..=3).contains(&digits.len())
        && digits.bytes().all(|digit| digit.is_ascii_digit())
        && !digits.starts_with('0');
    let start = start.strip_suffix(' ').unwrap_or(start);
    let is_name = !start.is_empty() && (end.is_empty() || end.starts_with('.'));
    (is_number && is_name).then(|| digits.parse().ok())?
}

/// Fails if there is a symlink anywhere in the path.
fn open_in_place(path: &Path) -> io::Result<(File, Metadata)> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NONBLOCK | OFlags::CLOEXEC;
        openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)
    };
    // Not everywhere it is allowed to leave alone when it was last read.
    let file = open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))?;
    let file = File::from(file);
    let meta = file.metadata()?;
    match meta.is_file() {
        true => Ok((file, meta)),
        false => Err(io::Error::other("not a file")),
    }
}

/// Of the copy and of the other one.
pub(crate) fn states(copy: &Path, other: &Path) -> io::Result<[FileState; 2]> {
    let state = |path| io::Result::Ok(FileState::of(&fs::symlink_metadata(path)?));
    Ok([state(copy)?, state(other)?])
}

/// Compares every byte. Fails if they aren't the same, or if that isn't certain. `progress` gets
/// how many bytes of the copy are done.
pub(crate) fn compare(
    copy: &Path,
    other: &Path,
    catalog: &Catalog,
    stop: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<[FileState; 2], Failure> {
    let shown = other.display();
    let fail = |text: String| Failure::new(text, "");
    let unsure = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => fail(format!("The other one is gone: {shown}")),
        _ => fail(format!("It can't be compared with {shown}: {error}.")),
    };
    if place(other, catalog).is_none() {
        let text = format!("The other one is no longer in a place that purgd keeps: {shown}");
        return Err(fail(text));
    }
    let before = states(copy, other).map_err(unsure)?;
    let differs = || fail(format!("It isn't the same as {shown}, so it stays."));
    let [own, kept] = &before;
    if own.id == kept.id || own.length != kept.length {
        return Err(differs());
    }
    let files = [
        open_in_place(copy).map_err(unsure)?.0,
        open_in_place(other).map_err(unsure)?.0,
    ];
    let mut buffers = [vec![0; 1 << 20], vec![0; 1 << 20]];
    let (size, mut done) = (own.length, 0);
    while done < size {
        if stop.load(Ordering::Relaxed) {
            return Err(fail("Stopped. Nothing was changed.".to_owned()));
        }
        let length = (size - done).min(1 << 20) as usize;
        for (file, buffer) in files.iter().zip(&mut buffers) {
            let buffer = &mut buffer[..length];
            file.read_exact_at(buffer, done).map_err(unsure)?;
        }
        if buffers[0][..length] != buffers[1][..length] {
            return Err(differs());
        }
        done += length as u64;
        progress(done);
    }
    match states(copy, other).map_err(unsure)? == before {
        true => Ok(before),
        false => Err(changed()),
    }
}

pub(crate) fn changed() -> Failure {
    Failure::new("One of the two files changed just now.", "")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use purgd_fixtures::Fixture;

    use super::*;
    use crate::dpkg::Status;
    use crate::leftovers::Places;
    use crate::platform::{Family, Home, OpenFiles};
    use crate::walker::Walk;

    #[test]
    fn what_there_is_no_time_for_is_counted() {
        let time = std::time::SystemTime::now();
        let fixture = Fixture::new()
            .file("Documents/a", 10, time)
            .file("Desktop/a", 10, time)
            .file("Desktop/b", 11, time);
        let home = Home::new(fixture.root());
        let catalog = Catalog::new(&home, Family::Apt);
        let noted: Vec<_> = catalog.copy_places().map(|(_, path)| path).collect();
        let scan = Walk {
            roots: &[fixture.root()],
            only: None,
            mounts: &[],
            homes: &[],
            noted: &noted,
            open: &BTreeMap::new(),
            stop: &AtomicBool::new(false),
            progress: &|_| {},
        }
        .run();
        let places = Places {
            root: &fixture.root(),
            home: &home,
            homes: &[],
            mounts: &[],
        };
        let search = Search {
            places: &places,
            scan: &scan,
            catalog: &catalog,
            open: &OpenFiles::default(),
            dpkg: &Status::read(&fixture.root()),
            now: 0,
            stop: &AtomicBool::new(false),
        };
        let left_out = |time| {
            add(&search, &mut Vec::new(), time)
                .not_compared
                .into_values()
        };
        assert_eq!(left_out(Duration::ZERO).sum::<usize>(), 2);
        assert_eq!(left_out(MOST_TIME).sum::<usize>(), 0);
    }
}
