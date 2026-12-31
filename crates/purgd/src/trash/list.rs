//! The Trash as a list, with or without keys.

use std::cmp::Reverse;

use purgd_core::engine::{Engine, Inside, Trashed};

use super::Next;
use crate::keys::Key;
use crate::outline::{Outline, Step};
use crate::screen::rows::{AGE, Columns, Place, Row, Sorted};
use crate::screen::table::Table;
use crate::screen::{Line, Screen, Span, bold, dim, label, plain, width_of_line};
use crate::text::{ago, count, size, width_of};

const NEWEST: Sorted = Sorted::Time("newest first");

/// After where it was.
const NOT_OURS: &str = ", not moved by purgd";

/// The Trash with keys.
pub(super) struct List {
    /// Added with the newest first.
    nodes: Outline<What>,
    is_by_size: bool,
    /// Why it didn't open, until the next key.
    refused: Option<String>,
}

enum What {
    Item(Trashed),
    /// Only to look at: one of the things in an item.
    Inside(Inside),
}

impl List {
    pub(super) fn new(all: Vec<Trashed>) -> Self {
        let mut nodes = Outline::new();
        for item in all {
            let opens = item.opens;
            nodes.add(What::Item(item), opens);
        }
        nodes.lay_out();
        Self {
            nodes,
            is_by_size: false,
            refused: None,
        }
    }

    fn all(&self) -> impl Iterator<Item = (&Trashed, bool)> {
        self.nodes
            .nodes()
            .iter()
            .filter_map(|node| match &node.what {
                What::Item(item) => Some((item, node.is_on)),
                What::Inside(_) => None,
            })
    }

    pub(super) fn ticked(&self) -> Vec<&Trashed> {
        let ticked = self.all().filter(|(_, is_on)| *is_on);
        ticked.map(|(item, _)| item).collect()
    }

    pub(super) fn press(&mut self, key: Key) -> Option<Next> {
        self.refused = None;
        let i = self.nodes.here();
        let is_ticked = !self.ticked().is_empty();
        match key {
            Key::Char(' ') if matches!(self.nodes[i].what, What::Item(_)) => {
                self.nodes[i].is_on ^= true;
            }
            Key::Char('s') => {
                self.is_by_size ^= true;
                let mut top = self.nodes.top().to_vec();
                top.sort_by_key(|i| match &self.nodes[*i].what {
                    What::Item(item) if self.is_by_size => (Reverse(item.bytes), *i),
                    _ => (Reverse(0), *i),
                });
                self.nodes.set_top(top);
            }
            Key::Char('r') if is_ticked => return Some(Next::Restore),
            Key::Char('d') if is_ticked => return Some(Next::Delete),
            Key::Escape | Key::Char('q') => return Some(Next::Leave),
            _ => {
                if let Some(Step::Look) = self.nodes.press(key) {
                    return Some(Next::Open);
                }
            }
        }
        None
    }

    /// Reads what is in the item that the user is on. There can be millions of files in it.
    pub(super) fn open(&mut self, engine: &Engine, screen: &mut Screen) {
        let (i, list) = (self.nodes.here(), &*self);
        let What::Item(item) = &list.nodes[i].what else {
            return;
        };
        let picture = |sign: Span, screen: &Screen| list.page(Some(sign), screen);
        let inside = screen.during(&engine.stop, &picture, || engine.inside_trashed(item));
        match inside {
            Ok(inside) => {
                let inside = inside
                    .into_iter()
                    .map(|inside| (What::Inside(inside), false));
                self.nodes.add_parts(i, inside);
                self.nodes.turn_open(i, true);
            }
            Err(why) => self.refused = Some(format!("{} {}", why.error, why.next)),
        }
    }

    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        self.page(None, screen)
    }

    /// A `sign` shows that something happens to the row that the user is on.
    fn page(&self, sign: Option<Span>, screen: &Screen) -> Vec<Line> {
        let columns = columns(self.all().map(|(item, _)| item), screen);
        let bytes = self.all().map(|(item, _)| item.bytes).sum();
        let sorted = if self.is_by_size {
            Sorted::Size
        } else {
            NEWEST
        };
        let titles = [Vec::new(), columns.titles("Item", "Moved", sorted)];
        let ticked = self.ticked();
        let step =
            (!ticked.is_empty()).then(|| format!("r restores or d deletes {}", sum(&ticked)));
        let keys = self.nodes.about_keys("r restores, d deletes for good");
        let table = Table {
            head: head(bytes, screen).into_iter().chain(titles).collect(),
            columns: &columns,
            about: self.about(self.nodes.here(), screen),
            notice: self.refused.clone(),
            below: screen.below_list(&keys, step),
        };
        table.lines(&self.nodes, &|i| self.row(i), sign, screen)
    }

    fn row(&self, i: usize) -> Row {
        let node = &self.nodes[i];
        let place = Place {
            depth: node.depth,
            opens: node.opens,
            is_open: node.is_open,
        };
        match &node.what {
            What::Item(item) => {
                let mark = match node.is_on {
                    true => bold("[✓]"),
                    false => plain("[ ]"),
                };
                row(item, mark, place)
            }
            What::Inside(inside) => Row {
                mark: plain(""),
                bytes: inside.bytes,
                place,
                name: inside.name.clone(),
                last: String::new(),
                is_kept: false,
            },
        }
    }

    /// Where it was.
    fn about(&self, i: usize, screen: &Screen) -> Line {
        let node = &self.nodes[i];
        match (&node.what, node.outer.map(|outer| &self.nodes[outer].what)) {
            (What::Inside(inside), Some(What::Item(item))) => {
                let path = item.path.join(&inside.name);
                screen.about_row("", &screen.tidy(&path), by(item))
            }
            (What::Item(item), _) => screen.about_row("", &screen.tidy(&item.path), by(item)),
            (What::Inside(inside), _) => screen.about_row("", &inside.name, ""),
        }
    }
}

fn by(item: &Trashed) -> &'static str {
    if item.is_ours() { "" } else { NOT_OURS }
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

fn columns<'t>(all: impl Iterator<Item = &'t Trashed>, screen: &Screen) -> Columns {
    let widest = all.map(|item| width_of(&name(item))).max();
    Columns::new(widest.unwrap_or(0), AGE, screen)
}

fn row(item: &Trashed, mark: Span, place: Place) -> Row {
    Row {
        mark,
        bytes: item.bytes,
        place,
        name: name(item),
        last: item.moved.map_or("unknown".to_owned(), ago),
        is_kept: false,
    }
}

/// Without keys: each with where it was.
pub(super) fn table(all: &[Trashed], screen: &Screen) -> Vec<Line> {
    let columns = columns(all.iter(), screen);
    let rows = all.iter().flat_map(|item| {
        let row = columns.row(false, row(item, plain(""), Place::default()));
        screen.row_with_path(row, &(screen.tidy(&item.path) + by(item)))
    });
    let titles = [Vec::new(), columns.titles("Item", "Moved", NEWEST)];
    let head = head(all_bytes(all), screen);
    head.into_iter().chain(titles).chain(rows).collect()
}
