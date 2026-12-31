//! The rows of a list: items, and rows with others inside.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use super::{Found, Group, Report};
use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Entry};

/// What takes less has no row, unless purgd can clean it.
pub const SMALL: u64 = 1_000_000;

pub enum Row<'f> {
    /// By its number in the report.
    Item(usize),
    Around(Box<Around<'f>>),
    /// Of a file and its copies, the one in the best place. No item is about it.
    Best(&'f Finding<'static>),
    Shared(Box<Shared>),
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
    /// The number of all that has no row.
    Rest,
}

/// Space that several items use, so it is in the size of none.
pub struct Shared {
    pub finding: Finding<'static>,
    /// "only free if both go".
    pub when: String,
}

/// Whether it needs a look, and its name in the catalog. The one to look at counts as higher.
type Kind<'k> = (bool, &'k str);

fn finding(name: String, what: &str, bytes: u64, newest: i64) -> Finding<'static> {
    let mut entry = Entry::default();
    (entry.name, entry.what) = (name, what.to_owned());
    of_entry(entry, Source::Unknown, bytes, newest)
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

    /// Everything that has none of these rows. `None` if nobody knows, or if it isn't worth one.
    pub fn rest(&self, report: &Report, rows: &[Row]) -> Option<Row<'_>> {
        // What only items of the same group share is in the size of that group.
        let in_groups = rows.iter().map(|row| match row {
            Row::Around(all) if all.holds == Holds::Kind => {
                let items = all.rows.iter().map(|row| match row {
                    Row::Item(item) => self.assessment.findings[*item].freed,
                    _ => 0,
                });
                all.finding.freed - items.sum::<u64>()
            }
            _ => 0,
        });
        let bytes = report.no_row_bytes()?.saturating_sub(in_groups.sum());
        let what = match report.is_everything() {
            true => "Your system, your apps, and all that is too small for a row",
            false => "All that is too small for a row, and files that are in more than one place",
        };
        let all = finding("The rest".to_owned(), what, bytes, 0);
        (bytes >= SMALL).then(|| Row::around(Holds::Rest, Group::Kept, all, []))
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
            let name = same.best.path.file_name().unwrap_or_default();
            let mut entry = BUILT_IN.copies.all.clone();
            entry.name = format!("{}, {} copies", name.to_string_lossy(), others.len() + 1);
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
