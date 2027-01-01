//! Nothing is read from the disk here: this only judges what the scan found.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{iter, mem};

use serde::{Deserialize, Serialize};

use crate::apps::Leaving;
use crate::builds::{self, is_built};
use crate::catalog::{Catalog, Clean, Entry, PRIVATE, System, Verdict};
use crate::failure::shown;
use crate::leftovers::replaced::programs_of;
use crate::platform::{FileId, OpenFiles};
use crate::unknown;
pub use crate::unknown::Rows;
use crate::walker::{DAY, Scan, Totals};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum About {
    Folder(u32),
    /// Smaller files are not found on their own.
    File(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Source {
    BuiltIn,
    UserRule,
    Build,
    Leftover,
    /// An older version of a tool, inside a folder that has to stay.
    Version,
    Download,
    /// Another file that stays looks the same.
    Copy,
    /// No entry is about it. It has a row because it takes space.
    Unknown,
    /// An app itself, which its package tool removes.
    App,
    /// A file of an app that no tool installed, so it goes to the Trash.
    AppFile,
    /// What an app that goes keeps in the home, and no entry offers.
    OfApp,
}

/// In JSON only what helps a person decide.
#[derive(Debug, Serialize)]
pub struct Finding<'a> {
    /// `None` for leftovers and downloads.
    #[serde(skip)]
    pub about: Option<About>,
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    #[serde(skip)]
    pub id: FileId,
    #[serde(skip)]
    pub source: Source,
    #[serde(flatten)]
    pub entry: Cow<'a, Entry>,
    /// The end of its name, if that tells it apart from others or says which project it is in.
    #[serde(skip)]
    pub apart: Option<String>,
    /// Can be stricter than the entry's. Then `reason` says why.
    #[serde(skip)]
    pub verdict: Verdict,
    /// Why it can't be cleaned, or not without a look.
    pub reason: Option<String>,
    /// The one in the best place, or for that one the next. Only parts of the two were compared.
    #[serde(serialize_with = "crate::lossy_or_none")]
    pub may_be_duplicate_of: Option<PathBuf>,
    /// `None` if it must not be cleaned.
    #[serde(skip)]
    pub clean: Option<Clean>,
    /// If only this is cleaned, and not the findings inside it.
    #[serde(rename = "bytes")]
    pub freed: u64,
    #[serde(rename = "changed")]
    pub newest: i64,
    /// See [`Totals::changed`].
    #[serde(skip)]
    pub last_change: i64,
    /// Space of files that also have names outside this finding, so it stays.
    #[serde(rename = "shared_bytes")]
    pub shared: u64,
    pub size_incomplete: bool,
    #[serde(skip)]
    pub outer: Option<usize>,
    /// Folders somewhere else that its size is about too.
    #[serde(skip)]
    pub elsewhere: Vec<PathBuf>,
    /// What the tool of the system is told to remove: paths, packages or runtimes.
    #[serde(skip)]
    pub parts: Vec<String>,
    /// Some of it was made by other users, or by the system.
    #[serde(skip)]
    pub is_of_others: bool,
    /// Git projects inside what a build tool made, by their path in it. They go along.
    #[serde(skip)]
    pub git_projects: Vec<String>,
    /// Programs that have something in it open, or work there. That was during the scan, so
    /// cleaning has to check every file again.
    #[serde(skip)]
    pub in_use: BTreeSet<String>,
    /// The app that this is, or that it belongs to. Only if that goes.
    #[serde(skip)]
    pub app: Option<Arc<Leaving>>,
}

/// Files that look the same. Of each set, one always stays: see safety rule 3.
pub struct SameFiles {
    /// The one in the best place. It isn't in the findings as a copy.
    pub best: Finding<'static>,
    /// The others, each with a finding.
    pub others: Vec<PathBuf>,
}

impl SameFiles {
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Path> {
        iter::once(&self.best.path)
            .chain(&self.others)
            .map(|path| &**path)
    }
}

pub struct Assessment<'a> {
    /// Outer ones before those inside them.
    pub findings: Vec<Finding<'a>>,
    pub(crate) same: Vec<SameFiles>,
    pub(crate) shared: Shared,
    /// The files that say which versions of tools are needed.
    pub(crate) pins: BTreeSet<PathBuf>,
}

