//! The Trash as a list, with or without keys.

use std::cmp::Reverse;
use std::mem;
use std::path::PathBuf;

use purgd_core::engine::{Engine, Inside, Trashed};

use super::Next;
use crate::card::{self, fact, sentence};
use crate::keys::Key;
use crate::outline::{Outline, Step};
use crate::rounds::{NOTHING_TICKED, Rounds};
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
    /// All about the row that the user is on.
    has_card: bool,
    /// Why it didn't open, until the next key.
    refused: Option<String>,
    pub(super) rounds: Rounds,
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
            has_card: false,
            refused: None,
            rounds: Rounds::default(),
        }
    }

    /// Once something was done and the Trash was read again. The order and what is open stay, and
    /// the user is on the same row, or else on the nearest one that is left.
    pub(super) fn renew(&mut self, all: Vec<Trashed>) {
        let old = mem::replace(self, Self::new(all));
        (self.rounds, self.is_by_size) = (old.rounds, old.is_by_size);
        let old = old.nodes;
        self.sort();
        let mut open = old.nodes().iter().filter(|node| node.is_open);
        let open = open.find_map(|node| Some((node, self.same(&old, &node.what, None)?)));
        if let Some((node, i)) = open {
            let inside = node.parts.iter().flatten();
            let inside = inside.filter_map(|part| match &old[*part].what {
                What::Inside(inside) => Some((What::Inside(inside.clone()), false)),
                What::Item(_) => None,
            });
            self.nodes.add_parts(i, inside);
            self.nodes.turn_open(i, true);
        }
        let mut nearest = old.nearest();
        let near = nearest.find_map(|i| self.same(&old, &old[i].what, old[i].outer));
        if let Some(i) = near {
            self.nodes.go_to(i);
        }
    }

    /// Where this one of the `old` list is now.
    fn same(&self, old: &Outline<What>, what: &What, outer: Option<usize>) -> Option<usize> {
        let all = match outer {
            Some(outer) => {
                let outer = self.same(old, &old[outer].what, None)?;
                self.nodes[outer].parts.as_deref()?
            }
            None => self.nodes.top(),
        };
        let is_same = |i: &&usize| match (what, &self.nodes[**i].what) {
            (What::Item(one), What::Item(other)) => one.file() == other.file(),
            (What::Inside(one), What::Inside(other)) => one.name == other.name,
            _ => false,
        };
        all.iter().find(is_same).copied()
    }

    fn sort(&mut self) {
        let mut top = self.nodes.top().to_vec();
        top.sort_by_key(|i| match &self.nodes[*i].what {
            What::Item(item) if self.is_by_size => (Reverse(item.bytes), *i),
            _ => (Reverse(0), *i),
        });
        self.nodes.set_top(top);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.nodes.top().is_empty()
    }

    pub(super) fn bytes(&self) -> u64 {
        self.all().map(|(item, _)| item.bytes).sum()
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

    /// What a key is for: what is ticked, or what the card is about.
    pub(super) fn chosen(&self) -> Vec<&Trashed> {
        match &self.nodes[self.nodes.here()].what {
            What::Item(item) if self.has_card => vec![item],
            What::Inside(_) if self.has_card => Vec::new(),
            _ => self.ticked(),
        }
    }

    pub(super) fn close_card(&mut self) {
        self.has_card = false;
    }

    fn ticked(&self) -> Vec<&Trashed> {
        let ticked = self.all().filter(|(_, is_on)| *is_on);
        ticked.map(|(item, _)| item).collect()
    }

    pub(super) fn press(&mut self, key: Key) -> Option<Next> {
        self.refused = None;
        self.rounds.forget_line();
        let i = self.nodes.here();
        let can_go = !self.chosen().is_empty();
        match key {
            Key::Char('r') if can_go => return Some(Next::Restore),
            Key::Char('d') if can_go => return Some(Next::Delete),
            Key::Char('r' | 'd') if !self.has_card => {
                self.refused = Some(NOTHING_TICKED.to_owned());
            }
            Key::Char('q') => return Some(Next::Leave),
            Key::Escape | Key::Enter | Key::Left if self.has_card => self.close_card(),
            _ if self.has_card => {}
            Key::Escape => return Some(Next::Leave),
            Key::Enter => self.has_card = true,
            Key::Char(' ') if matches!(self.nodes[i].what, What::Item(_)) => {
                self.nodes[i].is_on ^= true;
            }
            Key::Char('s') => {
                self.is_by_size ^= true;
                self.sort();
            }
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
        match self.has_card {
            true => self.card(screen),
            false => self.page(None, screen),
        }
    }

    fn card(&self, screen: &Screen) -> Vec<Line> {
        let i = self.nodes.here();
        let (name, bytes, what, moved, keys) = match &self.nodes[i].what {
            What::Item(item) => {
                let by = if item.is_ours() {
                    "by purgd"
                } else {
                    "not by purgd"
                };
                let moved = item.moved.map(|time| ago(time) + ", ").unwrap_or_default();
                let keys = "r restores it, d deletes it for good, Esc goes back";
                (
                    name(item),
                    item.bytes,
                    item.what.as_deref(),
                    Some(moved + by),
                    keys,
                )
            }
            What::Inside(inside) => (
                inside.name.clone(),
                inside.bytes,
                None,
                None,
                "Esc goes back",
            ),
        };
        let stayed = match &self.nodes[i].what {
            What::Item(item) => self.rounds.why_stayed(item.file()),
            What::Inside(_) => None,
        };
        let facts = [
            what.map(|what| fact("What it is", sentence(what))),
            Some(fact("Path", screen.tidy(&self.place(i).0))),
            moved.map(|moved| fact("Moved", moved)),
            stayed.map(|why| fact("Why it stayed", sentence(why))),
        ];
        let state = plain("●  In the Trash");
        let title = card::head(&name, state, bytes, screen);
        let card = screen.page(&[vec![title], facts.into_iter().flatten().collect()]);
        let gap = vec![Vec::new()];
        [
            head(self.bytes(), screen),
            card,
            gap,
            screen.about_keys(keys),
        ]
        .concat()
    }

    /// A `sign` shows that something happens to the row that the user is on.
    fn page(&self, sign: Option<Span>, screen: &Screen) -> Vec<Line> {
        let columns = columns(self.all().map(|(item, _)| item), screen);
        let sorted = if self.is_by_size {
            Sorted::Size
        } else {
            NEWEST
        };
        let titles = [columns.titles("Item", "Moved", sorted)];
        let head = [head(self.bytes(), screen), self.rounds.above(screen)].concat();
        let ticked = self.ticked();
        let step =
            (!ticked.is_empty()).then(|| format!("r restores or d deletes {}", sum(&ticked)));
        let goes = "r restores, d deletes for good";
        let mut keys = self.nodes.about_keys(&format!("Enter explains, {goes}"));
        if screen.about_keys(&keys).len() > 1 {
            keys = self.nodes.about_keys(goes);
        }
        let table = Table {
            head: head.into_iter().chain(titles).collect(),
            columns: &columns,
            about: self.about(self.nodes.here(), screen),
            notice: self.refused.clone(),
            below: screen.below_list(&keys, step),
        };
        table.lines(&self.nodes, &|i| self.row(i), sign, screen)
    }

    fn row(&self, i: usize) -> Row {
        let node = &self.nodes[i];
        let place = node.place();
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

    fn about(&self, i: usize, screen: &Screen) -> Line {
        let (path, by) = self.place(i);
        screen.about_row("", &screen.tidy(&path), by)
    }

    /// Where it was, and whether another program moved it.
    fn place(&self, i: usize) -> (PathBuf, &'static str) {
        let node = &self.nodes[i];
        match (&node.what, node.outer.map(|outer| &self.nodes[outer].what)) {
            (What::Inside(inside), Some(What::Item(item))) => {
                (item.path.join(&inside.name), by(item))
            }
            (What::Item(item), _) => (item.path.clone(), by(item)),
            (What::Inside(inside), _) => ((&inside.name).into(), ""),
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

fn all_bytes(all: &[Trashed]) -> u64 {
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
pub(super) fn name(item: &Trashed) -> String {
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
