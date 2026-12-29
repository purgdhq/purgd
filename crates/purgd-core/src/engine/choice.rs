//! What a clean is about, before anything is checked.

use std::collections::HashSet;

use super::{Group, Report};

/// Items are indexes in [`Report::items`].
pub struct Choice {
    /// In the order in which they are listed and move.
    pub items: Vec<usize>,
    /// Those that the user looked at, which Review needs.
    pub confirmed: HashSet<usize>,
    /// What is ticked before the user picks.
    pub ticked: HashSet<usize>,
    /// The user named none.
    pub is_all: bool,
}

impl Report<'_> {
    /// What takes space in this group and isn't in use, the largest first.
    pub fn in_group(&self, group: Group) -> Vec<usize> {
        let items = self.items.iter().enumerate();
        let items = items.filter(|(_, item)| item.group == group && item.counts());
        let mut items: Vec<_> = items.map(|(i, _)| i).collect();
        items.sort_by_key(|i| self.items[*i].finding.place());
        items
    }

    /// Of those that the user ticked in a list, the ones that need no look before that. They can
    /// then be `confirmed` in a plan. Never call this for what nobody ticked.
    pub fn confirmed_by_tick(&self, ticked: &HashSet<usize>) -> HashSet<usize> {
        let is_enough = |i: &&usize| self.items[**i].finding.entry.tick_in_list;
        ticked.iter().filter(is_enough).copied().collect()
    }

    /// The items that the user named, and those that they just `looked_at`. Without any, all Safe
    /// ones and what they looked at before, which isn't ticked. If nobody `is_asked`, a look from
    /// before doesn't count.
    pub fn choose(&self, named: &[usize], looked_at: &[usize], is_asked: bool) -> Choice {
        let is_all = named.is_empty() && looked_at.is_empty();
        let mut confirmed: HashSet<_> = looked_at.iter().copied().collect();
        let mut items: HashSet<_> = named.iter().chain(looked_at).copied().collect();
        let review = self.in_group(Group::Review).into_iter();
        let reviewed = review.filter(|i| is_asked && self.items[*i].reviewed);
        confirmed.extend(reviewed);
        if is_all {
            items.extend(self.in_group(Group::Safe));
        }
        let ticked = items.clone();
        if is_all {
            items.extend(&confirmed);
        }
        let mut items: Vec<_> = items.into_iter().collect();
        items.sort_by_key(|i| self.items[*i].finding.place_in_plan());
        Choice {
            items,
            confirmed,
            ticked,
            is_all,
        }
    }
}
