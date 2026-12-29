//! What a clean is about, before anything is checked.

use std::collections::HashSet;

use super::{Group, Report};

/// Items are indexes in [`Report::items`].
pub struct Choice {
    /// In the order in which they are listed and move.
    pub items: Vec<usize>,
    /// What is ticked before the user picks. Never what needs a look.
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
            let needs_no_look = item.group == Group::Yours || item.finding.entry.tick_in_list;
            opened.contains(i) || item.reviewed || needs_no_look
        };
        ticked.iter().filter(is_enough).copied().collect()
    }

    /// The items that the user named. Without any, all that can go, or only the Safe ones if
    /// nobody `is_asked`.
    pub fn choose(&self, named: &[usize], is_asked: bool) -> Choice {
        let is_all = named.is_empty();
        let mut items: HashSet<_> = named.iter().copied().collect();
        if is_all {
            items.extend(self.in_group(Group::Safe));
        }
        if is_all && is_asked {
            items.extend(self.in_group(Group::Review));
            items.extend(self.in_group(Group::Yours));
        }
        let mut items: Vec<_> = items.into_iter().collect();
        // What is in no sum is last.
        let is_yours = |i: usize| self.items[i].group == Group::Yours;
        items.sort_by_key(|i| (is_yours(*i), self.items[*i].finding.place_in_plan()));
        let is_safe = |i: &&usize| self.items[**i].group == Group::Safe;
        Choice {
            ticked: items.iter().filter(is_safe).copied().collect(),
            items,
            is_all,
        }
    }
}
