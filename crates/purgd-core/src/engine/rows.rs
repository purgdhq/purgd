//! The rows of a list: items, and rows with others inside.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::{App, Found, Group, Item, Report};
use crate::apps::Installed;
use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Entry, PRIVATE};
use crate::failure::shown;
use crate::leftovers::{filled, flatpak};
use crate::platform::is_folder;
use crate::unknown;

/// What takes less has no row, unless purgd can clean it.
pub const SMALL: u64 = 1_000_000;

pub enum Row<'f> {
    /// By its number in the report.
    Item(usize),
    Around(Box<Around<'f>>),
    /// Of a file and its copies, the one in the best place. No item is about it.
    Best(&'f Finding<'static>),
    Shared(Box<Shared>),
    Kept(Box<Kept>),
}

/// A row that stands for those inside, and never goes itself.
pub struct Around<'f> {
    pub holds: Holds,
    pub group: Group,
    /// Its name, and what is free if all of it goes.
    pub finding: Finding<'static>,
    pub rows: Vec<Row<'f>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holds {
    /// Items of one kind, all Safe or all to look at.
    Kind,
    /// A file with all its copies.
    Copies,
    /// What can't go while programs use it.
    InUse,
    /// The number of all duplicates, which have a list of their own.
    Duplicates,
    /// What apps keep.
    Apps,
}

/// Space that several items use, so it is in the size of none.
pub struct Shared {
    pub finding: Finding<'static>,
    /// "only free if both go".
    pub when: String,
}

/// What one app keeps, or what is in one folder of an app that isn't known.
pub struct Kept {
    /// Without a path if it is in several folders. Then `what` names them.
    pub finding: Finding<'static>,
    /// Removes the app.
    pub command: Option<String>,
}

/// Whether it needs a look, and its name in the catalog. The one to look at counts as higher.
type Kind<'k> = (bool, &'k str);

fn finding(name: String, what: &str, bytes: u64, newest: i64) -> Finding<'static> {
    let mut entry = Entry::default();
    (entry.name, entry.what) = (name, what.to_owned());
    of_entry(entry, Source::Unknown, bytes, newest)
}

/// Of a folder whose app isn't known. What is private is only called by its folder.
fn entry_of(folder: &Path, items: &[&Item]) -> Entry {
    let mut items = items.iter().map(|item| item.finding);
    let known = items.find(|finding| finding.path == folder && finding.source == Source::BuiltIn);
    let unknown = unknown::entry(folder, is_folder(folder));
    let mut entry = known.map_or(unknown.clone(), |finding| {
        finding.entry.clone().into_owned()
    });
    if entry.name == PRIVATE.name {
        entry.name = unknown.name;
    } else if known.is_none() {
        // It can't go, so nothing is lost.
        entry.if_removed.clear();
    }
    entry
}

fn of_entry(entry: Entry, source: Source, bytes: u64, newest: i64) -> Finding<'static> {
    let (entry, id) = (Cow::Owned(entry), Default::default());
    Finding {
        clean: None,
        ..Finding::new(source, entry, PathBuf::new(), id, bytes, newest)
    }
}

impl<'f> Row<'f> {
    fn around(
        holds: Holds,
        group: Group,
        finding: Finding<'static>,
        rows: impl IntoIterator<Item = Self>,
    ) -> Self {
        let rows = rows.into_iter().collect();
        Self::Around(Box::new(Around {
            holds,
            group,
            finding,
            rows,
        }))
    }
}

