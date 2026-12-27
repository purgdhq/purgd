//! Is it safe? Turns a scan into findings: what purgd knows about, what may be
//! cleaned, and what that gives back. What it doesn't know is not a finding.
//!
//! Nothing is read from the disk here.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{BUILT_IN, Catalog, Clean, Entry, PRIVATE, Verdict};
use crate::platform::{FileId, OpenFiles};
use crate::walker::{Scan, Totals};

/// Folders that a tool makes right inside a project that has the file `marker`. `.`
/// is the folder that has it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Build {
    marker: String,
    folders: Vec<String>,
    entry: Entry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum About {
    /// Index in [`Scan::folders`].
    Folder(u32),
    /// Index in [`Scan::large_files`]. Smaller files are not found on their own.
    File(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    BuiltIn,
    UserRule,
    Build,
    /// Kept by another program, see [`leftovers`](crate::leftovers).
    Leftover,
}

/// In JSON only what helps a person decide.
#[derive(Debug, Serialize)]
pub struct Finding<'a> {
    #[serde(skip)]
    /// `None` for leftovers.
    pub about: Option<About>,
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    #[serde(skip)]
    pub id: FileId,
    #[serde(skip)]
    pub source: Source,
    /// Explains it: what it is, what happens if it is removed, and so on.
    #[serde(flatten)]
    pub entry: Cow<'a, Entry>,
    /// Can be stricter than the entry's. Then `reason` says why.
    #[serde(skip)]
    pub verdict: Verdict,
    pub reason: Option<String>,
    /// `None` if it must not be cleaned.
    #[serde(skip)]
    pub clean: Option<Clean>,
    /// The space that is free again if only this is cleaned, and not the findings
    /// inside it.
    #[serde(rename = "bytes")]
    pub freed: u64,
    /// Files that are gone then. Not those that still have names elsewhere.
    #[serde(skip)]
    pub files: u64,
    /// When anything inside was last modified, in seconds since 1970.
    #[serde(rename = "changed")]
    pub newest: i64,
    /// Space of files that also have names outside this finding, so it stays.
    #[serde(rename = "shared_bytes")]
    pub shared: u64,
    /// Something inside could not be read, so the size is too low.
    pub size_incomplete: bool,
    /// The finding around this one, as an index.
    #[serde(skip)]
    pub outer: Option<usize>,
    #[serde(skip)]
    pub user_override: bool,
    /// Something inside must or may have to stay, so it can't be cleaned as a whole.
    #[serde(skip)]
    pub holds_protected: bool,
    /// Programs that work in this folder or have it open. This doesn't look at the
    /// files inside, and programs of other users can't always be read. So empty
    /// doesn't mean unused: cleaning has to check every file again.
    #[serde(skip)]
    pub in_use: BTreeSet<String>,
}

pub struct Assessment<'a> {
    /// Outer ones before those inside them.
    pub findings: Vec<Finding<'a>>,
    /// Programs of this user that could not be checked.
    pub unchecked: BTreeSet<String>,
    shared: Shared,
}

/// Space of files with several names, by the findings that have them. `None` is for
/// names outside of all findings, or that were not found.
type Shared = HashMap<Vec<Option<usize>>, u64>;

struct Assessor<'a, 's> {
    scan: &'s Scan,
    catalog: &'a Catalog,
    /// What is in each project, by folder.
    projects: HashMap<u32, &'s [&'static str]>,
    findings: Vec<Finding<'a>>,
}

pub fn assess<'a>(scan: &Scan, catalog: &'a Catalog, open: &OpenFiles) -> Assessment<'a> {
    let projects = scan.projects.iter().map(|p| (p.folder, &*p.markers));
    let mut assessor = Assessor {
        scan,
        catalog,
        projects: projects.collect(),
        findings: Vec::new(),
    };
    // The innermost finding that each folder is in.
    let mut around: Vec<Option<usize>> = Vec::with_capacity(scan.folders.len());
    for (i, folder) in (0..).zip(&scan.folders) {
        let outer = folder.parent.and_then(|parent| around[parent as usize]);
        let found = assessor.look_at(About::Folder(i), folder.totals, outer);
        around.push(found);
        let is_incomplete = scan.incomplete.contains(&i);
        assessor.add_use(found, open.in_use.get(&folder.id), is_incomplete);
    }
    for (i, file) in scan.large_files.iter().enumerate() {
        let totals = Totals {
            disk: file.disk,
            files: 1,
            newest: file.modified,
            ..Totals::default()
        };
        let outer = around[file.folder as usize];
        let found = assessor.look_at(About::File(i), totals, outer);
        assessor.add_use(found, open.in_use.get(&file.id), false);
    }
    let shared = assessor.share(&around);
    assessor.keep_what_is_inside();
    let findings = assessor.findings;
    Assessment {
        findings,
        unchecked: open.unchecked.clone(),
        shared,
    }
}

impl Assessment<'_> {
    /// The space that is free again if exactly these findings are cleaned together. A
    /// file with several names only counts if all of them are in there.
    pub fn freed(&self, selection: impl IntoIterator<Item = usize>) -> u64 {
        let selection: HashSet<_> = selection.into_iter().map(Some).collect();
        let alone = selection.iter().flatten().map(|i| self.findings[*i].freed);
        let shared = self.shared.iter();
        let shared = shared.filter(|(names, _)| names.iter().all(|name| selection.contains(name)));
        alone.chain(shared.map(|(_, bytes)| *bytes)).sum()
    }

    /// Where the other names of shared files are, most space first. `None` if that is
    /// outside of all findings.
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
        others.sort_by_key(|(name, bytes)| (Reverse(*bytes), *name));
        others.into_iter().map(|(name, _)| name).collect()
    }
}

