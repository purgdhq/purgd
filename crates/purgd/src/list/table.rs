//! The rows of the list and their columns.

use purgd_core::engine::{Group, Item};

use super::List;
use super::entry::{Entry, Piece, Tick};
use crate::moves::State;
use crate::screen::{Line, NAME, Screen, Span, bold, dim, green, plain, yellow};
use crate::text::{ago, count, cut, shorten, size, width_of};

/// Where the names start.
pub(super) const START: usize = 16;
const AGE: usize = 15;
/// The shortest path that says something.
pub(super) const PATH: usize = 20;

/// How wide each column is, with the gap after it.
pub(super) struct Columns {
    name: usize,
    kind: usize,
    age: usize,
    pub(super) note: usize,
}

impl Columns {
    pub(super) fn after_name(&self) -> usize {
        self.kind + self.age + self.note
    }
}

impl List<'_> {
    pub(super) fn name(&self, entry: &Entry) -> String {
        let finding = self.item(entry).finding;
        let path = finding.path.strip_prefix(&self.found.folder);
        match path {
            Ok(path) if self.is_folder && !path.as_os_str().is_empty() => {
                path.display().to_string()
            }
            _ if self.is_folder => {
                let name = finding.path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            _ => self.kind(entry),
        }
    }

    fn kind(&self, entry: &Entry) -> String {
        let finding = self.item(entry).finding;
        match self.opened.contains(&entry.item) {
            // Every byte was compared.
            true => finding.exact_name().to_owned(),
            false => finding.entry.name.clone(),
        }
    }

    /// The same for every state of the list, so that nothing moves to the side.
    pub(super) fn columns(&self, screen: &Screen) -> Columns {
        let names = self.entries.iter().flat_map(|entry| {
            let pieces = entry.pieces.iter().map(|piece| 2 + width_of(&piece.name));
            [width_of(&self.name(entry))].into_iter().chain(pieces)
        });
        let kinds = self.entries.iter().map(|entry| width_of(&self.kind(entry)));
        let widest = names.max().unwrap_or(0);
        if screen.is_piped() {
            return Columns {
                name: widest + if self.is_folder { 4 } else { 2 },
                kind: if self.is_folder {
                    kinds.max().unwrap_or(0) + 3
                } else {
                    0
                },
                age: AGE,
                note: usize::MAX / 2,
            };
        }
        let mut room = screen.width.saturating_sub(1 + START);
        let mut take = |width: usize| match width <= room {
            true => {
                room -= width;
                width
            }
            false => 0,
        };
        let name = match self.is_folder {
            true => widest.min(NAME) + 4,
            false => widest.clamp(24, NAME) + 2,
        };
        let name = take(name.min(screen.width.saturating_sub(1 + START)));
        let kind = match self.is_folder {
            true => take(kinds.max().unwrap_or(0).min(NAME) + 3),
            false => 0,
        };
        let age = take(AGE);
        let note = room;
        Columns {
            name,
            kind,
            age,
            note,
        }
    }

    pub(super) fn titles(&self, columns: &Columns) -> Line {
        let age = if columns.age > 0 { "Last changed" } else { "" };
        vec![
            plain(" ".repeat(6)),
            dim("Size").right(8),
            plain("  "),
            dim("Item").left(columns.name),
            dim("What it is").left(columns.kind),
            dim(age),
        ]
    }

    pub(super) fn row(
        &self,
        entry: &Entry,
        piece: Option<usize>,
        is_here: bool,
        state: Option<&State>,
        columns: &Columns,
        screen: &Screen,
    ) -> Line {
        let finding = self.item(entry).finding;
        let has_box = self.item(entry).group != Group::Yours || self.may_tick(entry, piece);
        let piece = piece.map(|piece| &entry.pieces[piece]);
        let tick = match piece {
            Some(piece) if piece.is_on => Tick::All,
            Some(_) => Tick::None,
            None => entry.tick(),
        };
        let mark = match (state, tick) {
            (Some(state @ (State::Done | State::Failed(_))), _) => state.sign(),
            (_, Tick::None) if !has_box => plain("   "),
            _ => self.mark(self.item(entry), tick),
        };
        let is_dim = matches!(state, Some(State::Done | State::NotChosen));
        let shade = if is_dim { dim } else { plain };
        let (name, bytes, changed) = match piece {
            Some(piece) => (format!("  {}", piece.name), piece.bytes(), piece.changed()),
            None => {
                // Once it moves, only what is ticked. The rest of it stays.
                let is_partly = state.is_some() && tick == Tick::Some;
                let on = entry.pieces.iter().filter(|piece| piece.is_on);
                let bytes = match is_partly {
                    true => on.map(Piece::bytes).sum(),
                    false => finding.freed,
                };
                (self.name(entry), bytes, finding.newest)
            }
        };
        let name = shorten(&name, columns.name.saturating_sub(2));
        let here = if is_here { " › " } else { "   " };
        let mut line = vec![
            bold(here),
            mark,
            shade(size(bytes)).right(8),
            plain("  "),
            shade(name).left(columns.name),
        ];
        if let Some(State::Failed(why)) = state {
            // It needs the rest of the row.
            line.push(plain(cut(&why.to_string(), columns.after_name())));
            return line;
        }
        let kind = if piece.is_none() {
            self.kind(entry)
        } else {
            String::new()
        };
        let age = if columns.age > 0 {
            ago(changed)
        } else {
            String::new()
        };
        let note = match (state, piece) {
            (Some(_), None) if tick == Tick::Some => stays(entry),
            (None, None) => self.row_note(entry, is_here, columns, screen),
            (None, Some(piece)) => piece.cannot_move().unwrap_or_default().to_owned(),
            _ => String::new(),
        };
        // A piece of it would say nothing.
        let note = Some(note).filter(|note| width_of(note) <= columns.note);
        line.extend([
            dim(shorten(&kind, columns.kind.saturating_sub(1))).left(columns.kind),
            dim(age).left(columns.age),
            dim(note.unwrap_or_default()),
        ]);
        line
    }

    /// Each has another sign, and what needs a look also another colour.
    fn mark(&self, item: &Item, tick: Tick) -> Span {
        let needs_look = item.group == Group::Review;
        let is_safe = item.group == Group::Safe;
        let on = if is_safe { green } else { yellow };
        match tick {
            Tick::All => on("[✓]"),
            Tick::Some => on("[-]"),
            Tick::None if needs_look => yellow("[!]"),
            Tick::None => dim("[ ]"),
        }
    }

    fn row_note(&self, entry: &Entry, is_here: bool, columns: &Columns, screen: &Screen) -> String {
        if entry.tick() == Tick::Some {
            return stays(entry);
        }
        let finding = self.item(entry).finding;
        if self.item(entry).group == Group::Yours && !entry.is_open && !entry.pieces.is_empty() {
            return format!("→ {} inside", entry.pieces.len());
        }
        if let Some(kind) = finding
            .entry
            .parts
            .as_ref()
            .filter(|_| !entry.pieces.is_empty())
        {
            let parts = entry.pieces.iter().map(|piece| piece.parts.len()).sum();
            return match entry.is_open {
                true => String::new(),
                false => format!("→ {}", count(parts, kind.trim_end_matches('s'))),
            };
        }
        match is_here && !self.is_folder && columns.note >= PATH {
            true => shorten(&screen.tidy(&finding.path), columns.note),
            false => String::new(),
        }
    }

    /// Without keys: every item, each with its path.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let columns = self.columns(screen);
        let rows = self.entries.iter().flat_map(|entry| {
            let mut line = self.row(entry, None, false, None, &columns, screen);
            let path = screen.tidy(&self.item(entry).finding.path);
            if columns.note >= PATH {
                line.pop();
                line.push(dim(shorten(&path, columns.note)));
                return vec![line];
            }
            let path = shorten(&path, screen.width.saturating_sub(4));
            vec![line, vec![plain("   "), dim(path)]]
        });
        [self.titles(&columns)].into_iter().chain(rows).collect()
    }
}

/// Of an item that goes in part. Empty if all of its parts go.
fn stays(entry: &Entry) -> String {
    let off = entry.pieces.iter().filter(|piece| !piece.is_on);
    match off.clone().next() {
        Some(_) => format!("{} stays", size(off.map(Piece::bytes).sum())),
        None => String::new(),
    }
}
