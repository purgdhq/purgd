//! The Trash as a list, with or without keys.

use purgd_core::engine::Trashed;

use super::Next;
use crate::keys::Key;
use crate::screen::rows::{Columns, START};
use crate::screen::{Line, Screen, Span, bold, dim, label, plain};
use crate::text::{count, size, width_of};

/// After where it was.
const NOT_OURS: &str = ", not moved by purgd";

/// The Trash with keys.
pub(super) struct List {
    all: Vec<Trashed>,
    is_on: Vec<bool>,
    at: usize,
}

impl List {
    pub(super) fn new(all: Vec<Trashed>) -> Self {
        let (is_on, at) = (vec![false; all.len()], 0);
        Self { all, is_on, at }
    }

    pub(super) fn ticked(&self) -> Vec<&Trashed> {
        let all = self.all.iter().zip(&self.is_on);
        all.filter(|(_, is_on)| **is_on)
            .map(|(item, _)| item)
            .collect()
    }

    pub(super) fn press(&mut self, key: Key) -> Option<Next> {
        match key {
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Down => self.at = (self.at + 1).min(self.all.len() - 1),
            Key::Char(' ') => self.is_on[self.at] ^= true,
            Key::Char('r') if self.is_on.contains(&true) => return Some(Next::Restore),
            Key::Char('d') if self.is_on.contains(&true) => return Some(Next::Delete),
            Key::Escape | Key::Char('q') => return Some(Next::Leave),
            _ => {}
        }
        None
    }

    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        let columns = columns(&self.all, screen);
        let mut lines = head(all_bytes(&self.all), screen);
        lines.extend([Vec::new(), columns.titles("Moved")]);
        let below = self.below(screen);
        let has_count = self.all.len() > 1;
        let room = screen.room(lines.len() + usize::from(has_count) + below.len());
        let first = screen.first_row(self.at, self.all.len(), room);
        let rows = self.all.iter().zip(&self.is_on).enumerate();
        let rows = rows.skip(first).take(room).map(|(i, (item, is_on))| {
            let mark = if *is_on { bold("[✓]") } else { dim("[ ]") };
            row(item, i == self.at, mark, &columns)
        });
        lines.extend(rows);
        if has_count {
            let all = self.all.len();
            let how_many = match room < all {
                true => format!("{room} of {all}"),
                false => count(all, "item"),
            };
            lines.push(vec![dim(" ".repeat(START) + &how_many)]);
        }
        lines.extend(below);
        lines
    }

    fn below(&self, screen: &Screen) -> Vec<Line> {
        let here = &self.all[self.at];
        let by = if here.is_ours() { "" } else { NOT_OURS };
        let about = screen.about_row("Was at ", &screen.tidy(&here.path), by);
        let ticked = self.ticked();
        let step = match ticked.is_empty() {
            true => Err("Tick what you want back, then r restores it"),
            false => Ok(format!("r restores {}", sum(&ticked))),
        };
        let keys = screen.about_keys("↑↓ move, Space ticks, d deletes for good, q leaves");
        let about = vec![Vec::new(), about, Vec::new(), screen.first_step(step)];
        [about, keys].concat()
    }
}

/// "2 items, 1.7 GB".
pub(super) fn sum(items: &[&Trashed]) -> String {
    let bytes = items.iter().map(|item| item.bytes).sum();
    format!("{}, {}", count(items.len(), "item"), size(bytes))
}

pub(super) fn all_bytes(all: &[Trashed]) -> u64 {
    all.iter().map(|item| item.bytes).sum()
}

/// With what is in it now.
pub(super) fn head(bytes: u64, screen: &Screen) -> Vec<Line> {
    let mut head = vec![plain("   "), label("Trash"), plain("  ")];
    let text = match bytes {
        0 => "It is empty.",
        _ => {
            head.extend([bold(size(bytes)), plain("  ")]);
            "It still takes space until you empty it."
        }
    };
    // `paint` puts a space on both sides of the label.
    let used = 2 + head.iter().map(Span::width).sum::<usize>();
    head.extend(match screen.is_piped() {
        true => vec![dim(text)],
        false => screen.first_that_fits(&[vec![dim(text)]], used),
    });
    vec![Vec::new(), head]
}

/// What purgd didn't move only has the name that it had.
fn name(item: &Trashed) -> String {
    let file = item.path.file_name().unwrap_or(item.path.as_os_str());
    let name = item.name.clone();
    name.unwrap_or_else(|| file.to_string_lossy().into_owned())
}

fn columns(all: &[Trashed], screen: &Screen) -> Columns {
    let widest = all.iter().map(|item| width_of(&name(item))).max();
    Columns::new(widest.unwrap_or(0), screen)
}

fn row(item: &Trashed, is_here: bool, mark: Span, columns: &Columns) -> Line {
    columns.row(is_here, mark, item.bytes, &name(item), item.moved)
}

/// Without keys: each with where it was.
pub(super) fn table(all: &[Trashed], screen: &Screen) -> Vec<Line> {
    let columns = columns(all, screen);
    let rows = all.iter().flat_map(|item| {
        let row = row(item, false, plain(""), &columns);
        let by = if item.is_ours() { "" } else { NOT_OURS };
        screen.row_with_path(row, &(screen.tidy(&item.path) + by))
    });
    let titles = [Vec::new(), columns.titles("Moved")];
    let head = head(all_bytes(all), screen);
    head.into_iter().chain(titles).chain(rows).collect()
}
