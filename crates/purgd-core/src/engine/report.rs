//! What a scan found, in words and sums.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use super::find::{find, slug, starts_with_words};
use super::no_row::NoRow;
use super::scan::is_large;
use super::{Failure, Found, Reason, Result};
use crate::assess::{About, Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Clean, Entry, Size, Verdict};
use crate::clean::CANNOT_READ;
use crate::downloads::InUse;
use crate::failure::shown;
use crate::hidden::Hidden;
use crate::platform::id_of;
use crate::store::SavedScan;
use crate::unknown::{self, HAS_TO_STAY, Lock, ONLY_INSIDE, UNREAD};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Safe,
    Review,
    /// An app itself. If a package tool removes it, it can't come back from the Trash.
    App,
    /// purgd can't tell whether it can go, so only the user decides, and it is never in what can
    /// be freed.
    Unknown,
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
    /// Why every clean would refuse it, whatever the user does, in a few words.
    pub cannot_move: Option<&'static str>,
    /// Only for what purgd doesn't know: nothing in it can go either.
    #[serde(skip)]
    pub is_locked: bool,
    /// Under 1 % of all that was looked at.
    #[serde(skip)]
    pub is_small: bool,
    #[serde(flatten)]
    pub finding: &'f Finding<'f>,
}

impl Group {
    /// Whether purgd offers it.
    pub fn can_go(self) -> bool {
        matches!(self, Self::Safe | Self::Review)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Possible duplicates, if one of each file stays. They aren't in `review`.
    pub duplicates: Sum,
    /// Only what the user can decide about: some of it can be ticked.
    pub unknown: Sum,
    /// `None` if only a part of what a scan found was looked at again.
    pub no_row: Option<NoRow>,
    pub trash_bytes: u64,
    /// Everything else in the home.
    pub kept_bytes: u64,
    /// Programs of this user that may have files open, but purgd may not look.
    pub unchecked: &'f BTreeSet<String>,
    /// How many places couldn't be read, also those in private folders.
    pub unreadable: usize,
    pub hidden: &'f Hidden,
    /// How many files may have a copy, but weren't compared.
    pub not_compared: usize,
    #[serde(skip)]
    downloads_in_use: &'f BTreeMap<PathBuf, InUse>,
    #[serde(skip)]
    catalog: &'f Catalog,
    #[serde(skip)]
    pub(super) folder: &'f Path,
    /// This has a line of its own.
    #[serde(skip)]
    pub(super) trash: Option<usize>,
    pub items: Vec<Item<'f>>,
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
pub(super) fn cannot_move(finding: &Finding) -> Option<&'static str> {
    if finding.is_main_folder() || finding.entry.clean == Clean::NeverWhole {
        Some(ONLY_INSIDE)
    } else if finding.clean.is_none() {
        Some(HAS_TO_STAY)
    } else if finding.size_incomplete {
        Some(UNREAD)
    } else {
        None
    }
}

impl Item<'_> {
    /// Whether it takes space that can be free again now. What a program uses has to wait.
    pub(super) fn counts(&self) -> bool {
        let is_small = self.group == Group::Unknown && self.is_small;
        self.finding.freed > 0 && !is_small && !(self.group.can_go() && self.is_in_use())
    }

    pub(super) fn is_copy(&self) -> bool {
        self.finding.source == Source::Copy && self.counts()
    }

    /// A program had something in it open during the scan.
    pub fn is_in_use(&self) -> bool {
        !self.finding.in_use.is_empty()
    }
}

