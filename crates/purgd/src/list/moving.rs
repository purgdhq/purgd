//! What is ticked, as the plan has it, and its move to the Trash.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Failure, Group, Reason};
use purgd_core::store::{Action, Status};
use serde_json::json;

use super::entry::{Entry, Piece, Tick};
use super::{List, View};
use crate::Outcome;
use crate::moves::{Moves, State};
use crate::screen::{Screen, Span, bold, dim, green, red};
use crate::text::{count, size, width_of};

/// What of an item or a piece moves.
pub(super) struct Unit<'l> {
    pub(super) path: &'l Path,
    pub(super) bytes: u64,
    /// The row of the item, and then the one of the piece if that is shown.
    pub(super) rows: Vec<usize>,
    pub(super) step: &'l Step,
}

impl Unit<'_> {
    fn is_ready(&self) -> bool {
        *self.step == Step::Ready
    }
}

impl List<'_> {
    /// Of the plan, in its order.
    pub(super) fn units<'l>(&self, plan: &'l Plan) -> Vec<Unit<'l>> {
        let rows = self.rows();
        let units = plan.items.iter().filter_map(|planned| {
            let path = &*planned.path;
            let holds = |piece: &Piece| piece.parts.iter().any(|part| part.path() == path);
            let is_whole = |entry: &Entry| self.item(entry).finding.path == path;
            let mut entries = self.entries.iter();
            let i = entries.position(|entry| is_whole(entry) || entry.pieces.iter().any(holds))?;
            let entry = &self.entries[i];
            let its_rows = rows.iter().enumerate().filter(|(_, (row, piece))| {
                let is_in = |piece: usize| is_whole(entry) || holds(&entry.pieces[piece]);
                *row == i && piece.is_none_or(is_in)
            });
            Some(Unit {
                path,
                bytes: planned.bytes,
                rows: its_rows.map(|(row, _)| row).collect(),
                step: &planned.step,
            })
        });
        units.collect()
    }

    /// The space that these free, and how many items they are.
    fn sum<'l>(&self, units: impl Iterator<Item = &'l Unit<'l>>) -> (u64, usize) {
        let rows = self.rows();
        let (mut whole, mut parts, mut items) = (Vec::new(), 0, HashSet::new());
        for unit in units {
            let entry = &self.entries[rows[unit.rows[0]].0];
            // The user's own files are an item each.
            items.insert(match self.item(entry).group {
                Group::Yours => unit.path,
                _ => &self.item(entry).finding.path,
            });
            match self.item(entry).finding.path == unit.path {
                true => whole.push((entry.item, unit.bytes)),
                false => parts += unit.bytes,
            }
        }
        (self.found.bytes(&whole) + parts, items.len())
    }

    /// "18 items, 14.8 GB".
    pub(super) fn ticked(&self) -> String {
        let (bytes, items) = match (&self.view, &self.plan) {
            (View::Question, Some(plan)) => {
                let units = self.units(plan);
                self.sum(units.iter().filter(|unit| unit.is_ready()))
            }
            _ => {
                let on = self.entries.iter();
                let on: Vec<_> = on.filter(|entry| entry.tick() != Tick::None).collect();
                let whole = on.iter().filter(|entry| entry.tick() == Tick::All);
                let whole = whole.map(|entry| (entry.item, self.item(entry).finding.freed));
                let some = on.iter().filter(|entry| entry.tick() == Tick::Some);
                let some = some.flat_map(|entry| &entry.pieces);
                let some = some.filter(|piece| piece.is_on).map(Piece::bytes);
                let whole: Vec<_> = whole.collect();
                let items = on.iter().map(|entry| match self.item(entry).group {
                    Group::Yours => entry.pieces.iter().filter(|piece| piece.is_on).count(),
                    _ => 1,
                });
                (self.found.bytes(&whole) + some.sum::<u64>(), items.sum())
            }
        };
        format!("{}, {}", count(items, "item"), size(bytes))
    }

    /// Moves what was planned. Returns whether all of it moved.
    pub fn clean(&mut self, engine: &Engine, screen: &mut Screen) -> Outcome {
        let has_list = screen.has_room_for_more();
        let plan = self.plan.take().unwrap_or_else(|| self.plan());
        self.view = View::List;
        self.note = None;
        let units = self.units(&plan);
        let mut states = vec![State::NotChosen; self.rows().len()];
        for unit in &units {
            let state = reason(unit.step).map_or(State::Waiting, State::Failed);
            unit.rows
                .iter()
                .for_each(|row| states[*row] = state.clone());
        }
        let ready: Vec<_> = units.iter().filter(|unit| unit.is_ready()).collect();
        let order = ready.iter().map(|unit| unit.rows.clone());
        let moves = Moves::new(states, order.collect());
        let picture = |sign: Span, screen: &Screen| {
            let note = ", each checked again first";
            let progress = moves.progress(sign, "Moving to the Trash", note, screen);
            match has_list {
                true => self.page(Some(&moves), vec![Vec::new(), progress], screen),
                false => vec![progress],
            }
        };
        let results = screen.during(&engine.stop, &picture, || {
            let mut number = 0;
            engine.clean(&plan, &mut |action| {
                moves.set(number, &action.result);
                number += 1;
            })
        })?;
        let done = ready.iter().zip(&results);
        let done = done.filter(|(_, action)| action.result == Status::Done);
        let (bytes, items) = self.sum(done.map(|(unit, _)| *unit));
        let refused = units
            .iter()
            .filter_map(|unit| Some((unit, reason(unit.step)?)));
        let failed = ready.iter().zip(&results);
        let failed = failed.filter_map(|(unit, action)| match &action.result {
            Status::Failed(why) => Some((*unit, why.clone().into())),
            _ => None,
        });
        let failed: Vec<(&Unit, Reason)> = refused.chain(failed).collect();
        let is_whole = failed.is_empty() && self.left.is_empty();
        let mut left = self.left.clone();
        if screen.options.json {
            left.extend(
                failed
                    .into_iter()
                    .map(|(unit, why)| (unit.path.to_owned(), why)),
            );
            let not_tried = ready.iter().skip(results.len());
            let stopped = || Failure::new("Stopped.", "").into();
            left.extend(not_tried.map(|unit| (unit.path.to_owned(), stopped())));
            let done = results
                .iter()
                .filter(|action| action.result == Status::Done);
            screen.json(&as_json(bytes, &done.collect::<Vec<_>>(), &left));
            return Ok(is_whole);
        }
        let result = match items {
            0 => vec![bold("Nothing was moved.")],
            _ => {
                let items = count(items, "item");
                let text = format!("Moved {}, {items} to the Trash", size(bytes));
                vec![green("✓  "), bold(text)]
            }
        };
        match has_list {
            true => screen.record(&self.page(Some(&moves), vec![Vec::new(), result], screen)),
            false => screen.print(result),
        }
        // Its row says it, if that is on the screen and has room for all of it.
        let room = self.columns(screen).after_name();
        let is_said = |(unit, why): &(&Unit, Reason)| {
            let is_in_view = unit.rows.last().is_some_and(|row| moves.is_in_view(*row));
            has_list && is_in_view && width_of(&why.to_string()) <= room
        };
        let unsaid = failed.into_iter().filter(|failed| !is_said(failed));
        left.extend(unsaid.map(|(unit, why)| (unit.path.to_owned(), why)));
        let notes = left.iter();
        let notes = notes.map(|(path, why)| format!("{} left as is. {why}", screen.tidy(path)));
        let notes = notes.collect();
        screen.few(&red("✕  "), notes, "left as is.");
        if results.len() < ready.len() {
            let text = match ready.len() - results.len() {
                1 => "1 item stays where it was.".to_owned(),
                left => format!("{} stay where they were.", count(left, "item")),
            };
            screen.warn(format!("Stopped. {text}"));
        }
        screen.warn_unlogged(&results);
        if items > 0 && plan.may_free_more && !screen.options.quiet {
            let text = "Some of the moved files share space with other files, so more than";
            let text = format!("{text} {} may be freed.", size(bytes));
            screen.print([dim(text)]);
        }
        Ok(is_whole)
    }
}

/// Why it can't go.
pub fn reason(step: &Step) -> Option<Reason> {
    match step {
        Step::Ready => None,
        Step::Run(command) => {
            let text = format!("Run this yourself: {command}");
            Some(Failure::new(text, "").into())
        }
        Step::Refused(reason) => Some(reason.clone()),
    }
}

pub fn as_json(bytes: u64, moved: &[&Action], left: &[(PathBuf, Reason)]) -> serde_json::Value {
    let left = left.iter().map(
        |(path, reason)| json!({ "path": path.to_string_lossy(), "reason": reason.to_string() }),
    );
    let left: Vec<_> = left.collect();
    json!({ "moved_bytes": bytes, "moved": moved, "left": left })
}
