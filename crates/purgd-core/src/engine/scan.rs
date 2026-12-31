//! Looks at everything, or only at some places.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::find::{full_path, slug, starts_with_words};
use super::{Engine, Failure, Found, Result};
use crate::assess::{Assessment, Source, assess};
use crate::copies::{self, LeftOut};
use crate::downloads::{self, InUse, Search};
use crate::dpkg;
use crate::failure::shown;
use crate::hidden::{self, Hidden};
use crate::leftovers::versions::{self, is_pin, is_version, old_versions};
use crate::leftovers::{self, Places};
use crate::names::tell_apart;
use crate::platform::{Home, MountKind, OpenFiles, mount_holding};
use crate::unknown::{Lock, Rows, Show};
use crate::walker::{Scan, Walk, user_homes};

#[derive(Clone, Copy, Debug)]
pub enum Progress {
    Scanning {
        bytes: u64,
        files: u64,
    },
    /// With what was scanned.
    Explaining {
        bytes: u64,
        seconds: f64,
    },
}

/// Some paths to look at, instead of everything.
struct Area {
    items: BTreeSet<PathBuf>,
    /// What else they are judged by.
    around: BTreeSet<PathBuf>,
    /// What names versions of tools, if a scan of everything found it.
    pins: Option<BTreeSet<PathBuf>>,
}

impl Area {
    fn covers(&self, path: &Path) -> bool {
        path.ancestors().any(|path| self.items.contains(path))
    }
}