impl Found<'_> {
    /// What people see of a finding.
    pub fn item<'f>(&self, finding: &'f Finding) -> Item<'f> {
        let (entry, path) = (&finding.entry, &finding.path);
        let same_name = |other: &&Entry| other.name == finding.plain_name();
        // Alone, the name of these could mean another place next time.
        let is_vague = finding.source != Source::BuiltIn
            || !entry.path.is_exact()
            || BUILT_IN.entry.iter().filter(same_name).count() > 1;
        let inside = path.strip_prefix(&self.engine.home.path).ok();
        let is_unknown = finding.source == Source::Unknown;
        let lock = match is_unknown || finding.is_main_folder() {
            true => self.lock(finding),
            false => None,
        };
        let short = lock.as_ref().map(|lock| lock.short);
        let cannot_move = short.or_else(|| cannot_move(finding).filter(|_| !is_unknown));
        let group = match finding.verdict {
            _ if matches!(finding.source, Source::App | Source::AppFile) => Group::App,
            _ if finding.is_main_folder() => Group::Unknown,
            Verdict::Keep | Verdict::Protected => Group::Kept,
            _ if inside.is_none() || entry.tool_command.is_some() => Group::System,
            _ if is_unknown => Group::Unknown,
            _ if cannot_move.is_some() => Group::Immovable,
            Verdict::Review => Group::Review,
            Verdict::Safe | Verdict::SafeIf => Group::Safe,
        };
        let can_be_locked = matches!(group, Group::Immovable | Group::Unknown);
        let can_open = matches!(finding.about, Some(About::Folder(_)));
        Item {
            id: match slug(finding.plain_name()) {
                // Its name could also mean something that purgd knows.
                _ if is_unknown => shown(path, &self.engine.home.path),
                name if is_vague => format!("{name}:{}", inside.unwrap_or(path).display()),
                name => name,
            },
            group,
            cannot_move: cannot_move.filter(|_| can_be_locked),
            is_small: !is_large(finding.freed, self.bytes),
            is_locked: lock.is_some_and(|lock| lock.is_for_all || !can_open),
            finding,
        }
    }

    /// Why this, which purgd doesn't know, can't go.
    pub(super) fn lock(&self, finding: &Finding) -> Option<Lock> {
        let catalog = &self.engine.catalog;
        let lock = unknown::lock(&finding.path, catalog);
        let lock = lock.or_else(|| Lock::of_time(finding.last_change, self.began));
        lock.or_else(|| match finding.clean {
            None => {
                let why = finding.reason.clone().unwrap_or_default();
                Some(Lock::new(HAS_TO_STAY, why))
            }
            _ => self.lock_of_disk(&finding.path, finding.size_incomplete),
        })
    }

    /// What only the disk can tell.
    pub(super) fn lock_of_disk(&self, path: &Path, is_unread: bool) -> Option<Lock> {
        let mounts = self.engine.mounts.iter().map(|mount| &mount.mount_point);
        let mut drives = mounts.chain(&self.scan.subvolumes);
        if drives.any(|drive| drive.starts_with(path)) {
            let why = "Another drive or subvolume is inside it.";
            return Some(Lock::new("another drive is inside", why));
        }
        is_unread.then(|| Lock::new(UNREAD, CANNOT_READ))
    }
}

