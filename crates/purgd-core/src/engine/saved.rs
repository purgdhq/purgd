//! A scan in the database, as a list shows it. Nothing in it is trusted: see
//! [`plan`](super::Found::plan).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use super::{Engine, Found, Report, Result, SMALL};
use crate::assess::{About, Assessment, Finding, SameFiles, Source};
use crate::catalog::{Catalog, Clean, Verdict};
use crate::clean::is_same;
use crate::downloads::InUse;
use crate::platform::{FileId, OpenFiles, id_of};
use crate::store::{Action, SavedScan, Status, Store, What};
use crate::walker::Scan;

/// JSON has to be UTF-8, and a name doesn't.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Name {
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
struct Saved {
    began: i64,
    has_copied_folders: bool,
    subvolumes: Vec<Name>,
    pins: Vec<Name>,
    downloads_in_use: Vec<(Name, InUse)>,
    findings: Vec<One>,
    shared: Vec<(Vec<Option<usize>>, u64)>,
    /// The best one, and the paths of the others.
    same: Vec<(One, Vec<Name>)>,
}

#[derive(Serialize, Deserialize)]
struct One {
    path: Name,
    id: FileId,
    is_folder: bool,
    source: Source,
    /// The number of its entry in the catalog, which has what isn't here.
    entry: Option<usize>,
    name: String,
    kind: Option<String>,
    what: String,
    if_removed: String,
    comes_back: bool,
    condition: Option<String>,
    tool_command: Option<String>,
    entry_clean: Clean,
    in_parts: bool,
    of_desktop: bool,
    apart: Option<String>,
    verdict: Verdict,
    reason: Option<String>,
    may_be_duplicate_of: Option<Name>,
    clean: Option<Clean>,
    freed: u64,
    newest: i64,
    last_change: i64,
    shared: u64,
    size_incomplete: bool,
    outer: Option<usize>,
    in_use: BTreeSet<String>,
    is_of_others: bool,
    git_projects: Vec<String>,
}

impl From<&Path> for Name {
    fn from(path: &Path) -> Self {
        match path.to_str() {
            Some(text) => Self::Text(text.to_owned()),
            None => Self::Bytes(path.as_os_str().as_bytes().to_vec()),
        }
    }
}

impl From<Name> for PathBuf {
    fn from(name: Name) -> Self {
        match name {
            Name::Text(text) => text.into(),
            Name::Bytes(bytes) => OsString::from_vec(bytes).into(),
        }
    }
}

impl One {
    fn new(finding: &Finding, outer: Option<usize>, catalog: &Catalog) -> Self {
        let entry = finding.entry.clone().into_owned();
        Self {
            path: (&*finding.path).into(),
            id: finding.id,
            is_folder: matches!(finding.about, Some(About::Folder(_))),
            source: finding.source,
            entry: catalog.number_of(&entry),
            name: entry.name,
            kind: entry.kind,
            what: entry.what,
            if_removed: entry.if_removed,
            comes_back: entry.comes_back,
            condition: entry.condition,
            tool_command: entry.tool_command,
            entry_clean: entry.clean,
            in_parts: entry.in_parts,
            of_desktop: entry.of_desktop,
            apart: finding.apart.clone(),
            verdict: finding.verdict,
            reason: finding.reason.clone(),
            may_be_duplicate_of: finding.may_be_duplicate_of.as_deref().map(Name::from),
            clean: finding.clean,
            freed: finding.freed,
            newest: finding.newest,
            last_change: finding.last_change,
            shared: finding.shared,
            size_incomplete: finding.size_incomplete,
            outer,
            in_use: finding.in_use.clone(),
            is_of_others: finding.is_of_others,
            git_projects: finding.git_projects.clone(),
        }
    }

    fn finding(self, catalog: &Catalog) -> Finding<'static> {
        let entry = self.entry.and_then(|number| catalog.entry(number));
        let mut entry = entry.cloned().unwrap_or_default();
        entry.name = self.name;
        entry.kind = self.kind;
        entry.what = self.what;
        entry.if_removed = self.if_removed;
        entry.comes_back = self.comes_back;
        entry.condition = self.condition;
        entry.tool_command = self.tool_command;
        entry.clean = self.entry_clean;
        entry.in_parts = self.in_parts;
        entry.of_desktop = self.of_desktop;
        let (path, entry) = (self.path.into(), Cow::Owned(entry));
        Finding {
            // Only that it is one: there is no scan with this number.
            about: self.is_folder.then_some(About::Folder(0)),
            apart: self.apart,
            verdict: self.verdict,
            reason: self.reason,
            may_be_duplicate_of: self.may_be_duplicate_of.map(PathBuf::from),
            clean: self.clean,
            last_change: self.last_change,
            shared: self.shared,
            size_incomplete: self.size_incomplete,
            outer: self.outer,
            in_use: self.in_use,
            is_of_others: self.is_of_others,
            git_projects: self.git_projects,
            ..Finding::new(self.source, entry, path, self.id, self.freed, self.newest)
        }
    }
}

