//! The Trash as a list, with or without keys.

use std::cmp::Reverse;
use std::collections::HashMap;

use purgd_core::engine::{Engine, Inside, Trashed};

use super::Next;
use crate::keys::Key;
use crate::screen::rows::{AGE, Columns, Place, Sorted};
use crate::screen::{Line, Screen, Span, bold, dim, label, plain, width_of_line, yellow};
use crate::text::{ago, count, size, width_of};

const NEWEST: Sorted = Sorted::Time("newest first");

/// After where it was.
const NOT_OURS: &str = ", not moved by purgd";

/// The Trash with keys.
pub(super) struct List {
    /// The newest first.
    all: Vec<Trashed>,
    is_on: Vec<bool>,
    /// What is in the ones that were opened.
    inside: HashMap<usize, Vec<Inside>>,
    /// Only one at a time.
    open: Option<usize>,
    /// From top to bottom.
    rows: Vec<Row>,
    at: usize,
    is_by_size: bool,
    /// Why it didn't open, until the next key.
    refused: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
struct Row {
    item: usize,
    /// Only to look at: one of the things in the item.
    inside: Option<usize>,
}

impl Row {
    fn of(item: usize) -> Self {
        let inside = None;
        Self { item, inside }
    }
}

impl List {
    pub(super) fn new(all: Vec<Trashed>) -> Self {
        let mut list = Self {
            is_on: vec![false; all.len()],
            all,
            inside: HashMap::new(),
            open: None,
            rows: Vec::new(),
            at: 0,
            is_by_size: false,
            refused: None,
        };
        list.lay_out();
        list
    }

    fn lay_out(&mut self) {
        let mut items: Vec<_> = (0..self.all.len()).collect();
        if self.is_by_size {
            items.sort_by_key(|i| Reverse(self.all[*i].bytes));
        }
        self.rows.clear();
        for item in items {
            self.rows.push(Row::of(item));
            if self.open == Some(item) {
                let inside = 0..self.inside[&item].len();
                let inside = inside.map(Some);
                self.rows.extend(inside.map(|inside| Row { item, inside }));
            }
        }
    }

    pub(super) fn ticked(&self) -> Vec<&Trashed> {
        let all = self.all.iter().zip(&self.is_on);
        all.filter(|(_, is_on)| **is_on)
            .map(|(item, _)| item)
            .collect()
    }

    pub(super) fn press(&mut self, key: Key) -> Option<Next> {
        self.refused = None;
        let Row { item, inside } = self.rows[self.at];
        match key {
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Down => self.at = (self.at + 1).min(self.rows.len() - 1),
            Key::Char(' ') if inside.is_none() => self.is_on[item] ^= true,
            Key::Right if inside.is_none() && self.all[item].opens => {
                if !self.inside.contains_key(&item) {
                    return Some(Next::Open);
                }
                self.turn_open(Some(item));
            }
            Key::Left if self.open == Some(item) => self.turn_open(None),
            Key::Char('s') => {
                self.is_by_size ^= true;
                self.lay_out();
                self.at = 0;
            }
            Key::Char('r') if self.is_on.contains(&true) => return Some(Next::Restore),
            Key::Char('d') if self.is_on.contains(&true) => return Some(Next::Delete),
            Key::Escape | Key::Char('q') => return Some(Next::Leave),
            _ => {}
        }
        None
    }

    /// The item that the user is on, or in, is then the row that they are on.
    fn turn_open(&mut self, open: Option<usize>) {
        let here = Row::of(self.rows[self.at].item);
        self.open = open;
        self.lay_out();
        self.at = self.rows.iter().position(|row| *row == here).unwrap_or(0);
    }

