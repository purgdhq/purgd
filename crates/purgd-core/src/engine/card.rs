//! What a card says about one item or part.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Serialize, Serializer};

use super::{Failure, Found, Group, Item, Part, Reason, Result};
use crate::assess::Source;
use crate::catalog::{Clean, System};
use crate::clean::{CANNOT_READ, NEVER_WHOLE, OUTSIDE, in_use};
use crate::platform::{is_folder, is_hidden, on_disk};
use crate::unknown;
use crate::walker::Scan;

/// What takes a look at the disk to know.
#[derive(Default, Serialize)]
pub struct Details {
    /// Why it can't go, whatever the user does.
    pub why_not: Option<String>,
    /// It never goes whole, but what is inside can.
    pub in_parts: bool,
    /// Why it can't be cleaned right now.
    #[serde(serialize_with = "as_text")]
    pub in_use: Option<Reason>,
    pub shared_with: Vec<String>,
    /// Every byte was compared.
    pub exact_duplicate_of: Option<String>,
    /// What is directly inside, largest first. Not for what has to stay.
    pub inside: Vec<Inside>,
    /// Only for what purgd doesn't know.
    pub hidden_inside: HiddenInside,
}

#[derive(Clone, Debug, Serialize)]
pub struct Inside {
    pub name: String,
    pub bytes: u64,
    pub changed: i64,
}

impl Inside {
    /// Of these paths, in this order.
    fn of_files(paths: &[String]) -> Vec<Self> {
        let files = paths.iter().filter_map(|path| {
            let meta = fs::symlink_metadata(path).ok()?;
            Some(Self {
                name: path.rsplit('/').next()?.to_owned(),
                bytes: on_disk(&meta),
                changed: meta.mtime(),
            })
        });
        files.collect()
    }

    /// What is right in a folder, which has the number `at` in the scan. The largest first.
    pub(super) fn of(folder: &Path, scan: &Scan, at: u32) -> io::Result<Vec<Self>> {
        let folders = scan.folders.iter();
        let folders = folders.filter(|inner| inner.parent == Some(at));
        let folders: HashMap<_, _> = folders.map(|inner| (&*inner.name, inner.totals)).collect();
        let entries = fs::read_dir(folder)?.flatten();
        let inside = entries.filter_map(|entry| {
            let (meta, name) = (entry.metadata().ok()?, entry.file_name());
            let totals = folders.get(&*name);
            Some(Self {
                bytes: totals.map_or(on_disk(&meta), |totals| totals.disk),
                changed: totals.map_or(meta.mtime(), |totals| totals.newest),
                name: name.to_string_lossy().into_owned(),
            })
        });
        let mut inside: Vec<_> = inside.collect();
        inside.sort_by_cached_key(|inner| (Reverse(inner.bytes), inner.name.clone()));
        Ok(inside)
    }
}

/// What a file manager doesn't show, so that the user knows it goes too.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct HiddenInside {
    /// The largest, at most three.
    pub names: Vec<String>,
    /// How many others there are.
    pub more: usize,
    /// Work that was never pushed can be only here.
    pub has_git: bool,
}

fn as_text<S: Serializer>(reason: &Option<Reason>, json: S) -> Result<S::Ok, S::Error> {
    reason.as_ref().map(Reason::to_string).serialize(json)
}