impl Found<'_> {
    /// These items, those of a kind in one row. One alone has its own row.
    pub fn grouped(&self, report: &Report, items: &[usize]) -> Vec<Row<'_>> {
        let kind_of = |item: usize| -> Option<Kind> {
            let group = report.items[item].group;
            let kind = self.assessment.findings[item].entry.kind.as_deref();
            Some((group == Group::Review, kind.filter(|_| group.can_go())?))
        };
        let kinds: HashMap<_, _> = items.iter().map(|item| (*item, kind_of(*item))).collect();
        let mut shared = self.shared_rows(&kinds);
        let (mut rows, mut groups) = (Vec::new(), BTreeMap::<Kind, Vec<usize>>::new());
        for item in items {
            match kinds[item] {
                Some(kind) => groups.entry(kind).or_default().push(*item),
                None => rows.push(Row::Item(*item)),
            }
        }
        for (kind, items) in groups {
            let shared = shared.remove(&kind).unwrap_or_default();
            if let ([only], []) = (&items[..], &shared[..]) {
                rows.push(Row::Item(*only));
                continue;
            }
            let (needs_look, name) = kind;
            let group = match needs_look {
                true => Group::Review,
                false => Group::Safe,
            };
            let bytes = self.assessment.freed(items.iter().copied());
            let what = BUILT_IN.about_kind(name);
            let all = finding(name.to_owned(), what, bytes, self.newest(&items));
            let inside = items.into_iter().map(Row::Item).chain(shared);
            rows.push(Row::around(Holds::Kind, group, all, inside));
        }
        rows
    }

    /// Of files with a name in several of these items. Each is in one group: one that needs a look
    /// comes first.
    fn shared_rows<'k>(
        &self,
        kinds: &HashMap<usize, Option<Kind<'k>>>,
    ) -> HashMap<Kind<'k>, Vec<Row<'_>>> {
        // By the group, and who else uses them.
        let mut all: BTreeMap<(Kind, Vec<usize>), (u64, BTreeSet<usize>)> = BTreeMap::new();
        for (names, bytes) in self.assessment.shared() {
            // With a name anywhere else it isn't free if all of these go.
            let users = names
                .iter()
                .map(|name| name.filter(|i| kinds.contains_key(i)));
            let Some(users) = users.collect::<Option<Vec<_>>>() else {
                continue;
            };
            let Some(kind) = users.iter().filter_map(|i| kinds[i]).max() else {
                continue;
            };
            let others = users.iter().filter(|i| kinds[*i] != Some(kind));
            let place = all.entry((kind, others.copied().collect())).or_default();
            place.0 += bytes;
            place.1.extend(users);
        }
        let mut rows: HashMap<_, Vec<_>> = HashMap::new();
        for ((kind, others), (bytes, users)) in all {
            if bytes < SMALL {
                continue;
            }
            let name = |i: &usize| &self.assessment.findings[*i].entry.name;
            let name = match &others[..] {
                [] => "Shared files".to_owned(),
                [other] => format!("Shared with the {}", name(other)),
                [first, more @ ..] => {
                    format!("Shared with the {} and {} more", name(first), more.len())
                }
            };
            let when = match users.len() {
                2 => "only free if both go".to_owned(),
                many => format!("only free if all {many} go"),
            };
            let what = "Files that are in more than one place, but take the space only once";
            let newest = self.newest(&Vec::from_iter(users));
            let finding = finding(name, what, bytes, newest);
            let row = Row::Shared(Box::new(Shared { finding, when }));
            rows.entry(kind).or_default().push(row);
        }
        rows
    }

    fn newest(&self, items: &[usize]) -> i64 {
        let findings = items.iter().map(|i| &self.assessment.findings[*i]);
        findings.map(|finding| finding.newest).max().unwrap_or(0)
    }

    pub fn in_use(&self, report: &Report) -> Option<Row<'_>> {
        let items = report.in_use();
        let bytes = self.assessment.freed(items.iter().copied());
        let what = "Things that can go once no program has them open";
        let all = finding("In use".to_owned(), what, bytes, self.newest(&items));
        let inside = items.iter().map(|item| Row::Item(*item));
        let row = Row::around(Holds::InUse, Group::Kept, all, inside);
        (!items.is_empty()).then_some(row)
    }

    pub fn duplicates(&self, report: &Report) -> Option<Row<'_>> {
        let bytes = report.duplicates.bytes;
        let what = "Files that you have more than once";
        let newest = self.newest(&report.copies());
        let all = finding("Duplicates".to_owned(), what, bytes, newest);
        let row = Row::around(Holds::Duplicates, Group::Review, all, []);
        (report.duplicates.items > 0).then_some(row)
    }

    /// What takes space for apps and can't be ticked, one row for each app or folder. Only in a list
    /// of everything.
    pub fn kept_by_apps(&self, report: &Report) -> Option<Row<'_>> {
        let catalog = &self.engine.catalog;
        let items = report.items.iter().enumerate();
        let items = items.filter(|(i, item)| {
            let is_kept = item.group == Group::Kept || item.is_locked;
            is_kept && !item.is_small() && Some(*i) != report.trash
        });
        let mut folders: BTreeMap<&Path, Vec<&Item>> = BTreeMap::new();
        // Only what the apps keep, not the apps.
        let flatpaks = flatpak::for_user(&self.engine.home);
        for (_, item) in items.filter(|_| report.is_everything()) {
            let folder = unknown::app_folder(&item.finding.path, catalog);
            if let Some(folder) = folder.filter(|folder| *folder != flatpaks) {
                folders.entry(folder).or_default().push(item);
            }
        }
        if folders.is_empty() {
            return None;
        }
        let computer = self.engine.computer();
        let installed = Installed::read(computer);
        let mut apps: BTreeMap<String, (&App, Vec<&Path>, Vec<&Item>)> = BTreeMap::new();
        let mut rows = Vec::new();
        for (folder, items) in folders {
            match installed.app_of(folder, computer) {
                Some(app) => {
                    let all = apps
                        .entry(app.id())
                        .or_insert((app, Vec::new(), Vec::new()));
                    all.1.push(folder);
                    all.2.extend(items);
                }
                None => rows.push(self.kept(entry_of(folder, &items), &[folder], &items, None)),
            }
        }
        for (app, folders, items) in apps.into_values() {
            let places = folders
                .iter()
                .map(|folder| shown(folder, &self.engine.home.path));
            let places = places.collect::<Vec<_>>().join(" and ");
            let mut entry = Entry::default();
            entry.name.clone_from(&app.name);
            entry.what = format!("What {} keeps in {places}", app.name);
            let command = installed.command(app, &self.engine.root);
            rows.push(self.kept(entry, &folders, &items, command));
        }
        rows.sort_by(|one, other| one.finding.place().cmp(&other.finding.place()));
        let bytes = rows.iter().map(|row| row.finding.freed).sum();
        let what = "Files that your apps keep, such as settings and data";
        let mut all = finding("Kept by your apps".to_owned(), what, bytes, 0);
        all.reason = Some("Only the app knows what it needs.".to_owned());
        let inside = rows.into_iter().map(|row| Row::Kept(Box::new(row)));
        Some(Row::around(Holds::Apps, Group::Kept, all, inside))
    }

    fn kept(
        &self,
        entry: Entry,
        folders: &[&Path],
        items: &[&Item],
        command: Option<String>,
    ) -> Kept {
        let bytes = items.iter().map(|item| item.finding.freed).sum();
        let newest = items.iter().map(|item| item.finding.newest).max();
        let largest = items.iter().max_by_key(|item| item.finding.freed);
        let mut finding = of_entry(entry, Source::Unknown, bytes, newest.unwrap_or(0));
        finding.reason = largest.and_then(|item| self.why_not(item));
        if let [only] = folders {
            finding.path = only.to_path_buf();
        }
        Kept { finding, command }
    }

    /// Every file that the user has more than once, with its copies, the one in the best place
    /// first.
    pub fn copies(&self, report: &Report) -> Vec<Row<'_>> {
        let copies = report.copies().into_iter();
        let places: HashMap<_, _> = copies.map(|i| (&report.items[i].finding.path, i)).collect();
        let all = self.assessment.same.iter();
        let all = all.filter_map(|same| {
            let others = same.others.iter().filter_map(|path| places.get(path));
            let others: Vec<_> = others.copied().collect();
            if others.is_empty() {
                return None;
            }
            let name = &same.best.entry.name;
            let mut entry = filled(&BUILT_IN.copies.all, &[("<file>", name)]);
            if let Some(why) = entry.condition.as_mut().filter(|_| self.has_copied_folders) {
                *why += ". Whole folders that are there twice are left out";
            }
            let bytes = others.iter().map(|i| report.items[*i].finding.freed).sum();
            let all = of_entry(entry, Source::Copy, bytes, same.best.newest);
            let inside = others.into_iter().map(Row::Item);
            let inside = [Row::Best(&same.best)].into_iter().chain(inside);
            Some(Row::around(Holds::Copies, Group::Review, all, inside))
        });
        all.collect()
    }
}
