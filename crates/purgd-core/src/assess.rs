//! Is it safe? Turns a scan into findings: what purgd knows about, what may be
//! cleaned, and what that gives back. What it doesn't know is not a finding.
//!
//! Nothing is read from the disk here.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::catalog::{BUILT_IN, Catalog, Clean, Entry, PRIVATE, Verdict};
use crate::platform::OpenFiles;
use crate::walker::{Scan, Totals};

/// Folders that a tool makes right inside a project that has the file `marker`.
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
}

#[derive(Debug)]
pub struct Finding<'a> {
    pub about: About,
    pub path: PathBuf,
    pub source: Source,
    /// Explains it: what it is, what happens if it is removed, and so on.
    pub entry: &'a Entry,
    /// Can be stricter than the entry's. Then `reason` says why.
    pub verdict: Verdict,
    pub reason: Option<String>,
    /// `None` if it must not be cleaned.
    pub clean: Option<Clean>,
    /// Without the findings inside it, so that nothing counts twice. Only `newest`
    /// is about everything.
    pub totals: Totals,
    /// The finding around this one, as an index.
    pub outer: Option<usize>,
    pub user_override: bool,
    /// Something inside must or may have to stay, so it can't be cleaned as a whole.
    pub holds_protected: bool,
    /// Programs that work in this folder or have it open. This doesn't look at the
    /// files inside, and programs of other users can't always be read. So empty
    /// doesn't mean unused: cleaning has to check every file again.
    pub in_use: BTreeSet<String>,
}

struct Assessor<'a, 's> {
    scan: &'s Scan,
    catalog: &'a Catalog,
    /// What is in each project, by folder.
    projects: HashMap<u32, &'s [&'static str]>,
    findings: Vec<Finding<'a>>,
}

/// The findings, outer ones before those inside them.
pub fn assess<'a>(scan: &Scan, catalog: &'a Catalog, open: &OpenFiles) -> Vec<Finding<'a>> {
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
        assessor.add_programs(found, open.in_use.get(&folder.id));
    }
    for (i, file) in scan.large_files.iter().enumerate() {
        let totals = Totals {
            disk: file.disk,
            apparent: file.apparent,
            files: 1,
            newest: file.modified,
        };
        let outer = around[file.folder as usize];
        let found = assessor.look_at(About::File(i), totals, outer);
        assessor.add_programs(found, open.in_use.get(&file.id));
    }
    assessor.keep_what_is_inside();
    assessor.findings
}

/// What all findings with this verdict take up together.
pub fn total(findings: &[Finding], verdict: Verdict) -> Totals {
    let mut total = Totals::default();
    for finding in findings.iter().filter(|f| f.verdict == verdict) {
        total.add(finding.totals);
    }
    total
}

impl<'a> Assessor<'a, '_> {
    /// Adds a finding if there is one about exactly this. Returns the innermost
    /// finding that it is in.
    fn look_at(&mut self, about: About, totals: Totals, outer: Option<usize>) -> Option<usize> {
        let Some((path, source, entry, user_override)) = self.identify(about, totals) else {
            return outer;
        };
        if let Some(outer) = outer {
            self.findings[outer].totals.remove(totals);
        }
        self.findings.push(Finding {
            about,
            path,
            source,
            entry,
            verdict: entry.verdict(),
            reason: None,
            clean: None,
            totals,
            outer,
            user_override,
            holds_protected: false,
            in_use: BTreeSet::new(),
        });
        Some(self.findings.len() - 1)
    }

    fn identify(&self, about: About, totals: Totals) -> Option<(PathBuf, Source, &'a Entry, bool)> {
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
        let build = parent.filter(|_| matches!(about, About::Folder(_)));
        let build = build.and_then(|project| self.build_output(project, name));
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
            return Some((path, source, found.entry, found.user_override));
        }
        if is_sensitive {
            return Some((path, Source::BuiltIn, &PRIVATE, false));
        }
        let entry = build.filter(|_| !is_covered)?;
        Some((path, Source::Build, entry, false))
    }

    /// Whether what a rule says about age and size is true. Nothing has to be true
    /// for a folder to be protected.
    fn applies(&self, entry: &Entry, totals: Totals) -> bool {
        let age = (self.scan.started - totals.newest) / (24 * 60 * 60);
        let is_old = entry
            .older_than_days
            .is_none_or(|days| age >= i64::from(days));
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

    /// Whether a folder with this name in this project is build output. Programs that
    /// are installed in the home look like projects too, but break without it. They
    /// are in hidden folders or in the `node_modules` of a package manager.
    fn build_output(&self, project: u32, name: &OsStr) -> Option<&'static Entry> {
        let markers = self.projects.get(&project)?;
        let mut builds = BUILT_IN.build.iter();
        let build = builds.find(|build| {
            markers.contains(&&*build.marker)
                && build.folders.iter().any(|folder| name == &**folder)
        })?;
        let path = self.scan.path(project);
        let mut inside = path.strip_prefix(&self.catalog.home).ok()?.iter();
        let is_installed =
            |name: &OsStr| name == "node_modules" || name.as_encoded_bytes().starts_with(b".");
        (!inside.any(is_installed)).then_some(&build.entry)
    }

    /// Adds programs to a finding and to those around it.
    fn add_programs(&mut self, mut finding: Option<usize>, programs: Option<&BTreeSet<String>>) {
        while let (Some(i), Some(programs)) = (finding, programs) {
            self.findings[i].in_use.extend(programs.iter().cloned());
            finding = self.findings[i].outer;
        }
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
                    let rules = self.catalog.kept_inside(&finding.path, finding.entry);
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
