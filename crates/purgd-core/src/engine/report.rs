//! What a scan found, in words and sums.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde::Serialize;

use super::find::{find, slug};
use super::{Engine, Failure, Found, Reason, Result};
use crate::assess::{About, Finding, Source};
use crate::catalog::{BUILT_IN, Clean, Entry, Size, Verdict};
use crate::clean;
use crate::downloads::InUse;
use crate::hidden::Hidden;
use crate::platform::{id_of, on_disk};
use crate::store::{SavedScan, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Safe,
    Review,
    /// Downloads: only what the user ticks in it goes, never the folder. purgd can't know whether
    /// any of it can, so it is in no sum.
    Yours,
    /// It could go, but purgd can't move it: see [`Item::cannot_move`].
    Immovable,
    Kept,
    /// Outside the home, where purgd can't clean.
    System,
}

#[derive(Serialize)]
pub struct Item<'f> {
    /// What the user types: its name, with the path if that alone could mean another one.
    pub id: String,
    pub group: Group,
    /// The user looked at it, and it is still the same.
    pub reviewed: bool,
    /// Why every clean would refuse it, whatever the user does, in a few words.
    pub cannot_move: Option<&'static str>,
    #[serde(flatten)]
    pub finding: &'f Finding<'f>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Sum {
    pub bytes: u64,
    pub items: usize,
}

/// A scan as people see it: every item with its group, and what the groups add up to.
#[derive(Serialize)]
pub struct Report<'f> {
    /// Of everything that was scanned, also outside the home.
    pub scanned_bytes: u64,
    pub seconds: f64,
    /// What is free again if all of the group go. Space that they share with others is left out.
    pub safe: Sum,
    pub review: Sum,
    pub trash_bytes: u64,
    /// Everything else in the home.
    pub kept_bytes: u64,
    /// Programs of this user that may have files open, but purgd may not look.
    pub unchecked: &'f BTreeSet<String>,
    /// How many places couldn't be read, also those in private folders.
    pub unreadable: usize,
    pub hidden: &'f Hidden,
    /// Downloads that may have a copy, but purgd couldn't look.
    pub not_compared: &'f BTreeSet<String>,
    #[serde(skip)]
    downloads_in_use: &'f BTreeMap<PathBuf, InUse>,
    pub items: Vec<Item<'f>>,
}

#[derive(Serialize)]
pub struct Details<'f> {
    #[serde(flatten)]
    pub item: &'f Item<'f>,
    /// Why it can't be cleaned right now.
    pub in_use: Option<String>,
    pub shared_with: Vec<String>,
    /// Every byte was compared.
    pub exact_copy_of: Option<String>,
    /// What is directly inside, largest first. Not for what has to stay.
    pub inside: Vec<Inside>,
}

#[derive(Debug, Serialize)]
pub struct Inside {
    pub name: String,
    pub bytes: u64,
    pub changed: i64,
}

#[derive(Serialize)]
pub struct Rule {
    /// `protect`, `clean`, `ask` or `keep`.
    pub what: &'static str,
    pub path: String,
    pub older_than_days: Option<u32>,
    pub larger_than: Option<Size>,
    #[serde(flatten)]
    pub sum: Sum,
}

/// The checks of a clean refuse these too. Here they stay out of what purgd offers and adds up.
fn cannot_move(finding: &Finding) -> Option<&'static str> {
    if finding.is_own_downloads() {
        None
    } else if finding.entry.clean == Clean::NeverWhole {
        Some("only what is inside can go")
    } else if finding.clean.is_none() {
        Some("something in it has to stay")
    } else if finding.size_incomplete {
        Some("purgd can't read all of it")
    } else {
        None
    }
}

impl Item<'_> {
    /// Whether it takes space that can be free again now. What a program uses has to wait.
    pub(super) fn counts(&self) -> bool {
        let can_wait = matches!(self.group, Group::Safe | Group::Review);
        self.finding.freed > 0 && !(can_wait && self.is_in_use())
    }

    /// A program had something in it open during the scan.
    pub fn is_in_use(&self) -> bool {
        !self.finding.in_use.is_empty()
    }
}

