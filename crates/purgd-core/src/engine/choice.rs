//! What a clean is about, before anything is checked.

use std::collections::HashSet;

use super::{Group, Item, Report};

/// Items are indexes in [`Report::items`].
pub struct Choice {
    /// The largest first.
    pub items: Vec<usize>,
    /// What is ticked before the user picks. Never what needs a look.
    pub ticked: HashSet<usize>,
    /// The user named none.
    pub is_all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Largest,
    /// What is safe, then what needs a look, then the others.
    Safest,
    /// By when it was last changed.
    Oldest,
}

impl Order {
    /// In the database.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Largest => "largest",
            Self::Safest => "safest",
            Self::Oldest => "oldest",
        }
    }

    pub(crate) fn from_store(text: &str) -> Option<Self> {
        let all = [Self::Largest, Self::Safest, Self::Oldest];
        all.into_iter().find(|order| order.as_str() == text)
    }
}

impl Report<'_> {
    /// What a list shows: all that can go, and what takes much space, whether it can go or not.
    pub fn rows(&self, order: Order) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(i, item)| {
            let can_go = matches!(item.group, Group::Safe | Group::Review);
            let is_all = !can_go && item.finding.path == self.folder;
            let has_row = (can_go || !item.is_small) && !is_all && Some(*i) != self.trash;
            item.counts() && has_row
        });
        let mut items: Vec<_> = items.map(|(i, _)| i).collect();
        self.sort(&mut items, order);
        items
    }

    pub fn sort(&self, items: &mut [usize], order: Order) {
        items.sort_by_key(|i| {
            let Item { group, finding, .. } = &self.items[*i];
            let first = match order {
                Order::Largest => 0,
                Order::Safest => match group {
                    Group::Safe => 0,
                    Group::Review => 1,
                    _ => 2,
                },
                Order::Oldest => finding.newest,
            };
            (first, finding.place())
        });
    }

    /// What takes space in this group and isn't in use, the largest first.
    pub fn in_group(&self, group: Group) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(_, item)| item.group == group && item.counts());
        let mut items: Vec<_> = items.map(|(i, _)| i).collect();
        items.sort_by_key(|i| self.items[*i].finding.place());
        items
    }

    /// What would be there too if no program used it, the largest first.
    pub fn in_use(&self) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(_, item)| {
            let can_go = matches!(item.group, Group::Safe | Group::Review);
            can_go && item.is_in_use() && item.finding.freed > 0
        });
        let mut items: Vec<_> = items.map(|(i, _)| i).collect();
        items.sort_by_key(|i| self.items[*i].finding.place());
        items
    }

    /// Of those that the user ticked in a list, the ones that this is enough for: they were
    /// `opened` now or before, or need no look before a tick. These can then be `confirmed` in a
    /// plan. Never call this for what nobody ticked.
    pub fn confirmed_by_tick(
        &self,
        ticked: &HashSet<usize>,
        opened: &HashSet<usize>,
    ) -> HashSet<usize> {
        let is_enough = |i: &&usize| {
            let item = &self.items[**i];
            let needs_no_look = item.is_explained_by_name || item.finding.entry.tick_in_list;
            opened.contains(i) || item.reviewed || needs_no_look
        };
        ticked.iter().filter(is_enough).copied().collect()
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
