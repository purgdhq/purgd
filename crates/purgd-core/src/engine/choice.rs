//! What a clean is about, before anything is checked.

use std::cmp::Reverse;
use std::collections::HashSet;

use super::{Group, Item, Report};
use crate::age::Age;
use crate::assess::{Finding, Source};
use crate::walker::now;

/// Items are indexes in [`Report::items`].
pub struct Choice {
    /// The largest first.
    pub items: Vec<usize>,
    /// What is ticked before the user picks. Never what needs a look.
    pub ticked: HashSet<usize>,
    /// The user named none.
    pub is_all: bool,
}

/// Within each, the largest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// What is safe, then what needs a look, then the others.
    Safest,
    Largest,
    /// By when it was last changed, as roughly as a list says it.
    Oldest,
}

impl Order {
    /// The lowest comes first.
    pub fn place(self, group: Group, finding: &Finding, now: i64) -> impl Ord {
        let safety = match group {
            _ if self != Self::Safest => 0,
            Group::App => 0,
            Group::Safe => 1,
            Group::Review => 2,
            Group::System => 3,
            _ => 4,
        };
        let age = (self == Self::Oldest).then(|| Reverse(Age::of(finding.newest, now)));
        (safety, age, finding.place())
    }
}

impl Report<'_> {
    /// What a list shows: all that can go, and what takes much space. In a list of everything only
    /// if some of it can go or has a command of its own, but who names a folder wants to know what
    /// is in it. Without the possible duplicates, which are in [`copies`](Self::copies).
    pub fn rows(&self, order: Order) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(i, item)| {
            let is_all = item.finding.path == self.folder || Some(*i) == self.trash;
            let has_something = match item.group {
                Group::Unknown => !item.is_locked,
                Group::System => {
                    item.finding.entry.tool_command.is_some() || item.finding.system().is_some()
                }
                _ => false,
            };
            let is_wanted = has_something || !self.is_everything();
            item.finding.source != Source::Copy
                && item.counts()
                && (item.group.can_go() || !item.is_small() && !is_all && is_wanted)
        });
        let mut items: Vec<_> = items.map(|(i, _)| i).collect();
        self.sort(&mut items, order);
        items
    }

    pub fn sort(&self, items: &mut [usize], order: Order) {
        let now = now();
        items.sort_by_key(|i| {
            let Item { group, finding, .. } = &self.items[*i];
            order.place(*group, finding, now)
        });
    }

    /// What takes space in this group and isn't in use, the largest first.
    pub fn in_group(&self, group: Group) -> Vec<usize> {
        self.largest_first(|item| item.group == group && item.counts())
    }

    /// What would be there too if no program used it, the largest first. Not what the desktop
    /// itself uses.
    pub fn in_use(&self) -> Vec<usize> {
        self.largest_first(|item| {
            let is_waiting = item.is_in_use() && !item.finding.entry.of_desktop;
            item.group.can_go() && is_waiting && item.finding.freed > 0
        })
    }

    fn largest_first(&self, is_wanted: impl Fn(&Item) -> bool) -> Vec<usize> {
        let items = (0..self.items.len()).filter(|i| is_wanted(&self.items[*i]));
        let mut items: Vec<_> = items.collect();
        self.sort(&mut items, Order::Largest);
        items
    }

    /// The possible duplicates, the largest first. Of each set, the one in the best place isn't
    /// among them.
    pub fn copies(&self) -> Vec<usize> {
        self.largest_first(|item| item.is_copy())
    }

    /// The items that the user named. Without any, all that a list shows, or only the Safe ones if
    /// nobody `is_asked`.
    pub fn choose(&self, named: &[usize], is_asked: bool) -> Choice {
        let is_all = named.is_empty();
        let mut items = match (is_all, is_asked) {
            (true, true) => self.rows(Order::Largest),
            (true, false) => self.in_group(Group::Safe),
            _ => named.to_vec(),
        };
        self.sort(&mut items, Order::Largest);
        items.dedup();
        let is_safe = |i: &&usize| self.items[**i].group == Group::Safe;
        Choice {
            ticked: items.iter().filter(is_safe).copied().collect(),
            items,
            is_all,
        }
    }
}