impl<'a> Assessor<'a, '_> {
    /// Adds a finding if there is one about exactly this. Returns the innermost
    /// finding that it is in.
    fn look_at(&mut self, about: About, totals: Totals, outer: Option<usize>) -> Option<usize> {
        let Some((path, source, entry, user_override)) = self.identify(about, totals, outer) else {
            return outer;
        };
        if let Some(outer) = outer {
            let outer = &mut self.findings[outer];
            outer.freed = outer.freed.saturating_sub(totals.disk);
            outer.files = outer.files.saturating_sub(totals.files);
        }
        self.findings.push(Finding {
            about: Some(about),
            path,
            id: match about {
                About::Folder(i) => self.scan.folders[i as usize].id,
                About::File(i) => self.scan.large_files[i].id,
            },
            source,
            verdict: entry.verdict(),
            entry,
            reason: None,
            clean: None,
            freed: totals.disk,
            files: totals.files,
            newest: totals.newest,
            shared: 0,
            size_incomplete: false,
            outer,
            user_override,
            holds_protected: false,
            in_use: BTreeSet::new(),
        });
        Some(self.findings.len() - 1)
    }

    fn identify(
        &self,
        about: About,
        totals: Totals,
        outer: Option<usize>,
    ) -> Option<(PathBuf, Source, Cow<'a, Entry>, bool)> {
        let scan = self.scan;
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

        let path = match about {
            About::Folder(i) => scan.path(i),
            About::File(i) => scan.large_files[i].path.clone(),
        };
        let found = self.catalog.find_if(&path, &|entry, up| {
            let totals = match up {
                0 => Some(totals),
                _ => self.totals_above(parent, up - 1),
            };
            // On another filesystem it is not known, and then the rule counts.
            totals.is_none_or(|totals| self.applies(entry, totals))
        });
        let is_covered = found.is_some();
        let found = found.filter(|found| found.folder == path);
        // The walker also recognises these behind a symlink or a mount.
        let found = found.filter(|f| !is_sensitive || f.entry.verdict() == Verdict::Protected);
        if let Some(found) = found {
            let source = if found.is_user_rule {
                Source::UserRule
            } else {
                Source::BuiltIn
            };
            let entry = found.entry.at(&path);
            return Some((path, source, entry, found.user_override));
        }
        if is_sensitive {
            return Some((path, Source::BuiltIn, Cow::Borrowed(&*PRIVATE), false));
        }
        let entry = build.filter(|_| !is_covered)?;
        Some((path, Source::Build, Cow::Borrowed(entry), false))
    }

    /// Whether what a rule says about age and size is true. Nothing has to be true
    /// for a folder to be protected.
    fn applies(&self, entry: &Entry, totals: Totals) -> bool {
        let age = (self.scan.started - totals.newest) / (24 * 60 * 60);
        let is_old = entry.older_than_days.is_none_or(|days| age >= days.into());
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

    /// Whether a folder is build output of the project around it, or by itself. Programs
    /// that are installed in the home look like projects too, but break without it. They
    /// are in hidden folders or in the `node_modules` of a package manager.
    fn build_output(&self, i: u32, parent: Option<u32>, name: &OsStr) -> Option<&'static Entry> {
        let find = |folder: u32, name: &OsStr| {
            let markers = self.projects.get(&folder)?;
            let mut builds = BUILT_IN.build.iter();
            let build = builds.find(|build| {
                markers.contains(&&*build.marker) && build.folders.iter().any(|n| name == &**n)
            })?;
            Some(&build.entry)
        };
        let inside = |folder| {
            let path = self.scan.path(folder);
            Some(path.strip_prefix(&self.catalog.home).ok()?.to_owned())
        };
        let is_installed =
            |name: &OsStr| name == "node_modules" || name.as_encoded_bytes().starts_with(b".");
        let own = find(i, OsStr::new(".")).filter(|_| inside(i).is_some());
        own.or_else(|| {
            let entry = find(parent?, name)?;
            (!inside(parent?)?.iter().any(is_installed)).then_some(entry)
        })
    }

    /// Adds what is known about a folder to its finding and to those around it.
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

    /// Takes files that have names elsewhere out of what each finding frees.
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
            if names.len() == 1 {
                continue;
            }
            if let Some(holder) = holder.map(|i| &mut self.findings[i]) {
                holder.freed = holder.freed.saturating_sub(link.disk);
                holder.files = holder.files.saturating_sub(1);
            }
            for name in names.iter().flatten() {
                self.findings[*name].shared += link.disk;
            }
            *shared.entry(names).or_default() += link.disk;
        }
        shared
    }

    /// Decides how each finding may be cleaned: not if it must stay, or if something
    /// inside must.
    fn keep_what_is_inside(&mut self) {
        let mut inside: Vec<Vec<String>> = vec![Vec::new(); self.findings.len()];
        // Inner ones come first this way.
        for (i, finding) in self.findings.iter_mut().enumerate().rev() {
            let mut kept = std::mem::take(&mut inside[i]);
            if matches!(finding.verdict, Verdict::Keep | Verdict::Protected) {
                kept = vec![finding.path.display().to_string()];
            } else {
                if kept.is_empty() {
                    // Not in the scan. It could be a small file, or not exist.
                    let rules = self.catalog.kept_inside(&finding.path, &finding.entry);
                    kept.extend(rules.iter().map(|rule| rule.name.clone()));
                }
                finding.holds_protected = !kept.is_empty();
                finding.clean = kept.is_empty().then_some(finding.entry.clean);
            }
            if finding.holds_protected {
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