impl Engine {
    /// Everything on the drives of the system and the home. If this was stopped early, sizes are
    /// too low.
    pub fn scan(&self, progress: &(dyn Fn(Progress) + Sync)) -> Result<Found<'_>> {
        self.look(None, Show::Everything, progress)
    }

    pub fn scan_folder(
        &self,
        folder: &Path,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<Found<'_>> {
        let folder = self.real_path(folder)?;
        if !folder.is_dir() {
            let error = format!("{} is not a folder.", shown(&folder, &self.home.path));
            return Err(Failure::new(error, "Name the folder that it is in."));
        }
        let items = [folder.clone()].into();
        let mut found = self.look_at(items, None, Show::Inside(&folder), progress)?;
        found.folder = folder;
        Ok(found)
    }

    /// Looks again at every place where the newest scan of this folder, or of everything, found
    /// something. `None` if there is none from the last day, made with the same rules and purgd.
    pub fn saved(&self, folder: Option<&Path>) -> Result<Option<Found<'_>>> {
        let folder = folder.map(|folder| self.real_path(folder)).transpose()?;
        let folder = folder.unwrap_or_default();
        let knowledge = self.catalog.fingerprint();
        let Some(saved) = self.store()?.saved_scan(&folder, (self.now)(), knowledge)? else {
            return Ok(None);
        };
        let (pins, items): (BTreeSet<_>, BTreeSet<_>) = saved
            .items
            .into_iter()
            .partition(|item| is_pin(item) && !item.is_dir());
        // Inside something that has a row, only that row was saved. Then all of it counts.
        let is_in_row = items.iter().any(|item| folder.starts_with(item));
        let items = items.into_iter().filter(|item| item.starts_with(&folder));
        let items = items.chain(is_in_row.then(|| folder.clone())).collect();
        let show = match folder.as_os_str().is_empty() {
            true => Show::Everything,
            false => Show::Inside(&folder),
        };
        let mut found = self.look_at(items, Some(pins), show, &|_| {})?;
        (found.folder, found.saved) = (folder, Some(saved.time));
        found.hidden = saved.hidden;
        found.no_row = (saved.folder == found.folder).then_some(saved.no_row);
        Ok(Some(found))
    }

    /// Looks at only what this text means, if that is clear without a scan: a path, or something
    /// that is at the same place for everyone.
    pub fn known(&self, text: &str) -> Result<Option<Found<'_>>> {
        let path = self.path_of(text)?.or_else(|| self.known_place(text));
        let Some(path) = path else {
            return Ok(None);
        };
        // Alone it isn't clear whether something needs it.
        if is_version(&self.catalog, &path)
            && let Some(found) = self.saved(Some(&path))?
            && let mut findings = found.assessment.findings.iter()
            && findings.any(|one| one.source == Source::Version && one.path == path)
        {
            return Ok(Some(found));
        }
        self.look_inside(&path).map(Some)
    }

    pub(super) fn look_inside(&self, path: &Path) -> Result<Found<'_>> {
        let path = [path.to_owned()].into();
        self.look_at(BTreeSet::clone(&path), None, Show::Itself(&path), &|_| {})
    }

    /// `None` if this is a name. Fails with a reason if purgd doesn't look there.
    pub fn path_of(&self, text: &str) -> Result<Option<PathBuf>> {
        let is_path =
            text.starts_with(['/', '~', '.']) || text.contains('/') && !text.contains(':');
        match is_path {
            true => Ok(Some(self.real_path(&full_path(text, &self.home.path)?)?)),
            false => Ok(None),
        }
    }

    fn known_place(&self, text: &str) -> Option<PathBuf> {
        let known = self.catalog.known();
        let known = known.filter(|(_, path)| fs::symlink_metadata(path).is_ok());
        let known: Vec<_> = known
            .map(|(entry, path)| (slug(&entry.name), path))
            .collect();
        let is_exact = |id: &str| id == text;
        for test in [&is_exact as &dyn Fn(&str) -> bool, &|id| {
            starts_with_words(id, text)
        }] {
            let mut found = known.iter().filter(|(id, _)| test(id));
            if let Some((_, path)) = found.next() {
                return found.next().is_none().then(|| path.clone());
            }
        }
        None
    }

    /// Fails with a reason if purgd doesn't look there.
    fn real_path(&self, path: &Path) -> Result<PathBuf> {
        let mut full = PathBuf::new();
        for part in std::path::absolute(path)?.components() {
            match part {
                Component::ParentDir => drop(full.pop()),
                part => full.push(part),
            }
        }
        // Before anything there is touched, as a dead server would hang.
        if let Some(failure) = self.not_scanned(&full) {
            return Err(failure);
        }
        let named = shown(&full, &self.home.path);
        match fs::canonicalize(&full) {
            Ok(real) if real == full => Ok(full),
            Ok(real) => {
                let error = format!("{named} goes through a link.");
                let next = format!(
                    "Use the real path instead: {}",
                    shown(&real, &self.home.path)
                );
                Err(Failure::new(error, next))
            }
            Err(error) => {
                let next = "Check that it exists and that you are allowed to read it.";
                Err(Failure::new(
                    format!("Can't look at {named}: {error}."),
                    next,
                ))
            }
        }
    }

    /// Why purgd doesn't scan this path, if that is because of its drive.
    fn not_scanned(&self, path: &Path) -> Option<Failure> {
        let mount = mount_holding(&self.mounts, path)?;
        let home = mount_holding(&self.mounts, &self.home.path);
        let is_home = home.is_some_and(|home| home.id == mount.id);
        let named = shown(path, &self.home.path);
        let kind = match mount.kind {
            MountKind::Network => "a network drive",
            MountKind::External if !is_home => "a separate drive",
            MountKind::Container if !is_home => "a drive of a container or an app",
            MountKind::Virtual if !is_home => "something other than a disk",
            _ => {
                let other = mount.duplicate_of.as_ref().filter(|_| !is_home)?;
                let error = format!("{named} is also somewhere else, and purgd looks there.");
                let next = format!("It is what is in {}.", shown(other, &self.home.path));
                return Some(Failure::new(error, next));
            }
        };
        Some(Failure::new(
            format!("{named} is on {kind} that purgd doesn't scan."),
            "It only scans the drives that your system and your home folder are on.",
        ))
    }

    pub(super) fn look_at(
        &self,
        items: BTreeSet<PathBuf>,
        pins: Option<BTreeSet<PathBuf>>,
        show: Show,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<Found<'_>> {
        let around = items.iter().flat_map(|item| self.catalog.around(item));
        let mut area = Area {
            around: around.collect(),
            items,
            pins,
        };
        loop {
            let found = self.look(Some(&area), show, progress)?;
            let findings = found.assessment.findings.iter();
            let elsewhere = findings.flat_map(|finding| &finding.elsewhere);
            let missing =
                elsewhere.filter(|path| !area.covers(path) && !area.around.contains(*path));
            let missing: Vec<_> = missing.cloned().collect();
            if missing.is_empty() || self.stop.load(Ordering::Relaxed) {
                return Ok(found);
            }
            area.around.extend(missing);
        }
    }

    fn look(
        &self,
        area: Option<&Area>,
        show: Show,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<Found<'_>> {
        let roots = self.paths_to_scan()?;
        let open = OpenFiles::current()?;
        let (start, began) = (Instant::now(), (self.clock)());
        let mut homes = user_homes(&self.mounts);
        homes.push(self.home.clone());
        let mut scan = self.walk(area, &roots, &homes, &open, progress);
        // Only a scan of everything can tell what is missing.
        let hidden = match area {
            None => hidden::explain(&scan, &open, &self.mounts, &self.root, self.space),
            Some(_) => Hidden::default(),
        };
        let is_wanted = |path: &Path| area.is_none_or(|area| area.covers(path));
        let wanted = tops(&scan).filter(|(path, _)| is_wanted(path));
        let bytes = wanted.map(|(_, bytes)| bytes).sum();
        let seconds = start.elapsed().as_secs_f64();
        progress(Progress::Explaining { bytes, seconds });

        // In tests, never the real ones.
        homes.retain(|home| home.path.starts_with(&self.root));
        let pins = match area {
            None => Some(versions::pins(&scan, &self.catalog)),
            Some(area) => area.pins.clone(),
        };
        let rows = self.rows(&mut scan, show, bytes, pins.as_ref());
        let (mut assessment, left_out, mut downloads_in_use) =
            self.assess(&scan, &open, &homes, &rows);
        assessment.pins = pins.unwrap_or_default();
        lock_what_changed(&mut assessment, began);
        let smaller = leave_out(&mut assessment, show, bytes, is_wanted);
        tell_apart(&mut assessment.findings, &self.home.path);
        downloads_in_use.retain(|path, _| is_wanted(path));
        let not_compared = left_out.not_compared.into_iter();
        let not_compared = not_compared.filter(|(folder, _)| is_wanted(&scan.path(*folder)));
        let not_compared = not_compared.map(|(_, files)| files).sum();
        Ok(Found {
            engine: self,
            folder: PathBuf::new(),
            saved: None,
            scan,
            began,
            bytes,
            assessment,
            smaller,
            no_row: None,
            open,
            hidden,
            not_compared,
            has_copied_folders: left_out.has_folders,
            downloads_in_use,
            apps: Vec::new(),
            seconds,
        })
    }

    fn walk(
        &self,
        area: Option<&Area>,
        roots: &[PathBuf],
        homes: &[Home],
        open: &OpenFiles,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Scan {
        let only: Option<BTreeSet<_>> =
            area.map(|area| area.items.union(&area.around).cloned().collect());
        let noted: Vec<_> = self.catalog.copy_places().map(|(_, path)| path).collect();
        Walk {
            roots,
            only: only.as_ref(),
            mounts: &self.mounts,
            homes,
            noted: &noted,
            open: &open.in_use,
            stop: &self.stop,
            progress: &|totals| {
                let (bytes, files) = (totals.disk, totals.files);
                progress(Progress::Scanning { bytes, files });
            },
        }
        .run()
    }

    /// `bytes` is all that was looked at.
    fn rows(
        &self,
        scan: &mut Scan,
        show: Show,
        bytes: u64,
        pins: Option<&BTreeSet<PathBuf>>,
    ) -> Rows {
        let mut rows = Rows::of(scan, &self.catalog, show, &|disk| is_large(disk, bytes));
        if let Some(pins) = pins {
            let old = old_versions(&self.catalog, pins).into_iter();
            let old = old.filter_map(|(path, entry)| Some((scan.find(&path)?, entry)));
            rows.versions = old.collect();
        }
        rows
    }

    fn paths_to_scan(&self) -> Result<Vec<PathBuf>> {
        let home = mount_holding(&self.mounts, &self.home.path);
        if home.is_some_and(|mount| mount.kind == MountKind::Network)
            && let Some(failure) = self.not_scanned(&self.home.path)
        {
            return Err(failure);
        }
        let mut paths: Vec<_> = self.roots().iter().map(|m| m.mount_point.clone()).collect();
        if home.is_none_or(|mount| mount.kind != MountKind::Root) {
            paths.push(self.home.path.clone());
        }
        Ok(paths)
    }

    /// What the catalog knows, then what needs a closer look.
    fn assess(
        &self,
        scan: &Scan,
        open: &OpenFiles,
        homes: &[Home],
        rows: &Rows,
    ) -> (Assessment<'_>, LeftOut, BTreeMap<PathBuf, InUse>) {
        let catalog = &self.catalog;
        let mut assessment = assess(rows, scan, catalog, open);
        let places = Places {
            root: &self.root,
            home: &self.home,
            homes,
            mounts: &self.mounts,
        };
        leftovers::name_apps(&places, &mut assessment.findings);
        let dpkg = dpkg::Status::read(&self.root);
        let snaps = leftovers::old_snaps(&places, scan, catalog, open);
        let runtimes = leftovers::unused_runtimes(&places, scan, catalog);
        let kernels = leftovers::old_kernels(&places, scan, catalog, &dpkg);
        let all = [snaps, runtimes, kernels].into_iter().flatten();
        assessment.findings.extend(all);
        let search = Search {
            places: &places,
            scan,
            catalog,
            open,
            dpkg: &dpkg,
            now: (self.now)(),
            stop: &self.stop,
        };
        let mut left_out = copies::add(&search, &mut assessment.findings, copies::MOST_TIME);
        assessment.same = std::mem::take(&mut left_out.same);
        let in_use = downloads::add(&search, &mut assessment.findings);
        (assessment, left_out, in_use)
    }
}

