//! Restores or deletes, and says what happened.

use std::cmp::Reverse;

use purgd_core::engine::{Engine, Failure, Trashed};
use purgd_core::store::{Action, Status};
use serde_json::json;

use super::list::{head, name};
use super::question::{Answer, Question, rows};
use crate::Outcome;
use crate::keys::Key;
use crate::moves::Moves;
use crate::rounds::{Round, Tried, Verb};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, red};
use crate::text::{count, names, shorten, size};

/// More are only counted, so that a large clean doesn't fill the window.
const MOST_NAMES: usize = 10;
/// The user's rules can have long ones, and paths can be longer still.
const LONGEST_NAME: usize = 40;

pub(super) struct Work<'w> {
    is_delete: bool,
    /// The largest first.
    items: Vec<&'w Trashed>,
    /// How much is in the Trash, if this comes from its list.
    all_bytes: Option<u64>,
    question: Question,
    moves: Moves,
}

impl<'w> Work<'w> {
    pub(super) fn new(
        is_delete: bool,
        mut items: Vec<&'w Trashed>,
        all_bytes: Option<u64>,
        screen: &Screen,
    ) -> Self {
        items.sort_by_key(|item| Reverse(item.bytes));
        let order = (0..items.len()).collect();
        Self {
            is_delete,
            moves: Moves::new(rows(&items, screen), order, 0),
            items,
            question: Question::new(all_bytes.is_some()),
            all_bytes,
        }
    }

    /// Shows exactly what would be deleted.
    pub(super) fn ask(&mut self, screen: &mut Screen) -> Answer {
        let picture = |work: &Self, screen: &Screen| {
            let below = work.question.lines(&work.items, screen);
            let rows = work.moves.asked(false, work.others(screen), screen);
            work.page(0, rows, below, screen)
        };
        let press = |work: &mut Self, key| {
            if matches!(key, Key::Up | Key::Down) {
                work.moves.scroll(key == Key::Down);
            }
            work.question.press(key)
        };
        let answer = screen.pick(self, &picture, &press);
        answer.unwrap_or(Answer::Leave)
    }

    /// How many lines there are around the rows. The same during and after the question, so that
    /// the rows stay.
    fn others(&self, screen: &Screen) -> usize {
        self.head(0, screen).len() + 2 + self.question.lines(&self.items, screen).len()
    }

    /// Above the rows, once so many bytes are `gone` from the Trash.
    fn head(&self, gone: u64, screen: &Screen) -> Vec<Line> {
        let left = self.all_bytes.map(|all| all.saturating_sub(gone));
        left.map_or(Vec::new(), |left| head(left, screen))
    }

    fn page(&self, gone: u64, rows: Vec<Line>, below: Vec<Line>, screen: &Screen) -> Vec<Line> {
        let gap = || vec![Vec::new()];
        [self.head(gone, screen), gap(), rows, gap(), below].concat()
    }

    /// Returns whether all of it was done. Without `has_rows` there is only the result.
    pub(super) fn run(&self, has_rows: bool, engine: &Engine, screen: &mut Screen) -> Outcome {
        let results = self.act(has_rows, engine, screen)?;
        self.tell(has_rows, &results, screen);
        let mut results = results.iter();
        Ok(results.len() == self.items.len() && results.all(|one| one.result == Status::Done))
    }

