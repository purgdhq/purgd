//! Restores or deletes, and says what happened.

use std::iter;

use purgd_core::engine::{Engine, Failure, Trashed};
use purgd_core::store::{Action, Status};
use serde_json::json;

use super::question::{listed, question};
use crate::Outcome;
use crate::moves::{Moves, State};
use crate::screen::picture::{Pick, after_question};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, red};
use crate::text::{count, names, shorten, size};

/// More are only counted, so that a large clean doesn't fill the window.
const MOST_NAMES: usize = 10;
/// The user's rules can have long ones, and paths can be longer still.
const LONGEST_NAME: usize = 40;

/// What is on the screen meanwhile, with a line about how far it is.
type Picture<'p> = &'p dyn Fn(Line, &Screen) -> Vec<Line>;

pub(super) struct Work<'w> {
    is_delete: bool,
    items: Vec<&'w Trashed>,
    pub(super) moves: Moves,
}

impl<'w> Work<'w> {
    /// In a list of its own.
    pub(super) fn new(is_delete: bool, items: Vec<&'w Trashed>) -> Self {
        let pick = Pick::new(vec![true; items.len()], true);
        Self::in_list(is_delete, items, &pick)
    }

    /// The `items` are the ticked rows.
    pub(super) fn in_list(is_delete: bool, items: Vec<&'w Trashed>, pick: &Pick) -> Self {
        let states = pick.is_on.iter().map(|is_on| match is_on {
            true => State::Waiting,
            false => State::NotChosen,
        });
        let rows = (0..pick.is_on.len()).filter(|i| pick.is_on[*i]);
        Self {
            is_delete,
            items,
            moves: Moves::new(states.collect(), rows.map(|row| vec![row]).collect()),
        }
    }

    /// `then` still belongs to it, so the picture stays until it is done.
    pub(super) fn run<T: Send>(
        &self,
        engine: &Engine,
        screen: &mut Screen,
        picture: Picture,
        then: impl FnOnce() -> T + Send,
    ) -> Result<(Done, T), Failure> {
        let name = match self.is_delete {
            true => "Deleting for good",
            false => "Restoring",
        };
        let picture = |sign: Span, screen: &Screen| {
            let progress = self.moves.progress(sign, name, "", screen);
            picture(progress, screen)
        };
        let mut number = 0;
        let mut on_item = |action: &Action| {
            self.moves.set(number, &action.result);
            number += 1;
        };
        screen.during(&engine.stop, &picture, || {
            let results = match self.is_delete {
                true => engine.delete(&self.items, &mut on_item),
                false => engine.restore(&self.items, &mut on_item),
            }?;
            // Fewer than the items if it was stopped.
            let results = results.into_iter().map(Some).chain(iter::repeat(None));
            let items = self.items.iter().map(|item| (*item).clone());
            let done = Done {
                is_delete: self.is_delete,
                items: items.zip(results).collect(),
            };
            Ok((done, then()))
        })
    }

    /// The list of the question, with `last` where that was.
    pub(super) fn deleting(&self, pick: &Pick, last: Line, screen: &Screen) -> Vec<Line> {
        let question = question(&self.items, pick, screen);
        let height = question.len();
        let (at, length) = (pick.at.unwrap_or(0), self.items.len());
        let follow = |room| self.moves.follow(room, at, length);
        let states = self.moves.states();
        let lines = listed(&self.items, pick, Some(&states), question, &follow, screen);
        after_question(lines, height, vec![last])
    }
}

pub(super) struct Done {
    is_delete: bool,
    /// Without an `Action` if it was stopped before that one.
    pub(super) items: Vec<(Trashed, Option<Action>)>,
}

/// What was restored, and what was deleted, as one each.
pub(super) fn together(all: Vec<Done>) -> Vec<Done> {
    let mut kinds: Vec<Done> = Vec::new();
    for done in all {
        // Only what failed can be there again, and now something else happened to it.
        let is_again = |old: &Trashed| done.items.iter().any(|(new, _)| new.is_same(old));
        for kind in &mut kinds {
            kind.items.retain(|(item, _)| !is_again(item));
        }
        match kinds
            .iter_mut()
            .find(|kind| kind.is_delete == done.is_delete)
        {
            Some(kind) => kind.items.extend(done.items),
            None => kinds.push(done),
        }
    }
    kinds.retain(|kind| !kind.items.is_empty());
    kinds
}

impl Done {
    fn results(&self) -> impl Iterator<Item = &Action> {
        self.items.iter().filter_map(|(_, action)| action.as_ref())
    }

    fn good(&self) -> impl Iterator<Item = &Action> {
        self.results()
            .filter(|action| action.result == Status::Done)
    }

    pub(super) fn is_whole(&self) -> bool {
        self.good().count() == self.items.len()
    }

    /// Of what was done. The path says more if several have the same name.
    fn names(&self, screen: &Screen) -> String {
        let is_done = |action: &Action| action.result == Status::Done;
        let done = self.items.iter();
        let done = done.filter(|(_, action)| action.as_ref().is_some_and(is_done));
        let done: Vec<_> = done.map(|(item, _)| item).collect();
        let longest = match screen.is_piped() {
            true => usize::MAX,
            false => LONGEST_NAME.min(screen.inner()),
        };
        let name = |item: &Trashed| {
            let same = done.iter().filter(|other| other.name == item.name);
            let name = item.name.clone().filter(|_| same.count() == 1);
            shorten(&name.unwrap_or_else(|| screen.tidy(&item.path)), longest)
        };
        let all: Vec<_> = done.iter().map(|item| name(item)).collect();
        names(&all, MOST_NAMES, " and ")
    }

    pub(super) fn line(&self) -> Line {
        let bytes = size(self.good().map(|action| action.bytes).sum());
        let number = self.good().count();
        let items = count(number, "item");
        let text = match self.is_delete {
            true if number == 0 => return vec![bold("Nothing was deleted.")],
            false if number == 0 => return vec![bold("Nothing was restored.")],
            true => format!("Deleted {bytes} for good, {items}"),
            false => format!("Restored {bytes}, {items}"),
        };
        vec![green("✓  "), plain(text)]
    }

    /// Without a list.
    pub(super) fn tell(&self, screen: &mut Screen) -> Outcome {
        if screen.options.json {
            screen.json(&json!(self.results().collect::<Vec<_>>()));
            return Ok(self.is_whole());
        }
        if self.good().next().is_some() {
            screen.print(self.line());
            if !screen.options.quiet {
                screen.print([plain("   "), dim(self.names(screen))]);
            }
        }
        let failed = self.results().filter(|a| a.result != Status::Done);
        self.tell_rest(failed, screen);
        Ok(self.is_whole())
    }

    /// What `failed`, and what else there is to know.
    pub(super) fn tell_rest<'d>(
        &'d self,
        failed: impl Iterator<Item = &'d Action>,
        screen: &mut Screen,
    ) {
        let why = |action: &Action| format!("{}: {}", screen.tidy(&action.path), action.result);
        let failed = failed.map(why).collect();
        screen.few(&red("✕  "), failed, "left in the Trash.");
        screen.warn_unlogged(self.results());
        if self.results().count() < self.items.len() {
            let done = self.good().count();
            let left = count(self.items.len() - done, "item");
            let done = count(done, "item");
            screen.warn(format!("Stopped. {done} done, {left} left in the Trash."));
        }
    }
}
