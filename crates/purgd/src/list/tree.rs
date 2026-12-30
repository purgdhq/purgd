//! What the list shows, at any depth, and what of it is ticked. Something inside is only worked out
//! once the user opens what is around it.

use std::collections::{HashMap, HashSet};

use purgd_core::assess::Finding;
use purgd_core::catalog::Clean;
use purgd_core::engine::{Found, Group, Order, Part, Report};
use purgd_core::walker::now;

use crate::text::count;

/// What `Tree::nodes` holds. Nothing that is ticked is inside something else that is ticked.
pub(super) struct Node<'v> {
    pub(super) what: What<'v>,
    outer: Option<usize>,
    pub(super) depth: usize,
    pub(super) opens: bool,
    /// How many folders and files are inside, once the user was on its row.
    pub(super) inside: Option<(usize, usize)>,
    parts: Option<Vec<usize>>,
    pub(super) is_open: bool,
    is_on: bool,
    /// Its card was open in this list.
    pub(super) was_seen: bool,
}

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
    nodes: Vec<Node<'v>>,
    top: Vec<usize>,
    /// The nodes that are visible, from top to bottom.
    rows: Vec<usize>,
}

impl<'v> Node<'v> {
    fn new(what: What<'v>, outer: Option<(usize, usize)>, opens: bool) -> Self {
        Self {
            what,
            outer: outer.map(|(outer, _)| outer),
            depth: outer.map_or(0, |(_, depth)| depth + 1),
            opens,
            inside: None,
            parts: None,
            is_open: false,
            is_on: false,
            was_seen: false,
        }
    }
}

impl<'v> Tree<'v> {
    pub(super) fn new(
        found: &'v Found<'v>,
        report: &'v Report<'v>,
        items: &[usize],
        ticked: &HashSet<usize>,
    ) -> Self {
        let node = |item: &usize, outer| Node {
            is_on: ticked.contains(item),
            ..Node::new(What::Item(*item), outer, found.opens(&report.items[*item]))
        };
        let mut nodes: Vec<_> = items.iter().map(|item| node(item, None)).collect();
        for (i, item) in items.iter().enumerate() {
            if let Some(leaver) = found.apps.iter().find(|leaver| leaver.whole == *item) {
                let first = nodes.len();
                nodes.extend(leaver.items.iter().map(|item| node(item, Some((i, 0)))));
                nodes[i].parts = Some((first..nodes.len()).collect());
                nodes[i].opens = true;
            }
        }
        let mut tree = Self {
            found,
            report,
            nodes,
            top: (0..items.len()).collect(),
            rows: Vec::new(),
        };
        tree.lay_out();
        tree
    }

    /// By file, each with its copies, the one in the best place first.
    pub(super) fn of_duplicates(found: &'v Found<'v>, report: &'v Report<'v>) -> Self {
        let copies = report.copies().into_iter();
        let places: HashMap<_, _> = copies.map(|i| (&report.items[i].finding.path, i)).collect();
        let (mut nodes, mut top) = (Vec::new(), Vec::new());
        for same in found.same_files() {
            let others = same.others.iter().filter_map(|path| places.get(path));
            let others: Vec<_> = others.copied().collect();
            if others.is_empty() {
                continue;
            }
            let i = nodes.len();
            top.push(i);
            let findings: Vec<_> = others.iter().map(|i| report.items[*i].finding).collect();
            let all = What::Same(Box::new(found.all_of(&same.best, &findings)));
            nodes.push(Node::new(all, None, true));
            let copies = [What::Best(&same.best)].into_iter();
            let copies = copies.chain(others.into_iter().map(What::Item));
            nodes.extend(copies.map(|what| Node::new(what, Some((i, 0)), false)));
            nodes[i].parts = Some((i + 1..nodes.len()).collect());
        }
        let mut tree = Self {
            found,
            report,
            nodes,
            top,
            rows: Vec::new(),
        };
        tree.lay_out();
        tree
    }

