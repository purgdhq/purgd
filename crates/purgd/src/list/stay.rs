//! Keeps the list open after a clean, with what is left and where the user was.

use std::mem;
use std::path::PathBuf;
use std::time::Instant;

use purgd_core::engine::{Engine, Failure, Found, Holds, Order, Report};
use purgd_core::store::Action;

use super::tree::What;
use super::{End, List, QUICK};
use crate::duplicates;
use crate::rounds::Rounds;
use crate::screen::{Line, Screen, Span, plain};

/// What a clean left behind for the list after it.
pub(super) struct Next {
    pub(super) actions: Vec<Action>,
    /// The rows with what became of them, which stay until the list is there again.
    pub(super) picture: Vec<Line>,
    pub(super) spot: Spot,
}

impl Next {
    /// Until the list is there again. What takes less than a moment changes nothing in it.
    fn picture(&self) -> impl Fn(Span, &Screen) -> Vec<Line> {
        let began = Instant::now();
        move |sign, _| {
            let mut lines = self.picture.clone();
            if began.elapsed() >= QUICK {
                lines.pop();
                lines.push(vec![sign, plain("  Checking what is left")]);
            }
            lines
        }
    }
}

/// What was open, and where the user was.
pub(super) struct Spot {
    order: Order,
    /// Each in the one before it.
    open: Vec<Key>,
    /// The row that the user was on, then those that are the nearest to it.
    near: Vec<Key>,
}

/// Tells a row from the others, also in a list that is made again.
struct Key {
    /// More for a file and its copies: any of them can be the next one to go.
    paths: Vec<PathBuf>,
    name: String,
}

impl Key {
    fn is(&self, other: &Self) -> bool {
        match self.paths.is_empty() {
            true => other.paths.is_empty() && self.name == other.name,
            false => self.paths.iter().any(|path| other.paths.contains(path)),
        }
    }
}

/// Makes the list of what was found, for the first time or after a round.
pub type Make<'m> = &'m dyn for<'v> Fn(&'v Found<'v>, &'v Report<'v>, bool, &Screen) -> List<'v>;

/// Shows the list again after each clean. `None` once nothing is in it. If something is ticked at
/// first and the user `is_asked`, it starts with the question.
pub fn stay(
    found: &mut Found,
    rounds: &mut Rounds,
    is_asked: bool,
    make: Make,
    engine: &Engine,
    screen: &mut Screen,
) -> Result<Option<End>, Failure> {
    let mut last: Option<Next> = None;
    loop {
        let next = {
            let report = found.report();
            let mut list = make(found, &report, last.is_none(), screen);
            if list.is_empty() {
                return Ok(None);
            }
            let is_asked = is_asked && last.is_none() && list.is_ticked();
            list.rounds = mem::take(rounds);
            if let Some(last) = &last {
                list.go_on(last, engine, screen);
            }
            let end = list.open(is_asked, engine, screen);
            *rounds = mem::take(&mut list.rounds);
            match list.next.take() {
                Some((next, round)) => {
                    rounds.add(round);
                    next
                }
                None => return end.map(Some),
            }
        };
        screen.during(&engine.stop, &next.picture(), || {
            found.take_out(&next.actions);
            Ok::<_, Failure>(())
        })?;
        last = Some(next);
    }
}

/// Once the user leaves after at least one clean, or nothing is left. Then `none_left` says so.
pub fn end(
    rounds: &mut Rounds,
    none_left: Option<Line>,
    duplicates: u64,
    screen: &mut Screen,
) -> crate::Outcome {
    rounds.tell(screen);
    if let Some(line) = none_left {
        screen.print(line);
    }
    if !screen.is_stopped {
        if rounds.may_free_more {
            super::moving::say_more_is_free(rounds.bytes(), screen);
        }
        if duplicates > 0 && !rounds.is_nothing_done() {
            duplicates::advise("You also have", duplicates, screen);
        } else if rounds.hints_trash {
            super::moving::advise_trash(screen);
        }
    }
    rounds.forget_told();
    Ok(true)
}

impl List<'_> {
    pub(super) fn spot(&self) -> Spot {
        let nodes = &self.tree.nodes;
        // What is around something was added before it.
        let open = (0..nodes.nodes().len()).filter(|i| nodes[*i].is_open);
        Spot {
            order: self.order,
            open: open.map(|i| self.key(i)).collect(),
            near: nodes.nearest().map(|i| self.key(i)).collect(),
        }
    }

    fn key(&self, i: usize) -> Key {
        let finding = self.tree.finding(i);
        let paths = match self.tree.holds(i) {
            Some(Holds::Copies) => self.tree.members(i),
            _ => &[i],
        };
        let paths = paths.iter().map(|i| self.tree.finding(*i).path.clone());
        Key {
            paths: paths.filter(|path| !path.as_os_str().is_empty()).collect(),
            name: finding.entry.name.clone(),
        }
    }

    fn go_on(&mut self, last: &Next, engine: &Engine, screen: &mut Screen) {
        self.sort(last.spot.order);
        let nodes = self.tree.nodes.nodes().iter();
        if let Some(open) = nodes.clone().position(|node| node.is_open) {
            self.tree.nodes.turn_open(open, false);
        }
        let mut inside = self.tree.nodes.top().to_vec();
        for key in &last.spot.open {
            let same = inside.iter().find(|i| key.is(&self.key(**i)));
            let Some(i) = same.copied().filter(|i| self.tree.nodes[*i].opens) else {
                break;
            };
            if self.tree.nodes[i].parts.is_none() {
                let list = &*self;
                let parts = screen.during(&engine.stop, &last.picture(), || list.parts(i));
                // It says why it can't be read once the user opens it.
                let Ok(parts) = parts else { break };
                self.tree.add_parts(i, parts);
            }
            self.tree.nodes.turn_open(i, true);
            inside = self.tree.nodes[i].parts.clone().unwrap_or_default();
        }
        let rows = self.tree.nodes.rows().iter();
        let rows: Vec<_> = rows.map(|i| (*i, self.key(*i))).collect();
        let mut near = last.spot.near.iter();
        let near = near.find_map(|key| rows.iter().find(|(_, row)| key.is(row)));
        if let Some((i, _)) = near {
            self.tree.nodes.go_to(*i);
        }
    }

    /// Why the one that the card is about is still there, if it was tried.
    pub(super) fn why_stayed(&self, i: usize) -> Option<&str> {
        match self.tree.nodes[i].what {
            What::Item(_) | What::Part(_) | What::Best(_) => {
                self.rounds.why_stayed(&self.tree.finding(i).path)
            }
            _ => None,
        }
    }
}