impl Engine {
    fn item<'f>(&self, finding: &'f Finding, store: Option<&Store>) -> Item<'f> {
        let (entry, path) = (&finding.entry, &finding.path);
        let same_name = |other: &&Entry| other.name == entry.name;
        // Alone, the name of these could mean another place next time.
        let is_vague = finding.source != Source::BuiltIn
            || !entry.path.is_exact()
            || BUILT_IN.entry.iter().filter(same_name).count() > 1;
        let inside = path.strip_prefix(&self.home.path).ok();
        let cannot_move = cannot_move(finding);
        let group = match finding.verdict {
            Verdict::Keep | Verdict::Protected => Group::Kept,
            _ if inside.is_none() || entry.tool_command.is_some() => Group::System,
            _ if finding.is_own_downloads() => Group::Yours,
            _ if cannot_move.is_some() => Group::Immovable,
            Verdict::Review => Group::Review,
            Verdict::Safe | Verdict::SafeIf => Group::Safe,
        };
        Item {
            id: match slug(&entry.name) {
                name if is_vague => format!("{name}:{}", inside.unwrap_or(path).display()),
                name => name,
            },
            group,
            cannot_move: cannot_move.filter(|_| group == Group::Immovable),
            reviewed: store.is_some_and(|store| store.is_reviewed(finding).unwrap_or(false)),
            finding,
        }
    }
}

impl Found<'_> {
    pub fn report(&self) -> Report<'_> {
        let store = self.engine.store().ok();
        let findings = self.assessment.findings.iter();
        let items = findings.map(|finding| self.engine.item(finding, store.as_ref()));
        let items: Vec<_> = items.collect();
        let sum = |group| {
            let places = items.iter().enumerate();
            let places = places.filter(|(_, item)| item.group == group && item.counts());
            self.sum(places.map(|(i, _)| i).collect())
        };
        let (safe, review) = (sum(Group::Safe), sum(Group::Review));
        let size = |path: &Path| {
            let id = id_of(&fs::metadata(path).ok()?);
            let mut folders = self.scan.folders.iter();
            Some(folders.find(|folder| folder.id == id)?.totals.disk)
        };
        let home = size(&self.engine.home.path).unwrap_or(0);
        let trash = size(&self.engine.home.data().join("Trash")).unwrap_or(0);
        Report {
            scanned_bytes: self.bytes,
            seconds: self.seconds,
            safe,
            review,
            trash_bytes: trash,
            kept_bytes: home.saturating_sub(safe.bytes + review.bytes + trash),
            unchecked: &self.open.unchecked,
            unreadable: self.scan.unreadable.len() + self.scan.unreadable_sensitive,
            hidden: &self.hidden,
            not_compared: &self.not_compared,
            downloads_in_use: &self.downloads_in_use,
            items,
        }
    }

    fn sum(&self, places: Vec<usize>) -> Sum {
        Sum {
            items: places.len(),
            bytes: self.assessment.freed(places),
        }
    }

    /// How many items were found that don't simply have to stay.
    pub fn explained(&self) -> usize {
        let findings = self.assessment.findings.iter();
        let findings = findings.filter(|finding| finding.freed > 0 && !finding.verdict.stays());
        findings.count()
    }

    /// Keeps where the items are, for the next clean, and of everything also the totals, to compare
    /// with later. Not of a scan that was stopped or that looked at the places of another one.
    pub fn save(&self, report: &Report) -> Result<()> {
        if self.saved.is_some() || self.engine.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let store = self.engine.store()?;
        let findings = self.assessment.findings.iter();
        let items = findings.filter(|finding| !finding.verdict.stays());
        store.save_scan(&SavedScan {
            folder: self.folder.clone(),
            time: (self.engine.now)(),
            knowledge: self.engine.catalog.fingerprint(),
            items: items.map(|finding| finding.path.clone()).collect(),
            hidden: self.hidden.clone(),
        })?;
        if self.folder.as_os_str().is_empty() {
            let (_, used) = self.engine.used();
            let (safe, review) = (report.safe.bytes, report.review.bytes);
            store.add_scan(used, safe, review, report.kept_bytes)?;
        }
        Ok(())
    }

    /// Fails if it seemed to be a copy and isn't. `progress` is the one of [`compare`](Self::compare).
    pub fn explain<'f>(&'f self, item: &'f Item, progress: &dyn Fn(u64)) -> Result<Details<'f>> {
        self.compare(item, progress)?;
        let (findings, finding) = (&self.assessment.findings, item.finding);
        let place = findings.iter().position(|other| other.path == finding.path);
        let others = place.map_or(Vec::new(), |place| self.assessment.shared_with(place));
        let others = others.into_iter().map(|other| match other {
            Some(other) => findings[other].path.display().to_string(),
            None => "other folders".to_owned(),
        });
        let is_explained = !matches!(item.group, Group::Kept | Group::System);
        let copy_of = finding.may_be_copy_of.as_ref();
        Ok(Details {
            item,
            exact_copy_of: copy_of.map(|path| path.display().to_string()),
            in_use: clean::check_unused(&finding.path, &self.open)
                .err()
                .filter(|_| is_explained)
                .map(|reason| reason.to_string()),
            shared_with: others.collect(),
            inside: if is_explained {
                self.inside(finding)
            } else {
                Vec::new()
            },
        })
    }

    fn inside(&self, finding: &Finding) -> Vec<Inside> {
        let Some(About::Folder(folder)) = finding.about else {
            return Vec::new();
        };
        let folders = self.scan.folders.iter();
        let folders = folders.filter(|inner| inner.parent == Some(folder));
        let folders: HashMap<_, _> = folders.map(|inner| (&*inner.name, inner.totals)).collect();
        let entries = fs::read_dir(&finding.path).into_iter().flatten().flatten();
        let inside = entries.filter_map(|entry| {
            let (meta, name) = (entry.metadata().ok()?, entry.file_name());
            let totals = folders.get(&*name);
            Some(Inside {
                bytes: totals.map_or(on_disk(&meta), |totals| totals.disk),
                changed: totals.map_or(meta.mtime(), |totals| totals.newest),
                name: name.to_string_lossy().into_owned(),
            })
        });
        let mut inside: Vec<_> = inside.collect();
        inside.sort_by_cached_key(|inner| (Reverse(inner.bytes), inner.name.clone()));
        inside
    }

    pub fn rules(&self) -> Vec<Rule> {
        let findings = &self.assessment.findings;
        let rules = self.engine.catalog.rules().iter().map(|rule| {
            let places = findings.iter().enumerate();
            let places = places.filter(|(_, finding)| {
                finding.source == Source::UserRule && finding.entry == rule.named_for(&finding.path)
            });
            Rule {
                what: match rule.verdict() {
                    Verdict::Protected => "protect",
                    Verdict::Safe | Verdict::SafeIf => "clean",
                    Verdict::Review => "ask",
                    Verdict::Keep => "keep",
                },
                path: rule.path.to_string(),
                older_than_days: rule.older_than_days.map(|days| days.0),
                larger_than: rule.larger_than,
                sum: self.sum(places.map(|(i, _)| i).collect()),
            }
        });
        rules.collect()
    }
}

