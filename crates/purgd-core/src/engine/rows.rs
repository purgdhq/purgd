//! The rows of a list: items, and rows with others inside.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{App, Found, Group, Report};
use crate::apps::Installed;
use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Entry};
use crate::failure::shown;
use crate::leftovers::filled;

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

/// What one app keeps.
pub struct Kept {
    /// Without a path if it is in several folders. Then `what` names them.
    pub finding: Finding<'static>,
    /// Removes the app.
    pub command: String,
}

/// Whether it needs a look, and its name in the catalog. The one to look at counts as higher.
type Kind<'k> = (bool, &'k str);

fn finding(name: String, what: &str, bytes: u64, newest: i64) -> Finding<'static> {
    let mut entry = Entry::default();
    (entry.name, entry.what) = (name, what.to_owned());
    of_entry(entry, Source::Unknown, bytes, newest)
}

/// `None` if that is too little for a row.
fn kept_by(
    app: &App,
    folders: &[PathBuf],
    all: &[&Finding],
    command: String,
    home: &Path,
) -> Option<Kept> {
    let mut places: Vec<_> = folders.iter().map(|folder| shown(folder, home)).collect();
    places.sort_unstable();
    let what = format!("What {} keeps in {}", app.name, places.join(" and "));
    let bytes = all.iter().map(|one| one.freed).sum();
    let newest = all.iter().map(|one| one.newest).max()?;
    let mut finding = finding(app.name.clone(), &what, bytes, newest);
    finding.reason = Some(format!("It goes with {} itself: {command}.", app.name));
    if let [only] = folders {
        finding.path.clone_from(only);
    }
    (bytes >= SMALL).then_some(Kept { finding, command })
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
            let of_kind = users.iter().filter(|i| !others.contains(i));
            let mut names = of_kind.chain(&others);
            let mut name = || {
                names
                    .next()
                    .map_or("", |i| &self.assessment.findings[*i].entry.name)
            };
            let (one, other) = (name(), name());
            let name = match users.len() {
                2 => format!("Files in {one} and {other}"),
                many => format!("Files in {one}, {other} and {} more", many - 2),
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

    /// What goes with an app in [`purgd remove`](super::Engine::leaving) and has no other row, one
    /// row for each app. Only in a list of everything.
    pub fn kept_by_apps(&self, report: &Report) -> Option<Row<'_>> {
        if !report.is_everything() {
            return None;
        }
        let kept = report.items.iter();
        let kept = kept.filter(|item| item.group == Group::Kept || item.is_locked);
        let kept: Vec<_> = kept.map(|item| item.finding).collect();
        let computer = self.engine.computer();
        let installed = Installed::read(computer);
        let mut seen = HashSet::new();
        let apps = installed.apps.iter().filter(|app| seen.insert(app.id()));
        let rows = apps.filter_map(|app| {
            let command = installed.command(app, computer)?;
            let (mut folders, mut all) = (Vec::new(), Vec::new());
            for folder in installed.takes(app, computer) {
                let inside = kept.iter().filter(|one| one.path.starts_with(&folder));
                let inside: Vec<_> = inside.copied().collect();
                if !inside.is_empty() && !self.has_to_stay(app, &folder, &inside) {
                    folders.push(folder);
                    all.extend(inside);
                }
            }
            kept_by(app, &folders, &all, command, &self.engine.home.path)
        });
        let mut rows: Vec<_> = rows.collect();
        rows.sort_by(|one, other| one.finding.place().cmp(&other.finding.place()));
        let bytes = rows.iter().map(|row| row.finding.freed).sum();
        let what = "Files that your apps keep, such as settings and data";
        let mut all = finding("Kept by your apps".to_owned(), what, bytes, 0);
        all.reason = Some("It only goes with the app that needs it.".to_owned());
        let inside = rows.into_iter().map(|row| Row::Kept(Box::new(row)));
        let row = Row::around(Holds::Apps, Group::Kept, all, inside);
        (bytes > 0).then_some(row)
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
