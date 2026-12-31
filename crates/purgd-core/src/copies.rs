//! Files that the user has twice, in the folders for their own files. A scan only reads parts of
//! them, which is enough to ask. Nothing is called the same before every byte was compared.

mod compare;

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::assess::{Finding, SameFiles, Source};
use crate::catalog::{BUILT_IN, Catalog, Entry};
use crate::clean::shares_all;
use crate::downloads::{Image, Search, has_synced, is_mounted, is_named, is_unfinished};
use crate::downloads::{menu_entries, mounted_images};
use crate::engine::SMALL;
use crate::leftovers::filled;
use crate::platform::{id_of, on_disk};
use crate::walker::NotedFile;
use compare::open_in_place;
pub(crate) use compare::{changed, compare, states};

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
    pub one: Entry,
    /// The row for all copies of a file.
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
    pub same: Vec<SameFiles>,
}

/// A file that was read.
struct Candidate {
    path: PathBuf,
    folder: u32,
    /// Of the folder of the user that it is in.
    rank: usize,
    meta: Metadata,
}

/// Files that look the same.
struct Same {
    /// The one in the best place.
    best: Candidate,
    others: Vec<Candidate>,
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
    let mut same = Vec::new();
    let same_size = files.chunk_by(|one, other| one.length == other.length);
    for files in same_size.filter(|files| files.len() > 1) {
        same.extend(finder.same_in(files));
    }
    let not_compared = finder.not_compared;
    if search.stop.load(Ordering::Relaxed) {
        return LeftOut::default();
    }
    let has_folders = leave_out_folders(&mut same, search.catalog);
    let places = findings.iter().enumerate();
    let places: HashMap<_, _> = places.map(|(i, found)| (found.path.clone(), i)).collect();
    let same = same.into_iter();
    let same = same.filter_map(|Same { best, others }| {
        let mut best = finding(&best, others.first()?.path.clone());
        if !can_go_alone(findings.get(*around(&best.path, &places)?)?) {
            best.clean = None;
        }
        let others = others.into_iter();
        let others = others.map(|file| finding(&file, best.path.clone()));
        let others = others.filter_map(|copy| {
            let around = *around(&copy.path, &places)?;
            can_go_alone(findings.get(around)?).then_some((copy, around))
        });
        let others: Vec<_> = others.collect();
        let bytes: u64 = others.iter().map(|(copy, _)| copy.freed).sum();
        if bytes < SMALL {
            return None;
        }
        let paths = others.iter().map(|(copy, _)| copy.path.clone()).collect();
        for (copy, around) in others {
            add_one(copy, around, findings);
        }
        Some(SameFiles {
            best,
            others: paths,
        })
    });
    LeftOut {
        same: same.collect(),
        not_compared,
        has_folders,
    }
}

fn finding(file: &Candidate, other: PathBuf) -> Finding<'static> {
    let (disk, newest) = (on_disk(&file.meta), file.meta.mtime());
    let name = file.path.file_name().unwrap_or_default().to_string_lossy();
    let entry = Cow::Owned(filled(&BUILT_IN.copies.one, &[("<file>", &name)]));
    let id = id_of(&file.meta);
    Finding {
        may_be_duplicate_of: Some(other),
        ..Finding::new(Source::Copy, entry, file.path.clone(), id, disk, newest)
    }
}

/// The finding that a file is in, or that is about it.
fn around<'p>(path: &Path, places: &'p HashMap<PathBuf, usize>) -> Option<&'p usize> {
    path.ancestors().find_map(|path| places.get(path))
}

/// Everything else around a file is offered already, or has to stay.
fn can_go_alone(around: &Finding) -> bool {
    around.is_main_folder() || around.source == Source::Unknown
}

/// Takes its size off the folder of the user that it is in. Any other folder can go with all that
/// is inside, so there the copy still counts.
fn add_one(copy: Finding<'static>, i: usize, findings: &mut Vec<Finding>) {
    let around = &mut findings[i];
    if around.source == Source::Unknown && around.path == copy.path {
        // Now purgd knows it, and its space was taken off already.
        let outer = around.outer;
        *around = Finding { outer, ..copy };
        return;
    } else if around.is_main_folder() {
        around.freed = around.freed.saturating_sub(copy.freed);
    }
    let outer = Some(i);
    findings.push(Finding { outer, ..copy });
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
    /// Among files with the same size.
    fn same_in(&mut self, files: &[&NotedFile]) -> Vec<Same> {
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
        let mut all = Vec::new();
        for files in same.into_values().filter(|files| files.len() > 1) {
            if is_small {
                all.extend(self.sorted(files));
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
            all.extend(same.into_values().filter_map(|files| self.sorted(files)));
        }
        all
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

    /// Without those that have to stay where they are, and those whose space isn't their own.
    fn sorted(&mut self, files: Vec<Candidate>) -> Option<Same> {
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
        let best = files.next()?;
        let others =
            files.filter(|file| on_disk(&file.meta) > 0 && !shares_all(&file.path, &file.meta));
        let others: Vec<_> = others.collect();
        (!others.is_empty()).then_some(Same { best, others })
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

/// Whoever has a whole folder twice probably wants that. Returns whether there were any.
fn leave_out_folders(same: &mut Vec<Same>, catalog: &Catalog) -> bool {
    let dropped = BUILT_IN.copies.kept_in.len();
    let dropped = catalog.copy_places().filter(|(rank, _)| *rank >= dropped);
    let dropped: Vec<_> = dropped.map(|(_, path)| path).collect();
    let folders = |one: &Candidate, other: &Candidate| {
        let (mut one, mut other) = (one.path.clone(), other.path.clone());
        while one.file_name() == other.file_name() && one.pop() && other.pop() {}
        [one, other]
    };
    let mut number: HashMap<_, usize> = HashMap::new();
    for Same { best, others } in &*same {
        for file in others {
            *number.entry(folders(file, best)).or_default() += 1;
        }
    }
    let mut has_any = false;
    for Same { best, others } in &mut *same {
        others.retain(|file| {
            let folders = folders(file, best);
            let is_one = number[&folders] < WHOLE_FOLDER || dropped.contains(&folders[0]);
            has_any |= !is_one;
            is_one
        });
    }
    same.retain(|same| !same.others.is_empty());
    has_any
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

#[cfg(test)]
mod tests {
    use purgd_fixtures::Fixture;

    use super::*;
    use crate::dpkg::Status;
    use crate::leftovers::Places;
    use crate::platform::{Family, Home, OpenFiles};
    use crate::walker::{NEVER, Walk};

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
            noted: &noted,
            ..Walk::new(&[fixture.root()])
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
            stop: &NEVER,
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