impl Found<'_> {
    /// Fails if it seemed to be a copy and isn't. `progress` is the one of [`compare`](Self::compare).
    pub fn explain(&self, item: &Item, progress: &dyn Fn(u64)) -> Result<Details> {
        self.compare(item, progress)?;
        if !self.is_restored() {
            return self.details(item);
        }
        let now = self.again([item.finding.path.clone()].into())?;
        let at = now.still(item).map_err(Failure::from)?;
        let details = now.details(&now.item(&now.assessment.findings[at]))?;
        // Only the whole scan saw the others.
        Ok(Details {
            shared_with: self.others_with(item),
            ..details
        })
    }

    fn details(&self, item: &Item) -> Result<Details> {
        let finding = item.finding;
        let mut details = Details {
            why_not: self.why_not(item),
            in_parts: item.group == Group::Unknown && item.cannot_move.is_some() && !item.is_locked,
            exact_duplicate_of: finding
                .may_be_duplicate_of
                .as_ref()
                .map(|path| path.display().to_string()),
            shared_with: self.others_with(item),
            ..Details::default()
        };
        if finding.source == Source::Unknown {
            details.hidden_inside = self.hidden_inside(&finding.path)?;
        }
        details.in_use = match item.group {
            Group::App => Reason::in_use(&finding.in_use),
            Group::Kept | Group::System if finding.about.is_none() => None,
            _ => {
                let stop = &self.engine.stop;
                in_use(finding, &self.open, stop)
            }
        };
        if finding.entry.clean == Clean::System(System::Crashes) {
            details.inside = Inside::of_files(&finding.parts);
        } else if !matches!(item.group, Group::Kept | Group::System | Group::App)
            && !self.has_profile(finding)
        {
            details.inside = self.inside(&finding.path).unwrap_or_default();
        }
        Ok(details)
    }

    /// The paths of what has names of the same files.
    fn others_with(&self, item: &Item) -> Vec<String> {
        let findings = &self.assessment.findings;
        let place = findings
            .iter()
            .position(|other| other.path == item.finding.path);
        let others = place.map_or(Vec::new(), |place| self.assessment.shared_with(place));
        let others = others.into_iter().map(|other| match other {
            Some(other) => findings[other].path.display().to_string(),
            None => "other folders".to_owned(),
        });
        others.collect()
    }

    /// The same for something inside an item.
    pub fn explain_part(&self, part: &Part) -> Result<Details> {
        let finding = &part.finding;
        let lock = unknown::lock(&finding.path, &self.engine.catalog);
        let is_locked = lock.is_some_and(|lock| lock.is_for_all);
        let mut details = Details {
            why_not: finding
                .reason
                .clone()
                .filter(|_| part.cannot_move.is_some()),
            in_parts: part.opens && part.cannot_move.is_some() && !is_locked,
            in_use: Reason::in_use(&finding.in_use),
            ..Details::default()
        };
        // Of what is private only the size is known.
        if part.opens {
            details.hidden_inside = self.hidden_inside(&part.finding.path)?;
            details.inside = self.inside(&part.finding.path)?;
        }
        Ok(details)
    }

    /// Why it can't go, if so.
    pub fn why_not(&self, item: &Item) -> Option<String> {
        let finding = item.finding;
        match (item.group, &finding.entry.tool_command) {
            (Group::Kept, _) if finding.source == Source::UserRule => {
                return Some("Your own rule says that it has to stay.".to_owned());
            }
            (Group::Kept, _) => {
                return Some("It has to stay, so purgd never cleans it.".to_owned());
            }
            (Group::System, Some(command)) => {
                let why = "purgd can't clean this itself, but";
                return Some(format!("{why} \"{command}\" can."));
            }
            (Group::System, None) if finding.system().is_some() => return finding.reason.clone(),
            (Group::System, None) => return Some(OUTSIDE.to_owned()),
            _ => item.cannot_move?,
        };
        if item.group == Group::Unknown {
            return self.lock(finding).map(|lock| lock.why);
        }
        let why = finding.reason.as_deref();
        let why = why.unwrap_or(match finding.entry.clean {
            Clean::NeverWhole => NEVER_WHOLE,
            _ => CANNOT_READ,
        });
        Some(why.to_owned())
    }

    /// What is directly inside, largest first.
    fn inside(&self, folder: &Path) -> Result<Vec<Inside>> {
        self.with_folder(folder, |found, at| Ok(Inside::of(folder, &found.scan, at)?))
    }

    /// Folders at any depth, and files right inside.
    fn hidden_inside(&self, folder: &Path) -> Result<HiddenInside> {
        if !is_folder(folder) {
            return Ok(HiddenInside::default());
        }
        self.with_folder(folder, |found, at| {
            let mut sizes: HashMap<OsString, u64> = HashMap::new();
            let folders = &found.scan.folders;
            // Whether it is inside, but not in something hidden.
            let mut is_shown: Vec<bool> = Vec::with_capacity(folders.len());
            for (i, inner) in (0..).zip(folders) {
                let is_inside = inner.parent.is_some_and(|parent| is_shown[parent as usize]);
                let hides = is_inside && is_hidden(&inner.name);
                if hides {
                    *sizes.entry(inner.name.to_os_string()).or_default() += inner.totals.disk;
                }
                is_shown.push(i == at || is_inside && !hides);
            }
            for entry in fs::read_dir(folder)?.flatten() {
                let (name, meta) = (entry.file_name(), entry.metadata()?);
                if is_hidden(&name) && !meta.is_dir() {
                    *sizes.entry(name).or_default() += on_disk(&meta);
                }
            }
            let has_git = sizes.contains_key(OsStr::new(".git"));
            let mut names: Vec<_> = sizes.into_iter().collect();
            names.sort_by(|(one, a), (other, b)| (b, one).cmp(&(a, other)));
            let shown = names.iter().take(3);
            Ok(HiddenInside {
                names: shown
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .collect(),
                more: names.len().saturating_sub(3),
                has_git,
            })
        })
    }
}
