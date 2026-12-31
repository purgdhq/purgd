//! What was done since a list opened: the line above it after each round, and what stays in the
//! terminal once it goes.

use std::path::{Path, PathBuf};

use purgd_core::store::Action;

use crate::card::sentence;
use crate::screen::{Line, Screen, bold, green, plain, red};
use crate::text::{count, size};

#[derive(Clone, Copy, PartialEq)]
pub enum Verb {
    Restored,
    Deleted,
}

/// One item, by a path that no other one in the list has.
pub struct Tried {
    pub path: PathBuf,
    pub name: String,
}

pub struct Round {
    pub verb: Verb,
    pub done: Vec<Tried>,
    /// Free again, or back.
    pub bytes: u64,
    pub stayed: Vec<(Tried, String)>,
    pub unlogged: Vec<Action>,
}

#[derive(Default)]
pub struct Rounds {
    done: Vec<(Verb, usize, u64)>,
    /// What is still there although it was tried, and why.
    stayed: Vec<(Tried, String)>,
    unlogged: Vec<Action>,
    /// In any round.
    has_failed: bool,
    /// About the last round, until the next key.
    line: Option<Line>,
}

impl Verb {
    fn text(self, what: &str, bytes: u64) -> String {
        let bytes = size(bytes);
        match self {
            Self::Restored => format!("Restored {what}, {bytes}"),
            Self::Deleted => format!("Deleted {what} for good, {bytes}"),
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::Restored => "Nothing was restored",
            Self::Deleted => "Nothing was deleted",
        }
    }
}

/// The first one with its reason, then how many more.
fn stayed(all: &[(Tried, String)]) -> Option<String> {
    let (first, why) = all.first()?;
    let (items, why) = (count(all.len(), "item"), sentence(why));
    let more = match all.len() - 1 {
        0 => String::new(),
        more => format!(" And {more} more."),
    };
    Some(format!("{items} stayed. {}: {why}{more}", first.name))
}

fn line(is_done: bool, texts: &[String]) -> Line {
    let sign = if is_done {
        green("✓  ")
    } else {
        red("✕  ")
    };
    let mut texts = texts.iter();
    let first = texts.next().map(|text| bold(text.clone()));
    let more = texts.map(|text| plain(format!(" {text}")));
    [sign].into_iter().chain(first).chain(more).collect()
}

impl Rounds {
    pub fn add(&mut self, round: Round) {
        let Round { verb, done, .. } = round;
        let what = match &done[..] {
            [] => None,
            [only] => Some(only.name.clone()),
            all => Some(count(all.len(), "item")),
        };
        let mut texts = vec![match what {
            Some(what) => verb.text(&what, round.bytes),
            None => verb.nothing().to_owned(),
        }];
        if let Some(mut stayed) = stayed(&round.stayed) {
            texts[0].push('.');
            if round.stayed.len() > 1 {
                stayed += " Enter on them says why.";
            }
            texts.push(stayed);
        }
        self.line = Some(line(!done.is_empty(), &texts));
        self.has_failed |= !round.stayed.is_empty();
        self.unlogged.extend(round.unlogged);
        // What was tried again has a new end.
        let tried = done.iter().chain(round.stayed.iter().map(|(item, _)| item));
        let tried: Vec<_> = tried.map(|item| &item.path).collect();
        self.stayed
            .retain(|(item, _)| !tried.iter().any(|path| item.path.starts_with(path)));
        self.stayed.extend(round.stayed);
        if done.is_empty() {
            return;
        }
        match self.done.iter_mut().find(|(other, ..)| *other == verb) {
            Some((_, items, bytes)) => {
                *items += done.len();
                *bytes += round.bytes;
            }
            None => self.done.push((verb, done.len(), round.bytes)),
        }
    }

    pub fn forget_line(&mut self) {
        self.line = None;
    }

    /// Between the head of a list and its titles, in place of an empty line.
    pub fn above(&self, screen: &Screen) -> Vec<Line> {
        match &self.line {
            Some(line) => screen.fold(line.clone(), screen.width.saturating_sub(1)),
            None => vec![Vec::new()],
        }
    }

    pub fn why_stayed(&self, path: &Path) -> Option<&str> {
        let mut stayed = self.stayed.iter();
        let (_, why) = stayed.find(|(item, _)| item.path == path)?;
        Some(why)
    }

    /// All of it in a few words, or nothing if nothing was tried. Returns whether all went well.
    pub fn tell(&self, screen: &mut Screen) -> bool {
        let done = self.done.iter();
        let done = done.map(|(verb, items, bytes)| verb.text(&count(*items, "item"), *bytes) + ".");
        let mut texts = vec![done.collect::<Vec<_>>().join(" ")];
        texts.retain(|text| !text.is_empty());
        texts.extend(stayed(&self.stayed));
        if !texts.is_empty() {
            screen.print(line(!self.done.is_empty(), &texts));
        }
        screen.warn_unlogged(&self.unlogged);
        !self.has_failed
    }
}