impl Found<'_> {
    /// One for a file with all its copies. It never goes itself.
    pub fn all_of(&self, best: &Finding, others: &[&Finding]) -> Finding<'static> {
        let name = best.path.file_name().unwrap_or_default();
        let name = format!("{}, {} copies", name.to_string_lossy(), others.len() + 1);
        let mut entry = BUILT_IN.copies.all.clone();
        entry.name = name;
        if let Some(why) = entry.condition.as_mut().filter(|_| self.has_copied_folders) {
            *why += ". Whole folders that are there twice are left out";
        }
        let bytes = others.iter().map(|copy| copy.freed).sum();
        let (entry, id) = (Cow::Owned(entry), Default::default());
        Finding {
            clean: None,
            ..Finding::new(Source::Copy, entry, PathBuf::new(), id, bytes, best.newest)
        }
    }

    /// For a row that stands for others and never goes itself.
    pub fn row(name: String, bytes: u64) -> Finding<'static> {
        let mut entry = Entry::default();
        entry.name = name;
        let (entry, id) = (Cow::Owned(entry), Default::default());
        Finding {
            clean: None,
            ..Finding::new(Source::Unknown, entry, PathBuf::new(), id, bytes, 0)
        }
    }

    pub fn report(&self) -> Report<'_> {
        let findings = self.assessment.findings.iter();
        let items = findings.map(|finding| self.item(finding));
        let items: Vec<_> = items.collect();
        let sum_of = |is_wanted: &dyn Fn(&Item) -> bool| {
            let places = items.iter().enumerate();
            let places = places.filter(|(_, item)| is_wanted(item));
            self.sum(places.map(|(i, _)| i).collect())
        };
        let sum = |group| {
            sum_of(&|item| {
                item.group == group && item.counts() && !item.is_locked && !item.is_copy()
            })
        };
        let (safe, review) = (sum(Group::Safe), sum(Group::Review));
        let duplicates = sum_of(&|item| item.is_copy());
        let size = |path: &Path| {
            let id = id_of(&fs::metadata(path).ok()?);
            let mut folders = self.scan.folders.iter();
            Some(folders.find(|folder| folder.id == id)?.totals.disk)
        };
        let home = size(&self.engine.home.path).unwrap_or(0);
        let trash_path = self.engine.home.data().join("Trash");
        let trash = size(&trash_path).unwrap_or(0);
        let mut report = Report {
            scanned_bytes: self.bytes,
            seconds: self.seconds,
            safe,
            review,
            duplicates,
            unknown: sum(Group::Unknown),
            no_row: self.no_row.clone(),
            trash_bytes: trash,
            kept_bytes: home.saturating_sub(safe.bytes + review.bytes + duplicates.bytes + trash),
            unchecked: &self.open.unchecked,
            unreadable: self.scan.unreadable.len() + self.scan.unreadable_sensitive,
            hidden: &self.hidden,
            not_compared: self.not_compared,
            downloads_in_use: &self.downloads_in_use,
            catalog: &self.engine.catalog,
            folder: &self.folder,
            trash: items
                .iter()
                .position(|item| item.finding.path == trash_path),
            items,
        };
        if self.saved.is_none() {
            report.no_row = Some(self.no_row(&report));
        }
        report
    }

    fn sum(&self, places: Vec<usize>) -> Sum {
        Sum {
            items: places.len(),
            bytes: self.assessment.freed(places),
        }
    }

    /// Keeps where the items are, for the next clean, and of everything also the totals, to compare
    /// with later. Not of a scan that was stopped or that looked at the places of another one.
    pub fn save(&self, report: &Report) -> Result<()> {
        if self.saved.is_some() || self.engine.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let store = self.engine.store()?;
        let findings = self.assessment.findings.iter();
        let items = findings.filter(|found| !found.verdict.stays() || found.is_main_folder());
        let items = items.map(|finding| &finding.path);
        store.save_scan(&SavedScan {
            folder: self.folder.clone(),
            time: (self.engine.now)(),
            knowledge: self.engine.catalog.fingerprint(),
            items: items.chain(&self.assessment.pins).cloned().collect(),
            hidden: self.hidden.clone(),
            no_row: report.no_row.clone().unwrap_or_default(),
        })?;
        if self.folder.as_os_str().is_empty() {
            let (_, used) = self.engine.used();
            let (safe, review) = (report.safe.bytes, report.review.bytes);
            store.add_scan(used, safe, review, report.kept_bytes)?;
        }
        Ok(())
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
    /// Whether this isn't only about one folder.
    pub fn is_everything(&self) -> bool {
        self.folder.as_os_str().is_empty()
    }

    /// How much is in no row, all together.
    pub fn no_row_bytes(&self) -> Option<u64> {
        let NoRow { stays, small } = self.no_row.as_ref()?;
        let system = self.in_group(Group::System).into_iter();
        let system = system.filter(|_| self.is_everything());
        let system = system.map(|i| self.items[i].finding.freed);
        let all = stays.iter().map(|stay| stay.bytes).chain(system);
        Some(all.sum::<u64>() + small.bytes)
    }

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
        let is_meant = |name: &str| {
            let id = slug(name);
            id == text || starts_with_words(&id, text)
        };
        let names: Vec<_> = self.catalog.names(is_meant).into_iter().collect();
        if !names.is_empty() {
            let name = if let [only] = names[..] { only } else { text };
            let error = format!("{name}: there is nothing here now.");
            return Err(Failure::new(error, ""));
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
        if matches!(
            finding.source,
            Source::Download | Source::Copy | Source::Version | Source::Unknown
        ) {
            // Others have the same words, and they say nothing about this one.
            return shown(&finding.path, home);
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