/// By the findings that have a name of the file. `None` is for names outside of all, or not found.
pub(crate) type Shared = HashMap<Vec<Option<usize>>, u64>;

struct Assessor<'a, 's> {
    scan: &'s Scan,
    catalog: &'a Catalog,
    rows: &'s Rows,
    projects: HashMap<u32, &'s [&'static str]>,
    findings: Vec<Finding<'a>>,
}

/// The `rows` are for what no entry is about.
pub fn assess<'a>(
    rows: &Rows,
    scan: &Scan,
    catalog: &'a Catalog,
    open: &OpenFiles,
) -> Assessment<'a> {
    let projects = scan.projects.iter().map(|p| (p.folder, &*p.markers));
    let mut assessor = Assessor {
        scan,
        catalog,
        rows,
        projects: projects.collect(),
        findings: Vec::new(),
    };
    let mut around: Vec<Option<usize>> = Vec::with_capacity(scan.folders.len());
    for (i, folder) in (0..).zip(&scan.folders) {
        let outer = folder.parent.and_then(|parent| around[parent as usize]);
        let found = assessor.look_at(About::Folder(i), folder.totals, outer);
        around.push(found);
        let is_incomplete = scan.incomplete.contains(&i);
        assessor.add_use(found, open.in_use.get(&folder.id), is_incomplete);
        if rows.versions.contains_key(&i) {
            let running = programs_of(catalog, &scan.path(i), open);
            assessor.add_use(found, Some(&running), false);
        }
    }
    for (i, file) in scan.large_files.iter().enumerate() {
        let totals = Totals {
            disk: file.disk,
            newest: file.modified,
            changed: file.changed,
            ..Totals::default()
        };
        let outer = around[file.folder as usize];
        let found = assessor.look_at(About::File(i), totals, outer);
        assessor.add_use(found, open.in_use.get(&file.id), false);
    }
    for (folder, id) in &scan.open {
        assessor.add_use(around[*folder as usize], open.in_use.get(id), false);
    }
    assessor.add_git_projects(&around);
    let shared = assessor.share(&around);
    assessor.keep_what_is_inside();
    let findings = assessor.findings;
    Assessment {
        findings,
        same: Vec::new(),
        shared,
        pins: BTreeSet::new(),
    }
}

impl<'a> Finding<'a> {
    /// One that a scan of the folders alone doesn't find.
    pub(crate) fn new(
        source: Source,
        entry: Cow<'a, Entry>,
        path: PathBuf,
        id: FileId,
        freed: u64,
        newest: i64,
    ) -> Self {
        Self {
            about: None,
            path,
            id,
            source,
            verdict: entry.verdict(),
            clean: Some(entry.clean),
            entry,
            apart: None,
            reason: None,
            may_be_duplicate_of: None,
            freed,
            newest,
            last_change: 0,
            shared: 0,
            size_incomplete: false,
            outer: None,
            elsewhere: Vec::new(),
            parts: Vec::new(),
            is_of_others: false,
            git_projects: Vec::new(),
            in_use: BTreeSet::new(),
            app: None,
        }
    }

    /// One of the user's own folders, such as Documents. What is inside goes one by one.
    pub(crate) fn is_main_folder(&self) -> bool {
        self.source == Source::BuiltIn && self.entry.is_main_folder()
    }

    /// Then only a tool of the system can remove it, for good.
    pub fn system(&self) -> Option<System> {
        match self.entry.clean {
            Clean::System(system) => Some(system),
            _ => None,
        }
    }

    /// Whether its tool can remove it here.
    pub fn goes_for_good(&self) -> bool {
        matches!(self.clean, Some(Clean::System(_)))
    }

