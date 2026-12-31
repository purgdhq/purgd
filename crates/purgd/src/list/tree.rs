//! What the list shows, at any depth, and what of it is ticked. Something inside is only worked out
//! once the user opens what is around it.

use std::collections::{HashMap, HashSet};
use std::mem;

use purgd_core::assess::Finding;
use purgd_core::catalog::Clean;
use purgd_core::engine::{Around, Found, Group, Holds, Kept, Order, Part, Report, Row, Shared};
use purgd_core::walker::now;

use crate::outline::Outline;

pub(super) enum What<'v> {
    /// By its number in the report.
    Item(usize),
    /// Boxed, as it is much larger.
    Part(Box<Part>),
    /// Stands for those inside, which are parts of its node.
    Around(Box<Around<'v>>),
    Best(&'v Finding<'static>),
    Shared(Box<Shared>),
    Kept(Box<Kept>),
}

impl<'v> What<'v> {
    fn of(row: Row<'v>) -> Self {
        match row {
            Row::Item(item) => Self::Item(item),
            Row::Around(all) => Self::Around(all),
            Row::Best(best) => Self::Best(best),
            Row::Shared(shared) => Self::Shared(shared),
            Row::Kept(kept) => Self::Kept(kept),
        }
    }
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
    /// Those whose card was open.
    seen: HashSet<usize>,
}

impl<'v> Tree<'v> {
    pub(super) fn new(
        found: &'v Found<'v>,
        report: &'v Report<'v>,
        rows: Vec<Row<'v>>,
        ticked: &HashSet<usize>,
    ) -> Self {
        let mut tree = Self {
            found,
            report,
            nodes: Outline::new(),
            seen: HashSet::new(),
        };
        for row in rows {
            tree.add(row);
        }
        for i in 0..tree.nodes.nodes().len() {
            let is_on = matches!(tree.nodes[i].what, What::Item(item) if ticked.contains(&item));
            tree.nodes[i].is_on = is_on;
        }
        tree
    }

    /// The last one. The list lays them all out once it sorts them.
    fn add(&mut self, mut row: Row<'v>) {
        let mut inside = Vec::new();
        match &mut row {
            Row::Around(all) => inside = mem::take(&mut all.rows),
            Row::Item(item) => {
                let mut apps = self.found.apps.iter();
                if let Some(app) = apps.find(|app| app.whole == *item) {
                    inside = app.items.iter().map(|item| Row::Item(*item)).collect();
                }
            }
            Row::Best(_) | Row::Shared(_) | Row::Kept(_) => {}
        }
        // Copies and what is in use are only to pick, or to look at.
        let is_plain = matches!(&row, Row::Around(all) if all.holds != Holds::Kind);
        let opens = |row: &Row| match row {
            Row::Item(item) => !is_plain && self.found.opens(&self.report.items[*item]),
            _ => false,
        };
        let inside: Vec<_> = inside
            .into_iter()
            .map(|row| (opens(&row), row))
            .map(|(opens, row)| (What::of(row), opens))
            .collect();
        let opens = opens(&row);
        let i = self.nodes.add(What::of(row), opens);
        if !inside.is_empty() {
            self.nodes.add_parts(i, inside);
        }
    }

    pub(super) fn sort(&mut self, order: Order) {
        let now = now();
        let mut top = self.nodes.top().to_vec();
        top.sort_by_cached_key(|i| {
            let last = match self.holds(*i) {
                Some(Holds::InUse) => 1,
                Some(Holds::Duplicates) => 2,
                Some(Holds::Apps) => 3,
                _ => 0,
            };
            (last, order.place(self.group(*i), self.finding(*i), now))
        });
        self.nodes.set_top(top);
    }

    /// Of the item that this is, or that it is inside.
    pub(super) fn group(&self, i: usize) -> Group {
        match &self.nodes[i].what {
            What::Item(item) => self.report.items[*item].group,
            What::Part(_) => self.group(self.nodes[i].outer.unwrap_or_default()),
            What::Around(all) => all.group,
            What::Best(_) => Group::Review,
            What::Shared(_) | What::Kept(_) => Group::Kept,
        }
    }

    pub(super) fn finding(&self, i: usize) -> &Finding<'_> {
        match &self.nodes[i].what {
            What::Item(item) => self.report.items[*item].finding,
            What::Part(part) => &part.finding,
            What::Around(all) => &all.finding,
            What::Shared(shared) => &shared.finding,
            What::Kept(kept) => &kept.finding,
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
        self.group(i).can_go() && self.holds(i).is_none()
    }

    /// What it stands for, if this is only a row around others.
    pub(super) fn holds(&self, i: usize) -> Option<Holds> {
        match &self.nodes[i].what {
            What::Around(all) => Some(all.holds),
            _ => None,
        }
    }

    /// The same of the row that this is right inside of.
    pub(super) fn held_by(&self, i: usize) -> Option<Holds> {
        self.nodes[i].outer.and_then(|outer| self.holds(outer))
    }

    /// The row of all that is in use, or one in it.
    pub(super) fn is_in_use(&self, i: usize) -> bool {
        [self.holds(i), self.held_by(i)].contains(&Some(Holds::InUse))
    }

    fn is_shared(&self, i: usize) -> bool {
        matches!(self.nodes[i].what, What::Shared(_))
    }

    /// Whether it is dim: it stays where it is.
    pub(super) fn is_kept(&self, i: usize) -> bool {
        self.is_last_copy(i) || self.is_shared(i)
    }

    /// The only copy that isn't ticked, so it stays. The plan holds that too.
    pub(super) fn is_last_copy(&self, i: usize) -> bool {
        let same = self.nodes[i].outer;
        let same = same.filter(|outer| self.holds(*outer) == Some(Holds::Copies));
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

    pub(super) fn is_running_app(&self, i: usize) -> bool {
        let app = self.finding(i).app.as_ref();
        self.group(i) == Group::App && app.is_some_and(|app| app.why_not_now().is_some())
    }

    /// What this row stands for, such as all of an app or all copies of a file.
    pub(super) fn members(&self, i: usize) -> &[usize] {
        let parts = self.nodes[i].parts.as_deref();
        let is_whole = self.group(i) == Group::App || self.holds(i).is_some();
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

    /// Whether it has a tick of its own.
    pub(super) fn can_tick(&self, i: usize) -> bool {
        self.can_go(i) && !self.is_last_copy(i) && !self.is_in_use(i)
    }

    fn can_go(&self, i: usize) -> bool {
        self.cannot_move(i).is_none()
            && matches!(self.finding(i).clean, Some(Clean::Trash | Clean::System(_)))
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
        // Shared space has no tick, and goes once all others do.
        let mut parts = self
            .members(i)
            .iter()
            .filter(|part| !self.is_shared(**part));
        let is_whole = match self.holds(i) {
            Some(Holds::Copies) => self.unticked(i) == 1,
            _ => !self.members(i).is_empty() && parts.all(|i| self.tick(*i, going) == Tick::All),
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
        let is_copies = self.holds(i) == Some(Holds::Copies);
        let parts = self.members(i).iter().skip(is_copies.into());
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