    /// Reads what is in the item that the user is on. There can be millions of files in it.
    pub(super) fn open(&mut self, engine: &Engine, screen: &mut Screen) {
        let (item, list) = (self.rows[self.at].item, &*self);
        let picture = |sign: Span, screen: &Screen| list.page(Some(sign), screen);
        let inside = screen.during(&engine.stop, &picture, || {
            engine.inside_trashed(&list.all[item])
        });
        match inside {
            Ok(inside) => {
                self.inside.insert(item, inside);
                self.turn_open(Some(item));
            }
            Err(why) => self.refused = Some(format!("{} {}", why.error, why.next)),
        }
    }

    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        self.page(None, screen)
    }

    /// A `sign` shows that something happens to the row that the user is on.
    fn page(&self, sign: Option<Span>, screen: &Screen) -> Vec<Line> {
        let columns = columns(&self.all, screen);
        let mut lines = head(all_bytes(&self.all), screen);
        let sorted = if self.is_by_size {
            Sorted::Size
        } else {
            NEWEST
        };
        lines.extend([Vec::new(), columns.titles("Item", "Moved", sorted)]);
        let below = self.below(sign, screen);
        let shown = screen.shown(self.at, self.rows.len(), lines.len() + below.len());
        let rows = shown.rows.clone().map(|place| {
            let (is_here, Row { item: i, inside }) = (place == self.at, self.rows[place]);
            if let Some(part) = inside.map(|part| &self.inside[&i][part]) {
                let place = Place {
                    depth: 1,
                    ..Place::default()
                };
                return columns.row(
                    is_here,
                    plain(""),
                    part.bytes,
                    place,
                    &part.name,
                    String::new(),
                );
            }
            let mark = if self.is_on[i] {
                bold("[✓]")
            } else {
                plain("[ ]")
            };
            let place = Place {
                opens: self.all[i].opens,
                is_open: self.open == Some(i),
                ..Place::default()
            };
            row(&self.all[i], is_here, mark, place, &columns)
        });
        let rows = shown.with_arrows(rows.collect(), columns.edge());
        [lines, rows, below].concat()
    }

    fn below(&self, sign: Option<Span>, screen: &Screen) -> Vec<Line> {
        let Row { item, inside } = self.rows[self.at];
        let here = &self.all[item];
        let by = if here.is_ours() { "" } else { NOT_OURS };
        let path = match inside {
            Some(part) => here.path.join(&self.inside[&item][part].name),
            None => here.path.clone(),
        };
        let mut about = screen.about_row("Was at ", &screen.tidy(&path), by);
        if let Some(why) = &self.refused {
            about = vec![yellow("!  "), plain(why)];
        }
        if let Some(sign) = sign {
            about.splice(..1, [sign, plain("  ")]);
        }
        let ticked = self.ticked();
        let step = (!ticked.is_empty()).then(|| format!("r restores {}", sum(&ticked)));
        let opens = if self.all.iter().any(|item| item.opens) {
            " → opens,"
        } else {
            ""
        };
        let sorts = if self.all.len() > 1 { " s sorts," } else { "" };
        let keys =
            format!("↑↓ move,{opens} Space ticks, r restores, d deletes for good,{sorts} q leaves");
        [vec![Vec::new(), about], screen.below_list(&keys, step)].concat()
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
    let used = 2 + width_of_line(&head);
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
    Columns::new(widest.unwrap_or(0), AGE, screen)
}

fn row(item: &Trashed, is_here: bool, mark: Span, place: Place, columns: &Columns) -> Line {
    let moved = item.moved.map_or("unknown".to_owned(), ago);
    columns.row(is_here, mark, item.bytes, place, &name(item), moved)
}

/// Without keys: each with where it was.
pub(super) fn table(all: &[Trashed], screen: &Screen) -> Vec<Line> {
    let columns = columns(all, screen);
    let rows = all.iter().flat_map(|item| {
        let row = row(item, false, plain(""), Place::default(), &columns);
        let by = if item.is_ours() { "" } else { NOT_OURS };
        screen.row_with_path(row, &(screen.tidy(&item.path) + by))
    });
    let titles = [Vec::new(), columns.titles("Item", "Moved", NEWEST)];
    let head = head(all_bytes(all), screen);
    head.into_iter().chain(titles).chain(rows).collect()
}
