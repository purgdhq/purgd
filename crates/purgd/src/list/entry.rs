//! The items in the list and the parts they can go in, each with its tick.

use purgd_core::engine::{Found, Part, Report};

/// An item, with its pieces if it can go in parts.
pub(super) struct Entry {
    pub(super) item: usize,
    pub(super) pieces: Vec<Piece>,
    pub(super) is_open: bool,
    /// Without pieces.
    pub(super) is_on: bool,
}

/// One part, or the small ones together.
pub(super) struct Piece {
    pub(super) name: String,
    pub(super) parts: Vec<Part>,
    pub(super) is_on: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tick {
    All,
    Some,
    None,
}

impl Piece {
    pub(super) fn bytes(&self) -> u64 {
        self.parts.iter().map(Part::bytes).sum()
    }

    pub(super) fn changed(&self) -> i64 {
        self.parts.iter().map(Part::changed).max().unwrap_or(0)
    }
}

impl Entry {
    pub(super) fn new(item: usize, is_on: bool, found: &Found, report: &Report) -> Self {
        let about = &report.items[item];
        let kind = about.finding.entry.parts.as_deref().unwrap_or_default();
        Self {
            item,
            pieces: pieces(found.parts(about), kind, is_on),
            is_open: false,
            is_on,
        }
    }

    pub(super) fn tick(&self) -> Tick {
        let mut pieces = self.pieces.iter();
        let is_all = match self.pieces.is_empty() {
            true => self.is_on,
            false => pieces.clone().all(|piece| piece.is_on),
        };
        match is_all {
            true => Tick::All,
            false if pieces.any(|piece| piece.is_on) => Tick::Some,
            false => Tick::None,
        }
    }

    pub(super) fn turn(&mut self) {
        let is_on = self.tick() != Tick::All;
        self.is_on = is_on;
        self.pieces.iter_mut().for_each(|piece| piece.is_on = is_on);
    }
}

/// The largest have a row each, and the others share the last one.
fn pieces(parts: Vec<Part>, kind: &str, is_on: bool) -> Vec<Piece> {
    let all: u64 = parts.iter().map(Part::bytes).sum();
    let large = parts.iter().take_while(|part| part.bytes() * 50 >= all);
    let mut large = large.count();
    if parts.len() == large + 1 {
        large += 1;
    }
    let mut parts = parts.into_iter();
    let single = parts.by_ref().take(large).map(|part| Piece {
        name: part.name.clone(),
        parts: vec![part],
        is_on,
    });
    let mut pieces: Vec<_> = single.collect();
    let small: Vec<_> = parts.collect();
    if !small.is_empty() {
        let name = format!("{} smaller {kind}", small.len());
        let parts = small;
        pieces.push(Piece { name, parts, is_on });
    }
    pieces
}
