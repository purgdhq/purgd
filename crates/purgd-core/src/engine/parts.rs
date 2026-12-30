//! What is inside an item, one level at a time. It is worked out when the user opens it.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::report::cannot_move;
use super::{Failure, Found, Item, Order, Report, Result};
use crate::assess::{Finding, Source};
use crate::catalog::{Clean, Verdict};
use crate::clean::open_quietly;
use crate::platform::{entries, id_of, is_folder, on_disk};
use crate::unknown::{self, HAS_TO_STAY, Lock};
use crate::walker::{Totals, last_change};

/// One thing right inside an item, or inside another part.
pub struct Part {
    pub name: String,
    /// Why it can't go, in a few words. Then no plan takes it.
    pub cannot_move: Option<&'static str>,
    /// The user has to see what is in it before a tick counts.
    pub needs_look: bool,
    pub opens: bool,
    pub finding: Finding<'static>,
}

/// A part that the user ticked by hand.
pub struct Picked<'p> {
    pub part: &'p Part,
    /// Its card was open in this list.
    pub was_seen: bool,
}

/// What a scan found in a folder, by the names right inside.
#[derive(Default)]
struct Known<'f> {
    here: Option<&'f Finding<'f>>,
    inside: Vec<&'f Finding<'f>>,
    is_unread: bool,
}

/// Whether purgd offers it as it is, and not only because the user could pick it.
fn is_offered(finding: &Finding) -> bool {
    finding.source != Source::Unknown && !finding.verdict.stays() && !finding.is_main_folder()
}

/// Of the space on `disk`, what is free again if this part goes. Files with names outside of it
/// have `shared`.
fn freed(meta: &Metadata, disk: u64, shared: u64, known: &Known) -> u64 {
    // It goes with the copies in it, but not with what else has a row of its own.
    let inside = known.inside.iter();
    let inside = inside.filter(|finding| finding.source != Source::Copy);
    let inside: u64 = inside.map(|finding| finding.freed).sum();
    // With another name somewhere else, its space isn't free again.
    let is_shared = meta.is_file() && meta.nlink() > 1;
    let elsewhere = if is_shared { disk } else { shared };
    disk.saturating_sub(elsewhere + inside)
}

/// The paths that have a row of their own in the list.
fn with_rows<'r>(report: &'r Report) -> HashSet<&'r Path> {
    let rows = report.rows(Order::Largest).into_iter();
    rows.map(|i| &*report.items[i].finding.path).collect()
}