    /// The last rows: what is in use, and where the duplicates are.
    pub(super) fn add_groups(&mut self) {
        let (found, report) = (self.found, self.report);
        let in_use = report.in_use();
        if !in_use.is_empty() {
            let name = format!("In use, {}", count(in_use.len(), "item"));
            let freed = in_use.iter().map(|i| (*i, report.items[*i].finding.freed));
            let bytes = found.bytes(&freed.collect::<Vec<_>>());
            let i = self.nodes.len();
            self.top.push(i);
            let all = What::InUse(Box::new(Found::row(name, bytes)));
            self.nodes.push(Node::new(all, None, true));
            let items = in_use.into_iter().map(What::Item);
            let items = items.map(|what| Node::new(what, Some((i, 0)), false));
            self.nodes.extend(items);
            self.nodes[i].parts = Some((i + 1..self.nodes.len()).collect());
        }
        if report.duplicates.items > 0 {
            let all = Found::row("Duplicates".to_owned(), report.duplicates.bytes);
            self.top.push(self.nodes.len());
            let all = What::Duplicates(Box::new(all));
            self.nodes.push(Node::new(all, None, false));
        }
        self.lay_out();
    }

    pub(super) fn node(&self, i: usize) -> &Node<'v> {
        &self.nodes[i]
    }

    pub(super) fn rows(&self) -> &[usize] {
        &self.rows
    }

    pub(super) fn top(&self) -> &[usize] {
        &self.top
    }

    fn lay_out(&mut self) {
        let mut next: Vec<_> = self.top.iter().rev().copied().collect();
        self.rows.clear();
        while let Some(i) = next.pop() {
            self.rows.push(i);
            let node = &self.nodes[i];
            if node.is_open {
                next.extend(node.parts.iter().flatten().rev());
            }
        }
    }

    pub(super) fn sort(&mut self, order: Order) {
        let now = now();
        let mut top = self.top.clone();
        top.sort_by_key(|i| {
            let place = order.place(self.group(*i), self.finding(*i), now);
            (self.is_duplicates(*i), self.is_all_in_use(*i), place)
        });
        self.top = top;
        self.lay_out();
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

    /// What this is right inside of.
    pub(super) fn outer(&self, i: usize) -> Option<usize> {
        self.nodes[i].outer
    }

    pub(super) fn needs_parts(&self, i: usize) -> bool {
        self.nodes[i].opens && self.nodes[i].parts.is_none()
    }

    pub(super) fn add_parts(&mut self, i: usize, parts: Vec<Part>) {
        let first = self.nodes.len();
        let outer = Some((i, self.nodes[i].depth));
        self.nodes.extend(parts.into_iter().map(|part| {
            let opens = part.opens;
            Node::new(What::Part(Box::new(part)), outer, opens)
        }));
        self.nodes[i].parts = Some((first..self.nodes.len()).collect());
    }

    /// Closes every other, except those that it is in.
    pub(super) fn open(&mut self, i: usize) {
        self.nodes.iter_mut().for_each(|node| node.is_open = false);
        let mut next = Some(i);
        while let Some(i) = next {
            self.nodes[i].is_open = true;
            next = self.nodes[i].outer;
        }
        self.lay_out();
    }

    pub(super) fn open_all(&mut self) {
        self.nodes.iter_mut().for_each(|node| node.is_open = true);
        self.lay_out();
    }

    pub(super) fn close(&mut self, i: usize) {
        self.nodes[i].is_open = false;
        self.lay_out();
    }

    pub(super) fn set_seen(&mut self, i: usize) {
        self.nodes[i].was_seen = true;
    }

    pub(super) fn count_inside(&mut self, i: usize) {
        if self.nodes[i].opens && self.nodes[i].inside.is_none() && self.members(i).is_empty() {
            let path = &self.finding(i).path;
            self.nodes[i].inside = Some(self.found.count_inside(path, self.report));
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
        let nodes = self.nodes.iter().enumerate();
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
        for i in 0..self.nodes.len() {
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