    pub(super) fn act(
        &self,
        has_rows: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Vec<Action>, Failure> {
        let name = match self.is_delete {
            true => "Deleting for good",
            false => "Restoring",
        };
        let picture = |sign: Span, screen: &Screen| {
            self.moving(has_rows, self.moves.progress(sign, name, screen), screen)
        };
        let mut number = 0;
        let mut on_item = |action: &Action| {
            self.moves.set(number, &action.result);
            number += 1;
        };
        screen.during(&engine.stop, &picture, || match self.is_delete {
            true => engine.delete(&self.items, &mut on_item),
            false => engine.restore(&self.items, &mut on_item),
        })
    }

    /// The rows as far as they are, with this line below them.
    fn moving(&self, has_rows: bool, below: Line, screen: &Screen) -> Vec<Line> {
        if !(has_rows && screen.has_room_for_more()) {
            return vec![below];
        }
        let rows = self.moves.moving(self.others(screen), screen);
        self.page(0, rows, vec![below], screen)
    }

    /// What is in the Trash after it. The rows stay until the list is there again.
    pub(super) fn look_again(
        &self,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Vec<Trashed>, Failure> {
        let picture = |sign: Span, screen: &Screen| {
            let line = vec![sign, plain("  Looking into the Trash")];
            self.moving(true, line, screen)
        };
        screen.during(&engine.stop, &picture, || engine.trash())
    }

    /// Of all `results`, for the list that is there again.
    pub(super) fn round(&self, results: Vec<Action>) -> Round {
        let mut round = Round {
            verb: match self.is_delete {
                true => Verb::Deleted,
                false => Verb::Restored,
            },
            done: Vec::new(),
            bytes: 0,
            stayed: Vec::new(),
            unlogged: Vec::new(),
            hints_trash: false,
            may_free_more: false,
        };
        for (item, action) in self.items.iter().zip(results) {
            let tried = Tried {
                path: item.file().to_owned(),
                name: name(item),
            };
            if action.result == Status::Done {
                round.done.push(tried);
                round.bytes += action.bytes;
            } else {
                round.stayed.push((tried, action.result.to_string()));
            }
            if action.unlogged.is_some() {
                round.unlogged.push(action);
            }
        }
        round
    }

    /// There are fewer `results` than items if it was stopped.
    pub(super) fn tell(&self, has_rows: bool, results: &[Action], screen: &mut Screen) {
        let has_rows = has_rows && screen.has_room_for_more();
        if screen.options.json {
            return screen.json(&json!(results));
        }
        let done: Vec<_> = self
            .items
            .iter()
            .zip(results)
            .filter(|(_, action)| action.result == Status::Done)
            .collect();
        let gone = done.iter().map(|(_, action)| action.bytes).sum();
        let bytes = size(gone);
        let items = count(done.len(), "item");
        let text = match self.is_delete {
            true if done.is_empty() => "Nothing was deleted.".to_owned(),
            false if done.is_empty() => "Nothing was restored.".to_owned(),
            true => format!("Deleted {bytes} for good, {items}"),
            false => format!("Restored {bytes}, {items}"),
        };
        let line = match done.is_empty() {
            true => vec![bold(text)],
            false => vec![green("✓  "), bold(text)],
        };
        if has_rows {
            let rows = self.moves.ended(Vec::new(), self.others(screen), screen);
            let lines = match rows.is_empty() {
                true => [self.head(gone, screen), vec![Vec::new(), line]].concat(),
                false => self.page(gone, rows, vec![line], screen),
            };
            screen.record(&lines);
        } else {
            screen.print(line);
            if !done.is_empty() && !screen.options.quiet {
                let done: Vec<_> = done.iter().map(|(item, _)| **item).collect();
                screen.print([plain("   "), dim(names_of(&done, screen))]);
            }
            let failed = results
                .iter()
                .filter(|action| action.result != Status::Done);
            let why = |action: &Action| format!("{}: {}", screen.tidy(&action.path), action.result);
            let failed = failed.map(why).collect();
            screen.few(&red("✕  "), failed, "left in the Trash.");
        }
        screen.warn_unlogged(results);
        if results.len() < self.items.len() {
            let left = count(self.items.len() - done.len(), "item");
            screen.warn(format!("Stopped. {items} done, {left} left in the Trash."));
        }
    }
}

/// The path says more if several have the same name.
fn names_of(done: &[&Trashed], screen: &Screen) -> String {
    let longest = match screen.is_piped() {
        true => usize::MAX,
        false => LONGEST_NAME.min(screen.inner()),
    };
    let name = |item: &&Trashed| {
        let same = done.iter().filter(|other| other.name == item.name);
        let name = item.name.clone().filter(|_| same.count() == 1);
        shorten(&name.unwrap_or_else(|| screen.tidy(&item.path)), longest)
    };
    let all: Vec<_> = done.iter().map(name).collect();
    names(&all, MOST_NAMES)
}

/// For a question or a list that ended with nothing done.
pub(super) fn nothing(screen: &mut Screen) -> Result<bool, Failure> {
    screen.print([dim("Nothing was deleted.")]);
    Ok(true)
}