impl Report<'_> {
    /// The item that this text means. `None` if there is none here.
    pub fn look_up(&self, text: &str, home: &Path) -> Result<Option<usize>> {
        let items = self.items.iter();
        let items = items.map(|item| (&*item.id, &*item.finding.path));
        find(text, home, &items.collect::<Vec<_>>())
    }

    /// Fails with a reason if there is none.
    pub fn find(&self, text: &str, home: &Path) -> Result<usize> {
        if let Some(item) = self.look_up(text, home)? {
            return Ok(item);
        }
        let in_use: Vec<_> = self.downloads_in_use.iter().collect();
        let paths: Vec<_> = in_use.iter().map(|(path, _)| ("", &***path)).collect();
        if let Some(i) = find(text, home, &paths)? {
            let (state, next) = match in_use[i].1 {
                InUse::Mounted => (
                    "mounted as a disk".to_owned(),
                    "Unmount it, then run again.".to_owned(),
                ),
                InUse::Programs(programs) => {
                    let programs: Vec<_> = programs.iter().cloned().collect();
                    let state = format!("in use by {}", programs.join(", "));
                    (state, Failure::from(Reason::InUse(programs)).next)
                }
            };
            let error = format!("{text} is {state}, so purgd didn't look at it.");
            return Err(Failure::new(error, next));
        }
        Err(Failure::with_command(
            format!("purgd does not recognise {text}."),
            "See what it knows.",
            "purgd scan",
        ))
    }

    /// The shortest text that finds an item.
    pub fn short(&self, item: usize, home: &Path) -> String {
        let Item { id, finding, .. } = &self.items[item];
        if finding.source == Source::Download {
            // All downloads of a kind have the same words, and they say nothing about this one.
            return match finding.path.strip_prefix(home) {
                Ok(inside) => format!("~/{}", inside.display()),
                Err(_) => finding.path.display().to_string(),
            };
        }
        let project = finding.path.parent().and_then(Path::file_name);
        let project = project.unwrap_or_default().to_string_lossy();
        let word = id.split(['-', ':']).next().unwrap_or_default();
        let mut texts = [word, &project];
        // Such as one of many build outputs.
        if id.contains(':') {
            texts.reverse();
        }
        let mut texts = texts.into_iter();
        let short = texts.find(|text| self.find(text, home).is_ok_and(|found| found == item));
        short.unwrap_or(id).to_owned()
    }
}
