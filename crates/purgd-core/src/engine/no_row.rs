//! What takes space and has no row in the list, and why.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Found, Group, Item, Order, Report, Sum};
use crate::assess::{About, Finding, Source};

/// From here on, space that belongs to several places has a line of its own.
const SHARED: u64 = 1_000_000;

/// What takes space and isn't in the list, apart from [`Group::System`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoRow {
    /// The largest first. Each is at least 1 % of all that was looked at, or shared.
    pub stays: Vec<Stay>,
    /// Everything else, each of it less than that.
    pub small: Sum,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stay {
    pub name: String,
    pub bytes: u64,
    pub why: Option<String>,
}

impl Found<'_> {
    /// All that is in no row, isn't waiting for a program and isn't in the Trash.
    pub(super) fn no_row(&self, report: &Report) -> NoRow {
        let listed = [
            report.rows(Order::Largest),
            report.copies(),
            report.in_use(),
        ]
        .concat();
        let listed: HashSet<_> = listed.into_iter().chain(report.trash).collect();
        // The folder that a copy is in counts it too.
        let counts_twice = |finding: &Finding| {
            let outer = finding.outer.filter(|outer| listed.contains(outer));
            finding.source == Source::Copy
                && outer.is_some_and(|outer| !report.items[outer].finding.is_main_folder())
        };
        let shown = listed.iter().map(|i| report.items[*i].finding);
        let shown = shown.filter(|finding| !counts_twice(finding));
        let shown = shown.map(|finding| finding.freed);
        let mut left = self.bytes.saturating_sub(shown.sum());

        let bytes = self.without_leftovers();
        let is_large = |bytes: u64| bytes >= self.bytes / 100;
        let (mut stays, mut small) = (BTreeMap::new(), self.smaller);
        for (i, item) in report.items.iter().enumerate() {
            let is_all = item.finding.path == self.folder;
            let is_of_desktop = item.finding.entry.of_desktop;
            if listed.contains(&i) || is_all || is_of_desktop || bytes[i] == 0 {
                continue;
            } else if item.group == Group::System && report.is_everything() {
                left = left.saturating_sub(bytes[i]);
            } else if is_large(bytes[i]) {
                let key = (item.finding.entry.name.clone(), self.why_it_stays(item));
                *stays.entry(key).or_default() += bytes[i];
            } else {
                small += usize::from(item.finding.outer.is_none());
            }
        }
        let shared = self.assessment.shared_bytes();
        if shared >= SHARED {
            let why = "used in several places".to_owned();
            stays.insert(("Shared files".to_owned(), Some(why)), shared);
        }
        let stays = stays.into_iter();
        let mut stays: Vec<_> = stays
            .map(|((name, why), bytes)| Stay { name, bytes, why })
            .collect();
        stays.sort_by_key(|stay| Reverse(stay.bytes));
        let bytes = left.saturating_sub(stays.iter().map(|stay| stay.bytes).sum());
        let items = small;
        NoRow {
            stays,
            small: Sum { bytes, items },
        }
    }

    /// The size of each finding. Leftovers were found inside others, which don't know it.
    fn without_leftovers(&self) -> Vec<u64> {
        let findings = &self.assessment.findings;
        let mut bytes: Vec<_> = findings.iter().map(|finding| finding.freed).collect();
        let is_leftover = |finding: &&Finding| finding.source == Source::Leftover;
        for leftover in findings.iter().filter(is_leftover) {
            let mut left = leftover.freed;
            let mut take = |place: &Path, most: u64| {
                let around = findings.iter().enumerate();
                let around = around
                    .filter(|(_, other)| !is_leftover(other) && place.starts_with(&other.path));
                let part = left.min(most);
                if let Some((i, _)) = around.max_by_key(|(_, other)| other.path.as_os_str().len()) {
                    bytes[i] = bytes[i].saturating_sub(part);
                }
                left -= part;
            };
            for place in &leftover.elsewhere {
                let folder = self.scan.find_any(place);
                let folder = folder.map(|i| &self.scan.folders[i as usize]);
                take(place, folder.map_or(0, |folder| folder.totals.disk));
            }
            take(&leftover.path, u64::MAX);
        }
        bytes
    }

    fn why_it_stays(&self, item: &Item) -> Option<String> {
        let finding = item.finding;
        let is_private = matches!(finding.about, Some(About::Folder(i))
            if self.scan.folders[i as usize].sensitive);
        let why = match finding.source {
            _ if is_private => "private",
            Source::UserRule if item.group == Group::Kept => "your own rule",
            _ => item.cannot_move?,
        };
        Some(why.to_owned())
    }
}
