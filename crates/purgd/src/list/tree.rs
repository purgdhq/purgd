//! What the list shows, at any depth, and what of it is ticked. Something inside is only worked out
//! once the user opens what is around it.

use std::collections::{HashMap, HashSet};

use purgd_core::assess::Finding;
use purgd_core::catalog::Clean;
use purgd_core::engine::{Found, Group, Order, Part, Report};
use purgd_core::walker::now;

use crate::outline::Outline;
use crate::text::count;

pub(super) enum What<'v> {
    /// By its number in the report.
    Item(usize),
    /// Boxed, as it is much larger.
    Part(Box<Part>),
    /// A file with all its copies inside. Only those can be ticked.
    Same(Box<Finding<'static>>),
    /// The copy in the best place, the first of them.
    Best(&'v Finding<'static>),
    /// All that programs use, with the items inside. None of it can be ticked.
    InUse(Box<Finding<'static>>),
    /// All duplicates, which have a list of their own.
    Duplicates(Box<Finding<'static>>),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tick {
    All,
    Some,
    None,
}

pub(super) struct Tree<'v> {
    pub(super) found: &'v Found<'v>,
    pub(super) report: &'v Report<'v>,
    /// Nothing that is ticked is inside something else that is ticked.
    pub(super) nodes: Outline<What<'v>>,
    /// How many folders and files are in those that the user was on.
    inside: HashMap<usize, (usize, usize)>,
    /// Those whose card was open.
    seen: HashSet<usize>,
}

impl<'v> Tree<'v> {
    pub(super) fn new(
        found: &'v Found<'v>,
        report: &'v Report<'v>,
        items: &[usize],
        ticked: &HashSet<usize>,
    ) -> Self {
        let mut nodes = Outline::new();
        let opens = |item: &usize| found.opens(&report.items[*item]);
        for item in items {
            let i = nodes.add(What::Item(*item), opens(item));
            nodes[i].is_on = ticked.contains(item);
        }
        for (i, item) in items.iter().enumerate() {
            if let Some(leaver) = found.apps.iter().find(|leaver| leaver.whole == *item) {
                let parts = leaver.items.iter();
                nodes.add_parts(i, parts.map(|item| (What::Item(*item), opens(item))));
                let parts = nodes[i].parts.clone().into_iter().flatten();
                for (part, item) in parts.zip(&leaver.items) {
                    nodes[part].is_on = ticked.contains(item);
                }
            }
        }
        Self::of(found, report, nodes)
    }

    fn of(found: &'v Found<'v>, report: &'v Report<'v>, mut nodes: Outline<What<'v>>) -> Self {
        nodes.lay_out();
        Self {
            found,
            report,
            nodes,
            inside: HashMap::new(),
            seen: HashSet::new(),
        }
    }

    /// By file, each with its copies, the one in the best place first.
    pub(super) fn of_duplicates(found: &'v Found<'v>, report: &'v Report<'v>) -> Self {
        let copies = report.copies().into_iter();
        let places: HashMap<_, _> = copies.map(|i| (&report.items[i].finding.path, i)).collect();
        let mut nodes = Outline::new();
        for same in found.same_files() {
            let others = same.others.iter().filter_map(|path| places.get(path));
            let others: Vec<_> = others.copied().collect();
            if others.is_empty() {
                continue;
            }
            let findings: Vec<_> = others.iter().map(|i| report.items[*i].finding).collect();
            let all = What::Same(Box::new(found.all_of(&same.best, &findings)));
            let i = nodes.add(all, true);
            let copies = [What::Best(&same.best)].into_iter();
            let copies = copies.chain(others.into_iter().map(What::Item));
            nodes.add_parts(i, copies.map(|what| (what, false)));
        }
        Self::of(found, report, nodes)
    }

    /// The last rows: what is in use, and where the duplicates are.
    pub(super) fn add_groups(&mut self) {
        let (found, report) = (self.found, self.report);
        let in_use = report.in_use();
        if !in_use.is_empty() {
            let name = format!("In use, {}", count(in_use.len(), "item"));
            let freed = in_use.iter().map(|i| (*i, report.items[*i].finding.freed));
            let bytes = found.bytes(&freed.collect::<Vec<_>>());
            let all = What::InUse(Box::new(Found::row(name, bytes)));
            let i = self.nodes.add(all, true);
            let items = in_use.into_iter().map(What::Item);
            self.nodes.add_parts(i, items.map(|what| (what, false)));
        }
        if report.duplicates.items > 0 {
            let all = Found::row("Duplicates".to_owned(), report.duplicates.bytes);
            self.nodes.add(What::Duplicates(Box::new(all)), false);
        }
        self.nodes.lay_out();
    }

    pub(super) fn sort(&mut self, order: Order) {
        let now = now();
        let mut top = self.nodes.top().to_vec();
        top.sort_by_key(|i| {
            let place = order.place(self.group(*i), self.finding(*i), now);
            (self.is_duplicates(*i), self.is_all_in_use(*i), place)
        });
        self.nodes.set_top(top);
    }

    /// Of the item that this is, or that it is inside.
    pub(super) fn group(&self, i: usize) -> Group {
        match self.nodes[i].what {
            What::Item(item) => self.report.items[item].group,
            What::Part(_) => self.group(self.nodes[i].outer.unwrap_or_default()),
            What::Same(_) | What::Best(_) => Group::Review,
            What::InUse(_) | What::Duplicates(_) => Group::Kept,
        }
    }

    pub(super) fn finding(&self, i: usize) -> &Finding<'_> {
        match &self.nodes[i].what {
            What::Item(item) => self.report.items[*item].finding,
            What::Part(part) => &part.finding,
            What::Same(all) | What::InUse(all) | What::Duplicates(all) => all,
            What::Best(best) => best,
        }
    }

    pub(super) fn cannot_move(&self, i: usize) -> Option<&'static str> {
        match &self.nodes[i].what {
            What::Item(item) => self.report.items[*item].cannot_move,
            What::Part(part) => part.cannot_move,
            _ => None,
        }
    }

    /// Whether purgd knows it and offers it, so that ticks on the whole are about all that is
    /// inside. Of everything else the user has to tick each thing themselves.
    pub(super) fn is_offered(&self, i: usize) -> bool {
        self.group(i).can_go() && !self.is_same(i)
    }

    /// A file with its copies.
    pub(super) fn is_same(&self, i: usize) -> bool {
        matches!(self.nodes[i].what, What::Same(_))
    }

    pub(super) fn is_duplicates(&self, i: usize) -> bool {
        matches!(self.nodes[i].what, What::Duplicates(_))
    }

    pub(super) fn is_all_in_use(&self, i: usize) -> bool {
        matches!(self.nodes[i].what, What::InUse(_))
    }

    /// The row of all that is in use, or one in it.
    pub(super) fn is_in_use(&self, i: usize) -> bool {
        let outer = self.nodes[i].outer;
        self.is_all_in_use(i) || outer.is_some_and(|outer| self.is_all_in_use(outer))
    }

    /// The only copy that isn't ticked, so it stays. The plan holds that too.
    pub(super) fn is_last_copy(&self, i: usize) -> bool {
        let same = self.nodes[i].outer.filter(|outer| self.is_same(*outer));
        same.is_some_and(|same| !self.nodes[i].is_on && self.unticked(same) == 1)
    }

    fn unticked(&self, same: usize) -> usize {
        let copies = self.members(same).iter();
        copies.filter(|copy| !self.nodes[**copy].is_on).count()
    }

    /// One that its package tool removes, and not the row that stands for all of it.
    pub(super) fn is_app(&self, i: usize) -> bool {
        let is_file = self
            .finding(i)
            .app
            .as_ref()
            .is_some_and(|app| app.is_file());
        self.group(i) == Group::App && self.can_tick(i) && !is_file
    }

    /// What this row stands for: all of an app, all copies of a file, or all in use.
    pub(super) fn members(&self, i: usize) -> &[usize] {
        let parts = self.nodes[i].parts.as_deref();
        let is_whole = self.group(i) == Group::App || self.is_same(i) || self.is_all_in_use(i);
        parts.filter(|_| is_whole).unwrap_or_default()
    }

    pub(super) fn needs_look_inside(&self, i: usize) -> bool {
        let mut parts = self.members(i).iter();
        parts.any(|part| self.group(*part) == Group::Review)
    }

    /// The row that says what goes: parts of what purgd offers go as one.
    pub(super) fn goes_as(&self, i: usize) -> usize {
        match (&self.nodes[i].what, self.nodes[i].outer) {
            (What::Part(_), Some(outer)) if self.is_offered(i) => outer,
            _ => i,
        }
    }

    pub(super) fn add_parts(&mut self, i: usize, parts: Vec<Part>) {
        let parts = parts.into_iter().map(|part| {
            let opens = part.opens;
            (What::Part(Box::new(part)), opens)
        });
        self.nodes.add_parts(i, parts);
    }

    pub(super) fn set_seen(&mut self, i: usize) {
        self.seen.insert(i);
    }

    pub(super) fn was_seen(&self, i: usize) -> bool {
        self.seen.contains(&i)
    }

    /// How many folders and files are in it, once the user was on it.
    pub(super) fn inside(&self, i: usize) -> Option<(usize, usize)> {
        self.inside.get(&i).copied()
    }

    pub(super) fn count_inside(&mut self, i: usize) {
        if self.nodes[i].opens && !self.inside.contains_key(&i) && self.members(i).is_empty() {
            let path = &self.finding(i).path;
            let inside = self.found.count_inside(path, self.report);
            self.inside.insert(i, inside);
        }
    }

    /// Whether it has a tick of its own.
    pub(super) fn can_tick(&self, i: usize) -> bool {
        self.can_go(i) && !self.is_last_copy(i) && !self.is_in_use(i)
    }

    fn can_go(&self, i: usize) -> bool {
        self.cannot_move(i).is_none() && self.finding(i).clean == Some(Clean::Trash)
    }

    /// Everything with a tick of its own.
    pub(super) fn ticked(&self) -> impl Iterator<Item = usize> {
        let nodes = self.nodes.nodes().iter().enumerate();
        nodes.filter(|(_, node)| node.is_on).map(|(i, _)| i)
    }

    /// The ticked one that this is inside of, so that it goes along.
    pub(super) fn goes_with(&self, i: usize) -> Option<usize> {
        let mut outer = self.nodes[i].outer;
        while let Some(i) = outer.filter(|i| !self.nodes[*i].is_on) {
            outer = self.nodes[i].outer;
        }
        outer
    }

    /// For everything with ticks inside, but not of its own: how much of it goes.
    pub(super) fn going_inside(&self) -> HashMap<usize, u64> {
        let mut going = HashMap::new();
        for i in self.ticked() {
            let bytes = self.finding(i).freed;
            let mut outer = self.nodes[i].outer;
            while let Some(i) = outer {
                *going.entry(i).or_default() += bytes;
                outer = self.nodes[i].outer;
            }
        }
        going
    }

    pub(super) fn tick(&self, i: usize, going: &HashMap<usize, u64>) -> Tick {
        let parts = self.members(i);
        let is_all = |part: &usize| self.tick(*part, going) == Tick::All;
        let is_whole = match self.is_same(i) {
            true => self.unticked(i) == 1,
            false => !parts.is_empty() && parts.iter().all(is_all),
        };
        if self.nodes[i].is_on || self.goes_with(i).is_some() || is_whole {
            Tick::All
        } else if going.contains_key(&i) {
            Tick::Some
        } else {
            Tick::None
        }
    }

    /// What Space is about here: this, or all that it stands for and that can go now. Of copies,
    /// the one in the best place stays.
    pub(super) fn to_tick(&self, i: usize) -> Vec<usize> {
        if self.can_tick(i) {
            return vec![i];
        }
        let is_free = |part: &&usize| {
            let in_use = &self.finding(**part).in_use;
            self.can_go(**part) && in_use.is_empty()
        };
        let parts = self.members(i).iter().skip(self.is_same(i).into());
        parts.filter(is_free).copied().collect()
    }

    /// Ticks or unticks it, with all under it. Returns whether that can be done.
    pub(super) fn space(&mut self, i: usize) -> bool {
        let all = self.to_tick(i);
        if self.goes_with(i).is_some() || all == [i] {
            self.turn(i);
            return true;
        } else if all.is_empty() {
            return false;
        }
        let is_on = !all.iter().all(|i| self.nodes[*i].is_on);
        self.untick_inside(i);
        all.iter().for_each(|i| self.nodes[*i].is_on = is_on);
        true
    }

    /// Only for what has a tick of its own, or goes already.
    fn turn(&mut self, i: usize) {
        if let Some(outer) = self.goes_with(i) {
            self.nodes[outer].is_on = false;
            // Everything else needs a tick of its own, so the others inside get none.
            if self.is_offered(outer) {
                for other in self.nodes[outer].parts.clone().into_iter().flatten() {
                    self.nodes[other].is_on = other != i;
                }
            }
            return;
        }
        let is_on = !self.nodes[i].is_on;
        self.untick_inside(i);
        self.nodes[i].is_on = is_on;
        let outer = self.nodes[i].outer.filter(|outer| self.is_offered(*outer));
        if let Some(outer) = outer {
            let mut parts = self.nodes[outer].parts.iter().flatten();
            if parts.all(|part| self.nodes[*part].is_on) {
                self.untick_inside(outer);
                self.nodes[outer].is_on = true;
            }
        }
    }

    /// All that belongs to apps and isn't Safe.
    pub(super) fn tick_what_needs_a_look(&mut self, is_on: bool) {
        for i in 0..self.nodes.nodes().len() {
            if self.group(i) == Group::Review && self.can_tick(i) {
                self.nodes[i].is_on = is_on;
            }
        }
    }

    fn untick_inside(&mut self, i: usize) {
        let mut next: Vec<_> = self.nodes[i].parts.iter().flatten().copied().collect();
        while let Some(i) = next.pop() {
            self.nodes[i].is_on = false;
            next.extend(self.nodes[i].parts.iter().flatten());
        }
    }
}