/// What purgd doesn't know stays if it changed after the scan `began`.
fn lock_what_changed(assessment: &mut Assessment, began: i64) {
    for finding in &mut assessment.findings {
        if finding.source == Source::Unknown
            && let Some(lock) = Lock::of_time(finding.last_change, began)
        {
            finding.clean = None;
            finding.reason.get_or_insert(lock.why);
        }
    }
}

/// Only what is wanted gets a row, and what purgd doesn't know only if it is large. Returns how
/// many were too small.
fn leave_out(
    assessment: &mut Assessment,
    show: Show,
    bytes: u64,
    is_wanted: impl Fn(&Path) -> bool,
) -> usize {
    let is_named = matches!(show, Show::Itself(_));
    let mut smaller = 0;
    assessment.arrange(|finding| {
        let is_small =
            finding.source == Source::Unknown && !is_named && !is_large(finding.freed, bytes);
        let is_wanted = is_wanted(&finding.path);
        smaller += usize::from(is_small && is_wanted && finding.freed > 0);
        is_wanted && !is_small
    });
    smaller
}

/// From 1 % of all that was looked at, something gets a row although purgd doesn't know it.
pub(super) fn is_large(bytes: u64, all: u64) -> bool {
    bytes > 0 && bytes >= all / 100
}

/// What was read whole, without counting what is inside twice.
fn tops(scan: &Scan) -> impl Iterator<Item = (PathBuf, u64)> {
    let is_whole = |i: u32| !scan.passed.contains(&i);
    let folders = (0..).zip(&scan.folders);
    let tops =
        folders.filter(move |(i, folder)| is_whole(*i) && !folder.parent.is_some_and(is_whole));
    tops.map(|(i, folder)| (scan.path(i), folder.totals.disk))
}