/// Whether it is still what the scan saw.
fn is_there(finding: &Finding) -> bool {
    let meta = fs::symlink_metadata(&finding.path);
    meta.is_ok_and(|meta| !meta.is_symlink() && is_same(finding, id_of(&meta)))
}

impl Found<'_> {
    /// Whether this comes from the database, so that nothing was looked at.
    pub(super) fn is_restored(&self) -> bool {
        self.moved.is_some() || self.saved.is_some() && self.scan.folders.is_empty()
    }

    /// Leaves out what was moved or deleted since, here and in the saved scans, so that a list goes
    /// on without a new scan. Only unknown folders that something was taken from are looked at
    /// again, as they changed.
    pub fn take_out(&mut self, actions: &[Action]) {
        let done = actions
            .iter()
            .filter(|action| action.result == Status::Done);
        let done: Vec<_> = done.collect();
        if done.is_empty() {
            return;
        }
        let around = self.leave_out(&done);
        let looked = match around.is_empty() {
            true => None,
            false => self.again(around).ok(),
        };
        let looked = looked.filter(|_| !self.engine.is_stopped());
        self.renew(looked.as_ref());
        let moved = done.iter().filter(|action| action.what == What::Clean);
        let moved: u64 = moved.map(|action| action.bytes).sum();
        self.moved = Some(self.moved.unwrap_or(0) + moved);
        if let Ok(store) = self.engine.store()
            && self
                .take_out_of_saved(&store, &done, looked.as_ref())
                .is_none()
        {
            // The next clean scans again then.
            let _ = store.forget_scans();
        }
    }

    /// `None` if one of them can't be read or saved.
    fn take_out_of_saved(
        &self,
        store: &Store,
        done: &[&Action],
        looked: Option<&Found>,
    ) -> Option<()> {
        for scan in store.saved_scans().ok()? {
            let time = scan.time;
            if scan.knowledge != self.engine.catalog.fingerprint() {
                continue;
            }
            let mut found = self.engine.restored(scan)?;
            found.leave_out(done);
            found.renew(looked);
            store.update_scan(&found.as_saved(time).ok()?).ok()?;
        }
        Some(())
    }

    /// Returns the unknown folders that something was taken from.
    fn leave_out(&mut self, done: &[&Action]) -> BTreeSet<PathBuf> {
        let findings = &mut self.assessment.findings;
        for action in done {
            let place = findings.iter().position(|one| one.path == action.path);
            // Its size is in none around it, apart from that of a copy.
            let outer = match place.map(|i| &findings[i]) {
                Some(copy) if copy.source == Source::Copy => copy
                    .outer
                    .filter(|outer| !findings[*outer].is_main_folder()),
                Some(_) => None,
                None => {
                    let around = findings.iter().enumerate();
                    let around = around.filter(|(_, one)| action.path.starts_with(&one.path));
                    let inner = around.max_by_key(|(_, one)| one.path.as_os_str().len());
                    inner.map(|(i, _)| i)
                }
            };
            if let Some(outer) = outer {
                findings[outer].freed = findings[outer].freed.saturating_sub(action.bytes);
            }
        }
        let gone: HashSet<_> = done.iter().map(|action| &*action.path).collect();
        let is_gone = |one: &Finding| one.path.ancestors().any(|path| gone.contains(path));
        self.assessment.take_out(is_gone);
        let around: HashSet<_> = gone.iter().flat_map(|path| path.ancestors()).collect();
        let findings = self.assessment.findings.iter();
        let changed =
            findings.filter(|one| one.source == Source::Unknown && around.contains(&*one.path));
        changed.map(|one| one.path.clone()).collect()
    }

    /// Takes over how unknown folders are now.
    fn renew(&mut self, looked: Option<&Found>) {
        let Some(looked) = looked else { return };
        let catalog = &self.engine.catalog;
        let is_unknown = |one: &&Finding| one.source == Source::Unknown;
        let now = looked.assessment.findings.iter().filter(is_unknown);
        let now: HashMap<_, _> = now.map(|one| (&*one.path, one)).collect();
        for finding in &mut self.assessment.findings {
            if let Some(now) = now.get(&*finding.path).filter(|_| is_unknown(&&*finding)) {
                *finding = One::new(now, finding.outer, catalog).finding(catalog);
            }
        }
        // The scan locked what changed after it began already.
        self.began = looked.began;
    }

    /// Keeps this for the next clean, and of everything also the totals, to compare with later. Not
    /// a scan that was stopped, and not a look at some places.
    pub fn save(&self, report: &Report) -> Result<()> {
        if self.saved.is_some() || self.engine.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let store = self.engine.store()?;
        store.save_scan(&self.as_saved((self.engine.now)())?)?;
        if self.folder.as_os_str().is_empty() {
            let (_, used) = self.engine.used();
            let (safe, review) = (report.safe.bytes, report.review.bytes);
            store.add_scan(used, safe, review, report.kept_bytes)?;
        }
        Ok(())
    }

    fn as_saved(&self, time: i64) -> Result<SavedScan> {
        Ok(SavedScan {
            folder: self.folder.clone(),
            time,
            knowledge: self.engine.catalog.fingerprint(),
            found: serde_json::to_string(&self.to_save()).map_err(std::io::Error::from)?,
        })
    }

    /// What has to stay and is small is in no list.
    fn to_save(&self) -> Saved {
        let (catalog, assessment) = (&self.engine.catalog, &self.assessment);
        let findings = assessment.findings.iter().enumerate();
        let findings = findings.filter(|(_, finding)| {
            !finding.verdict.stays() || finding.is_main_folder() || finding.freed >= SMALL
        });
        let findings: Vec<_> = findings.collect();
        let places = findings
            .iter()
            .enumerate()
            .map(|(new, (old, _))| (*old, new));
        let places: HashMap<_, _> = places.collect();
        let place = |old: Option<usize>| places.get(&old?).copied();
        let names = |paths: &mut dyn Iterator<Item = &PathBuf>| {
            paths.map(|path| Name::from(&**path)).collect::<Vec<_>>()
        };
        let same = assessment.same.iter().map(|same| {
            let best = One::new(&same.best, None, catalog);
            (best, names(&mut same.others.iter()))
        });
        let shared = assessment.shared();
        let shared =
            shared.map(|(users, bytes)| (users.iter().map(|i| place(*i)).collect(), bytes));
        let in_use = self.downloads_in_use.iter();
        Saved {
            began: self.began,
            has_copied_folders: self.has_copied_folders,
            subvolumes: names(&mut self.scan.subvolumes.iter()),
            pins: names(&mut assessment.pins.iter()),
            downloads_in_use: in_use
                .map(|(path, why)| (Name::from(&**path), why.clone()))
                .collect(),
            findings: findings
                .iter()
                .map(|(_, finding)| One::new(finding, place(finding.outer), catalog))
                .collect(),
            shared: shared.collect(),
            same: same.collect(),
        }
    }
}

