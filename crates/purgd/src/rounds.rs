//! What was done since a list opened: the line above it after each round, and what stays in the
//! terminal once it goes.

use std::path::{Path, PathBuf};

use purgd_core::store::Action;

use crate::Outcome;
use crate::card::sentence;
use crate::screen::{Line, Screen, bold, green, plain, red};
use crate::text::{count, size, wrap};

/// For a key that is about what is ticked.
pub const NOTHING_TICKED: &str = "Tick something first, with Space.";

#[derive(Clone, Copy, PartialEq)]
pub enum Verb {
    Restored,
    Deleted,
    Moved,
    /// Some of it for good.
    Cleaned,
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
    /// Whether it was large enough to say how the space gets free.
    pub hints_trash: bool,
    pub may_free_more: bool,
}

#[derive(Default)]
pub struct Rounds {
    done: Vec<(Verb, usize, u64)>,
    /// What is still there although it was tried, and why.
    stayed: Vec<(Tried, String)>,
    unlogged: Vec<Action>,
    /// These are about any round.
    has_failed: bool,
    pub hints_trash: bool,
    pub may_free_more: bool,
    /// About the last round, until the next key.
    said: Option<Said>,
}

impl Verb {
    fn text(self, what: &str, bytes: u64) -> String {
        let bytes = size(bytes);
        match self {
            Self::Restored => format!("Restored {what}, {bytes}"),
            Self::Deleted => format!("Deleted {what} for good, {bytes}"),
            Self::Moved => format!("Moved {what}, {bytes}, to the Trash"),
            Self::Cleaned => format!("Cleaned {what}, {bytes}"),
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::Restored => "Nothing was restored",
            Self::Deleted => "Nothing was deleted",
            Self::Moved => "Nothing was moved",
            Self::Cleaned => "Nothing was cleaned",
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

/// What is said about one round or all of them.
#[derive(Clone)]
struct Said {
    is_done: bool,
    /// In bold.
    first: String,
    more: String,
}

impl Said {
    /// Each row starts below the first word.
    fn lines(&self, width: usize) -> Vec<Line> {
        let sign = match self.is_done {
            true => green("✓  "),
            false => red("✕  "),
        };
        let text = format!("{} {}", self.first, self.more);
        let mut bold_left = self.first.chars().count();
        let rows = wrap(text.trim_end(), width.saturating_sub(3)).into_iter();
        let rows = rows.enumerate().map(|(i, row)| {
            let start = if i == 0 { sign.clone() } else { plain("   ") };
            let end = row.char_indices().nth(bold_left);
            let (first, more) = row.split_at(end.map_or(row.len(), |(at, _)| at));
            // With the space that the row ends at.
            bold_left = bold_left.saturating_sub(row.chars().count() + 1);
            vec![start, bold(first), plain(more)]
        });
        rows.collect()
    }
}

impl Rounds {
    pub fn add(&mut self, round: Round) {
        let Round { verb, done, .. } = round;
        let what = match &done[..] {
            [] => None,
            [only] => Some(only.name.clone()),
            all => Some(count(all.len(), "item")),
        };
        let mut first = match what {
            Some(what) => verb.text(&what, round.bytes),
            None => verb.nothing().to_owned(),
        };
        let mut more = stayed(&round.stayed).unwrap_or_default();
        if !more.is_empty() {
            first.push('.');
        }
        if round.stayed.len() > 1 {
            more += " Enter on them says why.";
        }
        self.said = Some(Said {
            is_done: !done.is_empty(),
            first,
            more,
        });
        self.hints_trash |= round.hints_trash;
        self.may_free_more |= round.may_free_more;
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
        self.said = None;
    }

    /// Between the head of a list and its titles, in place of an empty line.
    pub fn above(&self, screen: &Screen) -> Vec<Line> {
        match &self.said {
            Some(said) => said.lines(screen.width.saturating_sub(1)),
            None => vec![Vec::new()],
        }
    }

    pub fn why_stayed(&self, path: &Path) -> Option<&str> {
        let mut stayed = self.stayed.iter();
        let (_, why) = stayed.find(|(item, _)| item.path == path)?;
        Some(why)
    }

    /// Whether nothing was tried.
    pub fn is_empty(&self) -> bool {
        self.done.is_empty() && self.stayed.is_empty()
    }

    pub fn is_nothing_done(&self) -> bool {
        self.done.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.done.iter().map(|(_, _, bytes)| bytes).sum()
    }

    /// All of it in a few words.
    pub fn tell(&self, screen: &mut Screen) {
        let done = self.done.iter();
        let done = done.map(|(verb, items, bytes)| verb.text(&count(*items, "item"), *bytes) + ".");
        let done: Vec<_> = done.collect();
        let is_done = !done.is_empty();
        let mut texts = [done.join(" "), stayed(&self.stayed).unwrap_or_default()];
        if !is_done {
            texts.reverse();
        }
        let [first, more] = texts;
        if !first.is_empty() {
            let said = Said {
                is_done,
                first,
                more,
            };
            screen.print_all(said.lines(screen.width));
        }
        screen.warn_unlogged(&self.unlogged);
    }

    /// After this, only whether something failed is known.
    pub fn forget_told(&mut self) {
        let has_failed = self.has_failed;
        *self = Self {
            has_failed,
            ..Self::default()
        };
    }

    /// The end of a list. It failed if anything did, in any round.
    pub fn end(self, result: Outcome, screen: &mut Screen) -> Outcome {
        self.tell(screen);
        Ok(result? && !self.has_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::text_of;

    #[test]
    fn a_second_row_starts_below_the_first_word() {
        let said = Said {
            is_done: true,
            first: "Moved npm cache, 3 MB, to the Trash.".to_owned(),
            more: "1 item stayed. pip cache: No.".to_owned(),
        };
        let lines = said.lines(33);
        let rows: Vec<_> = lines.iter().map(|line| text_of(line)).collect();
        let rows: Vec<_> = rows.iter().map(|row| row.trim_end()).collect();
        let expected = [
            "✓  Moved npm cache, 3 MB, to the",
            "   Trash. 1 item stayed. pip",
            "   cache: No.",
        ];
        assert_eq!(rows, expected);
        assert_eq!(lines[1][1].1, "Trash.");
    }
}