    /// Without the catalog that it comes from.
    fn to_owned(&self) -> Finding<'static> {
        let (entry, path) = (self.entry.clone().into_owned(), self.path.clone());
        let (id, freed, newest) = (self.id, self.freed, self.newest);
        Finding {
            clean: self.clean,
            ..Finding::new(self.source, Cow::Owned(entry), path, id, freed, newest)
        }
    }

    pub fn needs_password(&self) -> bool {
        self.goes_for_good() && self.system().is_some_and(System::needs_password)
    }

    /// Its name without the end that tells it apart.
    pub fn plain_name(&self) -> &str {
        let end = self.apart.as_deref();
        let name = end.and_then(|end| {
            let name = self.entry.name.strip_suffix(')')?;
            name.strip_suffix(end)?.strip_suffix(" (")
        });
        name.unwrap_or(&self.entry.name)
    }

    /// Its name in a group, which says what it is: of what was built only the project.
    pub fn name_in_group(&self) -> &str {
        self.project().unwrap_or(&self.entry.name)
    }

    /// Of what was built: "harbor", or as much of its place as tells it apart.
    pub(crate) fn project(&self) -> Option<&str> {
        let apart = self.apart.as_deref();
        apart.filter(|_| self.source == Source::Build)
    }

    /// Made by a build tool in the folder of a project, and not that folder itself.
    pub(crate) fn is_in_project(&self) -> bool {
        self.source == Source::Build && self.path.file_name().is_some_and(is_built)
    }

    /// The place in every list: the largest first. The path decides between equal ones, as each
    /// filesystem lists its files in another order.
    pub fn place(&self) -> (Reverse<u64>, &Path) {
        (Reverse(self.freed), &self.path)
    }
}

impl Assessment<'_> {
    /// Leaves out what is not `wanted`, and sorts the others by path. Several threads read the
    /// folders, so without this the order is another one each time. Outer ones stay before those
    /// inside them.
    pub(crate) fn arrange(&mut self, mut wanted: impl FnMut(&Finding) -> bool) {
        let mut findings: Vec<_> = mem::take(&mut self.findings)
            .into_iter()
            .enumerate()
            .collect();
        let mut places = vec![None; findings.len()];
        findings.retain(|(_, finding)| wanted(finding));
        findings.sort_by(|(_, one), (_, other)| one.path.cmp(&other.path));
        for (new, (old, _)) in findings.iter().enumerate() {
            places[*old] = Some(new);
        }
        self.findings = findings.into_iter().map(|(_, finding)| finding).collect();
        for finding in &mut self.findings {
            finding.outer = finding.outer.and_then(|outer| places[outer]);
        }
        for (names, bytes) in mem::take(&mut self.shared) {
            let names = names.into_iter().map(|name| places[name?]);
            let mut names: Vec<_> = names.collect();
            names.sort_unstable();
            names.dedup();
            *self.shared.entry(names).or_default() += bytes;
        }
    }

    /// Leaves out what `is_gone`. If that was the best one of the same files, the next one takes its
    /// place. The last one of them is no copy any more.
    pub(crate) fn take_out(&mut self, is_gone: impl Fn(&Finding) -> bool) {
        let copies = self.findings.iter().enumerate();
        let copies = copies.filter(|(_, one)| one.source == Source::Copy && !is_gone(one));
        let copies: HashMap<_, _> = copies.map(|(i, copy)| (copy.path.clone(), i)).collect();
        let mut best = HashSet::new();
        for mut same in mem::take(&mut self.same) {
            same.others.retain(|path| copies.contains_key(path));
            if same.others.is_empty() {
                continue;
            }
            if is_gone(&same.best) {
                let i = copies[&same.others.remove(0)];
                same.best = self.findings[i].to_owned();
                best.insert(same.best.path.clone());
                if let Some(outer) = self.findings[i].outer.map(|i| &mut self.findings[i])
                    && outer.is_main_folder()
                {
                    outer.freed += same.best.freed;
                }
            }
            same.best.may_be_duplicate_of = same.others.first().cloned();
            for path in &same.others {
                self.findings[copies[path]].may_be_duplicate_of = Some(same.best.path.clone());
            }
            if !same.others.is_empty() {
                self.same.push(same);
            }
        }
        self.arrange(|one| {
            let is_best = one.source == Source::Copy && best.contains(&one.path);
            !is_best && !is_gone(one)
        });
    }

    /// A file with several names only counts if all of them are in the selection.
    pub fn freed(&self, selection: impl IntoIterator<Item = usize>) -> u64 {
        let selection: HashSet<_> = selection.into_iter().map(Some).collect();
        let alone = selection.iter().flatten().map(|i| self.findings[*i].freed);
        let shared = self.shared.iter();
        let shared = shared.filter(|(names, _)| names.iter().all(|name| selection.contains(name)));
        alone.chain(shared.map(|(_, bytes)| *bytes)).sum()
    }

    /// The space of files with several names, each with the findings that these are in. `None` is
    /// for names outside of all.
    pub(crate) fn shared(&self) -> impl Iterator<Item = (&[Option<usize>], u64)> {
        self.shared.iter().map(|(names, bytes)| (&**names, *bytes))
    }

    /// `None` if the other names are outside of all findings.
    pub fn shared_with(&self, finding: usize) -> Vec<Option<usize>> {
        let mut others = HashMap::new();
        let shared = self.shared.iter();
        for (names, bytes) in shared.filter(|(names, _)| names.contains(&Some(finding))) {
            for name in names {
                *others.entry(*name).or_default() += bytes;
            }
        }
        others.remove(&Some(finding));
        let mut others: Vec<(_, u64)> = others.into_iter().collect();
        let path = |i: usize| &self.findings[i].path;
        others.sort_by_key(|(name, bytes)| (Reverse(*bytes), name.map(path)));
        others.into_iter().map(|(name, _)| name).collect()
    }
}