impl Engine {
    /// What a scan found, without what is no longer there. `None` if the database was damaged.
    pub(super) fn restored(&self, scan: SavedScan) -> Option<Found<'_>> {
        let saved: Saved = serde_json::from_str(&scan.found).ok()?;
        let paths = |names: Vec<Name>| names.into_iter().map(PathBuf::from);
        let findings = saved.findings.into_iter();
        let findings: Vec<_> = findings.map(|one| one.finding(&self.catalog)).collect();
        let last = findings.len();
        let outer = findings.iter().map(|finding| finding.outer);
        let mut numbers = outer.chain(saved.shared.iter().flat_map(|(users, _)| users.clone()));
        if numbers.any(|i| i.is_some_and(|i| i >= last)) {
            return None;
        }
        let same = saved.same.into_iter().map(|(best, others)| SameFiles {
            best: best.finding(&self.catalog),
            others: paths(others).collect(),
        });
        let mut assessment = Assessment {
            findings,
            same: same.collect(),
            shared: saved.shared.into_iter().collect(),
            pins: paths(saved.pins).collect(),
        };
        assessment.take_out(|finding| !is_there(finding));
        let in_use = saved.downloads_in_use.into_iter();
        let in_use: BTreeMap<_, _> = in_use.map(|(path, why)| (path.into(), why)).collect();
        Some(Found {
            engine: self,
            folder: scan.folder,
            saved: Some(scan.time),
            scan: Scan {
                subvolumes: paths(saved.subvolumes).collect(),
                ..Scan::default()
            },
            began: saved.began,
            bytes: 0,
            assessment,
            open: OpenFiles::default(),
            not_compared: 0,
            has_copied_folders: saved.has_copied_folders,
            downloads_in_use: in_use,
            apps: Vec::new(),
            seconds: 0.0,
            moved: None,
        })
    }
}
