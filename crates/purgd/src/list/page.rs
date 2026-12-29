//! What is on the screen: the list with its keys or question, or one item.

use super::entry::Tick;
use super::moving::reason;
use super::table::{PATH, START};
use super::{List, View};
use crate::explain::card;
use crate::moves::Moves;
use crate::screen::picture::picking;
use crate::screen::{FEW, Line, Screen, Span, Style, bold, dim, label, next, plain, yellow};
use crate::text::shorten;

impl List<'_> {
    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        let View::Card(details) = &self.view else {
            return self.page(None, self.below_list(screen), screen);
        };
        let (entry, _) = self.here();
        let entry = &self.entries[entry];
        let keys = match (details.is_ok() && self.may_tick(entry, None), entry.tick()) {
            (false, _) => "Esc goes back, q leaves",
            (true, Tick::All) => "Space unticks it, Esc goes back, q leaves",
            (true, _) => "Space ticks it, Esc goes back, q leaves",
        };
        let parts = match details {
            Ok(details) => card(details, screen),
            Err(why) => {
                let name = label(self.name(entry));
                let why = vec![yellow("!  "), plain(format!("{} {}", why.error, why.next))];
                vec![vec![vec![name]], vec![why]]
            }
        };
        let head = self.head.iter().take(2).cloned();
        let card = screen.page(&parts).into_iter();
        let keys = screen.page(&[vec![vec![dim(keys)]]]);
        head.chain(card).chain(keys).collect()
    }

    /// The list, with something `below`. The rows on the screen only depend on the window, so they
    /// stay when what is below changes.
    pub(super) fn page(
        &self,
        moves: Option<&Moves>,
        below: Vec<Line>,
        screen: &Screen,
    ) -> Vec<Line> {
        let head = match screen.is_tall() {
            true => self.head.len(),
            false => self.head.len().min(2),
        };
        let columns = self.columns(screen);
        let states = moves.map(Moves::states);
        let mut lines = self.head[..head].to_vec();
        if let Some(line) = lines.get_mut(1).filter(|_| self.is_plan && moves.is_none()) {
            let hint = vec![dim("  r scans again")];
            // `paint` puts a space on both sides of the label.
            let used = 2 + line.iter().map(Span::width).sum::<usize>();
            line.extend(screen.first_that_fits(&[hint], used));
        }
        lines.extend([Vec::new(), self.titles(&columns)]);
        let start = lines.len();
        let rows = self.rows();
        for (i, (entry, piece)) in rows.iter().enumerate() {
            let state = states.as_ref().map(|states| &states[i]);
            let is_here = moves.is_none() && i == self.at;
            lines.push(self.row(
                &self.entries[*entry],
                *piece,
                is_here,
                state,
                &columns,
                screen,
            ));
        }
        let list = start..lines.len();
        let most = [self.keys(screen), self.question(screen)];
        let most = most.map(|lines| lines.len()).into_iter().max();
        let height = below.len();
        lines.extend(below);
        let missing = most.unwrap_or(0).saturating_sub(height);
        lines.extend(vec![Vec::new(); missing]);
        let following = |room| match moves {
            Some(moves) => moves.follow(room, self.at, rows.len()),
            None => picking(self.at, rows.len())(room),
        };
        let mut lines = screen.scroll(lines, list, rows.len(), START, &following);
        lines.truncate(lines.len() - missing);
        lines
    }

    fn below_list(&self, screen: &Screen) -> Vec<Line> {
        match self.view {
            View::Question => self.question(screen),
            _ => self.keys(screen),
        }
    }

    /// The path, if there is no room for it in the row, and what the checks say.
    fn notes(&self, screen: &Screen) -> Vec<Line> {
        let mut lines = Vec::new();
        if !self.is_folder && self.columns(screen).note < PATH {
            let (entry, _) = self.here();
            let path = screen.tidy(&self.item(&self.entries[entry]).finding.path);
            let room = screen.width.saturating_sub(4);
            lines.push(vec![plain("   "), dim(shorten(&path, room))]);
        }
        lines.push(Vec::new());
        let units = self.plan.as_ref().map(|plan| self.units(plan));
        let refused = units.iter().flatten();
        let refused = refused.filter_map(|unit| {
            let text = format!("{} stays. {}", screen.tidy(unit.path), reason(unit.step)?);
            Some(vec![yellow("!  "), plain(text)])
        });
        let refused: Vec<_> = refused.take(FEW).collect();
        let note = self.note.iter().cloned();
        let notes: Vec<_> = refused.into_iter().chain(note).collect();
        if !notes.is_empty() {
            let notes = notes.into_iter();
            lines.extend(notes.flat_map(|line| screen.fold(line, screen.width.saturating_sub(1))));
            lines.push(Vec::new());
        }
        lines
    }

    fn keys(&self, screen: &Screen) -> Vec<Line> {
        let first = match self.is_ticked() {
            true => {
                let bar = if screen.is_fancy { "┃ " } else { "" };
                next(format!("{bar}c cleans {}", self.ticked()))
            }
            false => dim("   Tick what can go, then c cleans it"),
        };
        let has_parts = self.entries.iter().any(|entry| !entry.pieces.is_empty());
        let opens = if has_parts { " → opens," } else { "" };
        let keys = format!("↑↓ move,{opens} Space ticks, Enter explains, q leaves");
        let mut lines = self.notes(screen);
        lines.push(vec![first]);
        lines.extend(screen.fold(
            vec![plain("   "), dim(keys)],
            screen.width.saturating_sub(1),
        ));
        lines
    }

    fn question(&self, screen: &Screen) -> Vec<Line> {
        let question = [plain("Move "), bold(self.ticked()), plain(" to the Trash?")];
        let buttons = [(Style::Danger, "Move to Trash"), (Style::Button, "Cancel")];
        let mut lines = self.notes(screen);
        lines.extend(screen.with_buttons(&question, &buttons, self.button));
        let keys = dim("Enter confirms, Esc goes back to the list");
        lines.extend(screen.fold(vec![plain("   "), keys], screen.width.saturating_sub(1)));
        lines
    }
}