impl Found<'_> {
    /// Never what is private: of that only the size is known.
    pub fn opens(&self, item: &Item) -> bool {
        self.can_open(item.finding)
    }

    fn can_open(&self, finding: &Finding) -> bool {
        if is_offered(finding) {
            return finding.entry.in_parts && cannot_move(finding).is_none();
        }
        let is_in_home = finding.path.starts_with(&self.engine.home.path);
        let is_private = finding.verdict == Verdict::Protected
            && finding.source == Source::BuiltIn
            && is_in_home
            && !finding.is_main_folder();
        !is_private && is_folder(&finding.path)
    }

    /// Largest first, without what has a row of its own. Empty for what doesn't open.
    pub fn parts(&self, item: &Item) -> Result<Vec<Part>> {
        match self.opens(item) {
            true => self.parts_of(item.finding),
            false => Ok(Vec::new()),
        }
    }

    pub fn parts_in(&self, part: &Part) -> Result<Vec<Part>> {
        match part.opens {
            true => self.parts_of(&part.finding),
            false => Ok(Vec::new()),
        }
    }

    /// How many folders and files [`parts`](Self::parts) would have, without a look at any of them.
    pub fn count_inside(&self, folder: &Path, report: &Report) -> (usize, usize) {
        let rows = with_rows(report);
        let (mut folders, mut files) = (0, 0);
        for entry in entries(folder) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !rows.contains(&*entry.path()) {
                folders += usize::from(kind.is_dir());
                files += usize::from(kind.is_file());
            }
        }
        (folders, files)
    }

    fn parts_of(&self, whole: &Finding) -> Result<Vec<Part>> {
        let report = self.report();
        let rows = with_rows(&report);
        let mut parts = self.with_folder(&whole.path, |found, at| {
            let known = found.known_in(&whole.path);
            let folders = (0..).zip(&found.scan.folders);
            let folders = folders.filter(|(_, folder)| folder.parent == Some(at));
            let folders: HashMap<_, _> = folders.map(|(i, folder)| (folder.id, i)).collect();
            let tops = found.tops(at);
            let (shared, mut in_use) = (found.shared_with_others(&tops), found.in_use_in(&tops));
            let nothing = Known::default();
            let now = (self.engine.clock)();
            let entries = fs::read_dir(&whole.path)?.flatten();
            let stop = &self.engine.stop;
            let entries = entries.take_while(|_| !stop.load(Ordering::Relaxed));
            let parts = entries.filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                let known = known.get(&*entry.file_name()).unwrap_or(&nothing);
                // A link takes no space, and what it leads to is somewhere else.
                let is_part = meta.is_file() || meta.is_dir();
                if !is_part || rows.contains(&*entry.path()) {
                    return None;
                }
                let folder = folders.get(&id_of(&meta));
                let programs = match folder {
                    Some(i) => in_use.remove(i),
                    None => found.open.in_use.get(&id_of(&meta)).cloned(),
                };
                let folder = folder.map(|i| (*i, shared.get(i).copied().unwrap_or(0)));
                let mut part = found.part(whole, &entry, &meta, folder, known, now);
                part.finding.in_use = programs.unwrap_or_default();
                Some(part)
            });
            Ok(parts.collect::<Vec<_>>())
        })?;
        parts.sort_by(|one, other| one.finding.place().cmp(&other.finding.place()));
        Ok(parts)
    }

    fn part(
        &self,
        whole: &Finding,
        entry: &DirEntry,
        meta: &Metadata,
        folder: Option<(u32, u64)>,
        known: &Known,
        now: i64,
    ) -> Part {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy().into_owned();
        let shared = folder.map_or(0, |(_, shared)| shared);
        let folder = folder.map(|(i, _)| &self.scan.folders[i as usize]);
        let totals = folder.map_or_else(
            || Totals {
                disk: if meta.is_dir() { 0 } else { on_disk(meta) },
                newest: meta.mtime(),
                changed: last_change(meta),
                ..Totals::default()
            },
            |folder| folder.totals,
        );
        let is_unread = known.is_unread
            || meta.is_dir() && folder.is_none()
            || meta.is_file() && open_quietly(&path).is_err();

        let is_own = !is_offered(whole);
        // The scan looked into the folders, and a file was looked at just now.
        let began = folder.map_or(now, |_| self.began);
        let lock = self.lock_of_part(&path, is_own, known, is_unread);
        let lock = lock.or_else(|| Lock::of_time(totals.changed, began).filter(|_| is_own));

        let mut about = match is_own {
            true => unknown::entry(&path, meta.is_dir()),
            false => whole.entry.clone().into_owned(),
        };
        about.name = format!("{name} from {}", whole.entry.name);
        let source = if is_own {
            Source::Unknown
        } else {
            whole.source
        };
        let bytes = freed(meta, totals.disk, shared, known);
        let id = id_of(meta);
        let new = Finding::new(source, Cow::Owned(about), path, id, bytes, totals.newest);
        let finding = Finding {
            verdict: if is_own {
                Verdict::Review
            } else {
                whole.verdict
            },
            clean: lock.is_none().then_some(Clean::Trash),
            last_change: totals.changed,
            app: whole.app.clone(),
            ..new
        };
        let is_explained =
            meta.is_file() && self.engine.catalog.is_explained_by_name(&finding.path);
        let is_private = folder.is_some_and(|folder| folder.sensitive)
            || known.here.is_some_and(|here| !self.can_open(here));
        Part {
            name,
            cannot_move: lock.as_ref().map(|lock| lock.short),
            needs_look: finding.verdict == Verdict::Review && !is_explained,
            opens: is_own && folder.is_some() && !is_private,
            finding: Finding {
                reason: lock.map(|lock| lock.why),
                ..finding
            },
        }
    }

    /// `is_own` if purgd doesn't offer what it is in.
    fn lock_of_part(
        &self,
        path: &Path,
        is_own: bool,
        known: &Known,
        is_unread: bool,
    ) -> Option<Lock> {
        if is_own && let Some(lock) = unknown::lock(path, &self.engine.catalog) {
            return Some(lock);
        }
        let mut all = known.here.iter().chain(&known.inside);
        match all.find(|finding| finding.verdict.stays()) {
            Some(finding) => {
                let why = format!("This has to stay: {}.", finding.path.display());
                Some(Lock::new(HAS_TO_STAY, why))
            }
            // purgd knows it, but it has no row, such as when a program uses it.
            None if known.here.is_some() => {
                Some(Lock::new("it can't go right now", "It can't go right now."))
            }
            None => self.lock_of_disk(path, is_unread),
        }
    }

    fn known_in(&self, folder: &Path) -> HashMap<OsString, Known<'_>> {
        let mut all: HashMap<OsString, Known> = HashMap::new();
        let place = |path: &Path| -> Option<(OsString, bool)> {
            let mut names = path.strip_prefix(folder).ok()?.iter().map(OsStr::to_owned);
            Some((names.next()?, names.next().is_none()))
        };
        let findings = self.assessment.findings.iter();
        for finding in findings.filter(|finding| finding.source != Source::Unknown) {
            match place(&finding.path) {
                Some((name, true)) => all.entry(name).or_default().here = Some(finding),
                Some((name, false)) => all.entry(name).or_default().inside.push(finding),
                None => {}
            }
        }
        for (name, _) in self.scan.unreadable.iter().filter_map(|path| place(path)) {
            all.entry(name).or_default().is_unread = true;
        }
        all
    }

    /// With the number of this folder in a scan that read all of it: this one, or a new one of only
    /// that folder.
    pub(super) fn with_folder<T>(
        &self,
        path: &Path,
        work: impl FnOnce(&Found, u32) -> Result<T>,
    ) -> Result<T> {
        if let Some(at) = self.scan.find(path) {
            return work(self, at);
        }
        let found = self.engine.look_inside(path)?;
        match found.scan.find(path) {
            Some(at) => work(&found, at),
            None => Err(Failure::new(
                format!("Can't look at {}.", path.display()),
                "Check that it exists and that you are allowed to read it.",
            )),
        }
    }

    /// For each folder of the scan, the one right inside this that it is in.
    fn tops(&self, at: u32) -> Vec<Option<u32>> {
        let mut tops: Vec<Option<u32>> = Vec::with_capacity(self.scan.folders.len());
        for (i, folder) in (0..).zip(&self.scan.folders) {
            tops.push(match folder.parent {
                Some(parent) if parent == at => Some(i),
                parent => parent.and_then(|parent| tops[parent as usize]),
            });
        }
        tops
    }

    /// The space of files that also have names outside of the folder. It isn't free again if only
    /// that folder goes.
    fn shared_with_others(&self, tops: &[Option<u32>]) -> HashMap<u32, u64> {
        let mut shared = HashMap::new();
        for (_, link) in self.scan.links() {
            let mut names = self.scan.folders_of(link).map(|i| tops[i as usize]);
            // It counts in the first.
            if let Some(Some(top)) = names.next()
                && (link.missing > 0 || names.any(|name| name != Some(top)))
            {
                *shared.entry(top).or_default() += link.disk;
            }
        }
        shared
    }

    /// The programs that had something in the folder open, or work there.
    fn in_use_in(&self, tops: &[Option<u32>]) -> HashMap<u32, BTreeSet<String>> {
        let mut in_use: HashMap<u32, BTreeSet<String>> = HashMap::new();
        let folders = self.scan.folders.iter().map(|folder| &folder.id);
        let folders = folders.zip(tops.iter().copied());
        let files = self.scan.open.iter();
        let files = files.map(|(folder, id)| (id, tops[*folder as usize]));
        for (id, top) in folders.chain(files) {
            if let (Some(top), Some(programs)) = (top, self.open.in_use.get(id)) {
                in_use.entry(top).or_default().extend(programs.clone());
            }
        }
        in_use
    }
}