impl<'a> Assessor<'a, '_> {
    /// Returns the innermost finding that it is in.
    fn look_at(&mut self, about: About, totals: Totals, outer: Option<usize>) -> Option<usize> {
        let known = self.identify(about, totals, outer);
        let Some((path, source, entry)) = known.or_else(|| self.unknown(about, outer)) else {
            return outer;
        };
        if let Some(outer) = outer {
            let outer = &mut self.findings[outer];
            outer.freed = outer.freed.saturating_sub(totals.disk);
        }
        let id = match about {
            About::Folder(i) => self.scan.folders[i as usize].id,
            About::File(i) => self.scan.large_files[i].id,
        };
        self.findings.push(Finding {
            about: Some(about),
            outer,
            // Not known before what is inside.
            clean: None,
            last_change: totals.changed,
            ..Finding::new(source, entry, path, id, totals.disk, totals.newest)
        });
        Some(self.findings.len() - 1)
    }

    /// Inside something known it would only be a part of that. What is around the home says nothing
    /// about the user's own files.
    fn unknown(
        &self,
        about: About,
        outer: Option<usize>,
    ) -> Option<(PathBuf, Source, Cow<'a, Entry>)> {
        let is_part = outer.is_some_and(|outer| {
            let outer = &self.findings[outer];
            let is_opened = outer.verdict.stays() || outer.is_main_folder();
            let is_around_home = self.catalog.home.starts_with(&outer.path);
            !(self.rows.in_what_stays && is_opened || is_around_home)
        });
        if is_part || !self.rows.about.contains(&about) {
            return None;
        }
        let path = self.path(about);
        let is_folder = matches!(about, About::Folder(_));
        let entry = unknown::entry(&path, is_folder);
        Some((path, Source::Unknown, Cow::Owned(entry)))
    }

    fn path(&self, about: About) -> PathBuf {
        match about {
            About::Folder(i) => self.scan.path(i),
            About::File(i) => self.scan.large_files[i].path.clone(),
        }
    }

    fn identify(
        &self,
        about: About,
        totals: Totals,
        outer: Option<usize>,
    ) -> Option<(PathBuf, Source, Cow<'a, Entry>)> {
        let scan = self.scan;
        if let About::Folder(i) = about
            && let Some(entry) = self.rows.versions.get(&i)
        {
            return Some((scan.path(i), Source::Version, Cow::Owned(entry.clone())));
        }
        let (name, parent, is_sensitive) = match about {
            About::Folder(i) => {
                let folder = &scan.folders[i as usize];
                (Path::new(&folder.name), folder.parent, folder.sensitive)
            }
            About::File(i) => {
                let file = &scan.large_files[i];
                (&*file.path, Some(file.folder), false)
            }
        };
        if let About::Folder(i) = about
            && let Some(found) = self.of_app(i, is_sensitive)
        {
            return Some(found);
        }
        let name = name.file_name()?;
        // What a build tool put into its own output isn't a project.
        let is_built = outer.is_some_and(|outer| self.findings[outer].source == Source::Build);
        let build = match about {
            About::Folder(i) if !is_built => self.build_output(i, parent, name),
            _ => None,
        };
        if !is_sensitive && build.is_none() && !self.catalog.has_name(name) {
            return None;
        }

        let path = self.path(about);
        let found = self.catalog.find_if(&path, &|entry, up| {
            let totals = match up {
                0 => Some(totals),
                _ => self.totals_above(parent, up - 1),
            };
            // On another filesystem it is not known, and then the rule counts.
            totals.is_none_or(|totals| self.applies(entry, totals))
        });
        let is_covered = found.is_some();
        let is_of_app = outer.is_some_and(|outer| self.findings[outer].source == Source::OfApp);
        let found = found.filter(|found| {
            let verdict = found.entry.verdict();
            found.folder == path
                // The walker also recognises these behind a symlink or a mount.
                && (!is_sensitive || verdict == Verdict::Protected)
                // What only has to stay for the app goes along with it.
                && (!is_of_app || !verdict.stays() || self.catalog.kept_from_app(&path).is_some())
        });
        if let Some(found) = found {
            let source = if found.is_user_rule {
                Source::UserRule
            } else {
                Source::BuiltIn
            };
            let entry = found.entry.named_for(&path);
            return Some((path, source, entry));
        }
        // The profile of a browser goes along with what it is in.
        if is_sensitive && !(is_of_app && self.catalog.has_profile(&path)) {
            return Some((path, Source::BuiltIn, Cow::Borrowed(&*PRIVATE)));
        }
        let entry = build.filter(|_| !is_covered)?;
        Some((path, Source::Build, Cow::Borrowed(entry)))
    }

    /// A folder of an app that goes, unless it has to stay or is offered anyway.
    fn of_app(&self, folder: u32, is_sensitive: bool) -> Option<(PathBuf, Source, Cow<'a, Entry>)> {
        let entry = self.rows.of_apps.get(&folder)?;
        let path = self.scan.path(folder);
        let known = self.catalog.find(&path);
        let known = known.filter(|found| found.folder == path);
        let is_offered = known.is_some_and(|found| !found.entry.verdict().stays());
        let stays = is_offered
            || self.catalog.kept_from_app(&path).is_some()
            || is_sensitive && !self.catalog.has_profile(&path);
        (!stays).then(|| (path, Source::OfApp, Cow::Owned(entry.clone())))
    }

    /// Nothing has to be true for a folder to be protected.
    fn applies(&self, entry: &Entry, totals: Totals) -> bool {
        let age = (self.scan.started - totals.newest) / DAY;
        let is_old = entry
            .older_than_days
            .is_none_or(|days| age >= days.0.into());
        let is_large = entry.larger_than.is_none_or(|size| totals.disk > size.0);
        entry.verdict() == Verdict::Protected || is_old && is_large
    }

    fn totals_above(&self, folder: Option<u32>, up: usize) -> Option<Totals> {
        let folder = &self.scan.folders[folder? as usize];
        match up {
            0 => Some(folder.totals),
            _ => self.totals_above(folder.parent, up - 1),
        }
    }

    fn build_output(&self, i: u32, parent: Option<u32>, name: &OsStr) -> Option<&'static Entry> {
        let marks = |folder| self.projects.get(&folder).copied().unwrap_or_default();
        let around = parent.map(marks).unwrap_or_default();
        builds::made(name, marks(i), around, || self.scan.path(i), self.catalog)
    }

    fn add_use(
        &mut self,
        mut finding: Option<usize>,
        programs: Option<&BTreeSet<String>>,
        is_incomplete: bool,
    ) {
        while let Some(i) = finding {
            let found = &mut self.findings[i];
            found.in_use.extend(programs.into_iter().flatten().cloned());
            found.size_incomplete |= is_incomplete;
            finding = found.outer;
        }
    }

    fn add_git_projects(&mut self, around: &[Option<usize>]) {
        let projects = self.scan.projects.iter();
        for project in projects.filter(|project| project.markers.contains(&".git")) {
            let mut outer = around[project.folder as usize];
            while let Some(i) = outer {
                let found = &mut self.findings[i];
                if found.source == Source::Build {
                    let path = self.scan.path(project.folder);
                    let inside = path.strip_prefix(&found.path).ok();
                    // It can also be the build folder itself, if that is in a project.
                    let inside = inside.filter(|inside| !inside.as_os_str().is_empty());
                    let name = inside.map(|inside| inside.to_string_lossy().into_owned());
                    found.git_projects.extend(name);
                }
                outer = found.outer;
            }
        }
        // Several threads read the folders.
        for finding in &mut self.findings {
            finding.git_projects.sort_unstable();
        }
    }

    fn share(&mut self, around: &[Option<usize>]) -> Shared {
        let files = self.findings.iter().enumerate();
        let files = files.filter_map(|(i, found)| match found.about {
            Some(About::File(file)) => Some((self.scan.large_files[file].id, i)),
            _ => None,
        });
        let files: HashMap<_, _> = files.collect();
        let mut shared = Shared::new();
        for (id, link) in self.scan.links() {
            let folders = self.scan.folders_of(link);
            let mut names: Vec<_> = folders.map(|folder| around[folder as usize]).collect();
            // A large file that is a finding itself is listed by its first name.
            names[0] = files.get(&id).copied().or(names[0]);
            let holder = names[0];
            names.extend((link.missing > 0).then_some(None));
            names.sort_unstable();
            names.dedup();
            if names.len() == 1 && names[0].is_some() {
                continue;
            }
            if let Some(holder) = holder.map(|i| &mut self.findings[i]) {
                holder.freed = holder.freed.saturating_sub(link.disk);
            }
            for name in names.iter().flatten() {
                self.findings[*name].shared += link.disk;
            }
            *shared.entry(names).or_default() += link.disk;
        }
        shared
    }

    fn keep_what_is_inside(&mut self) {
        let mut inside: Vec<Vec<String>> = vec![Vec::new(); self.findings.len()];
        // Inner ones come first this way.
        for (i, finding) in self.findings.iter_mut().enumerate().rev() {
            let mut kept = mem::take(&mut inside[i]);
            if finding.verdict.stays() {
                kept = vec![shown(&finding.path, &self.catalog.home)];
            } else {
                if kept.is_empty() && finding.source != Source::OfApp {
                    // Not in the scan. It could be a small file, or not exist.
                    let rules = self.catalog.kept_inside(&finding.path, &finding.entry);
                    kept.extend(rules.iter().map(|rule| rule.name.clone()));
                }
                finding.clean = kept.is_empty().then_some(finding.entry.clean);
            }
            if finding.source == Source::Unknown && kept.is_empty() {
                let lock = unknown::lock(&finding.path, self.catalog);
                finding.clean = lock.is_none().then_some(Clean::Trash);
                finding.reason = lock.map(|lock| lock.why);
            }
            if !finding.verdict.stays() && !kept.is_empty() {
                finding.verdict = Verdict::Review;
                let more = match kept.len().saturating_sub(3) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let names = kept[..kept.len().min(3)].join(", ") + &more;
                finding.reason = Some(format!(
                    "Can't be cleaned as a whole, because this has to stay: {names}"
                ));
            }
            if let Some(outer) = finding.outer {
                inside[outer].extend(kept);
            }
        }
    }
}
