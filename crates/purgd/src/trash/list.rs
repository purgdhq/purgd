//! The Trash as a list, with or without keys.

use purgd_core::engine::Trashed;

use crate::keys::Key;
use crate::moves::State;
use crate::screen::picture::{Pick, picking};
use crate::screen::{Line, Screen, Span, alarm, bold, dim, label, plain, red};
use crate::text::{ago, count, cut, shorten, size};

/// The Trash with keys.
pub(super) struct List {
    pub(super) all: Vec<Trashed>,
    pub(super) pick: Pick,
    pub(super) last: Option<Last>,
}

/// What the last `r` or `d` did. It is shown until the next key.
pub(super) struct Last {
    pub(super) shown: (Vec<State>, Line),
    /// What is in the Trash since then.
    pub(super) now: Vec<Trashed>,
}

impl List {
    pub(super) fn new(all: Vec<Trashed>) -> Self {
        let pick = Pick::new(vec![false; all.len()], true);
        let last = None;
        Self { all, pick, last }
    }

    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        let last = self.last.as_ref().map(|last| &last.shown);
        table(&self.all, &self.pick, last, screen)
    }

    /// Returns whether to delete what is ticked, or else to restore it.
    pub(super) fn press(&mut self, key: Key) -> Option<bool> {
        if !self.leave_finished(key) {
            self.pick.press(key);
        }
        let is_act = matches!(key, Key::Char('r' | 'd')) && self.pick.is_on.contains(&true);
        is_act.then_some(key == Key::Char('d'))
    }

    /// Finished rows go, and the user stays on the same item. If that one goes too, they are on the
    /// one next to it, and the key is used up: it was meant for what they saw.
    fn leave_finished(&mut self, key: Key) -> bool {
        let (Some(last), Some(at)) = (self.last.take(), self.pick.at) else {
            return false;
        };
        let place = |old: &Trashed| last.now.iter().position(|new| new.is_same(old));
        let same = place(&self.all[at]);
        let below = || self.all[at..].iter().find_map(place);
        let above = || self.all[..at].iter().rev().find_map(place);
        let next = match key {
            _ if same.is_some() => same,
            Key::Up => above().or_else(below),
            _ => below().or_else(above),
        };
        *self = Self::new(last.now);
        self.pick.at = Some(next.unwrap_or(0));
        same.is_none()
    }
}

/// `purgd trash delete` only takes what purgd moved.
fn hint(all: &[Trashed], screen: &Screen) -> Vec<Line> {
    let ours = all.iter().filter(|item| item.is_ours());
    let bytes: Vec<_> = ours.map(|item| item.bytes).collect();
    if bytes.is_empty() {
        return Vec::new();
    }
    let title = format!("Free {} for good?", size(bytes.iter().sum()));
    screen.hint(alarm(title), "purgd trash delete")
}

/// With `last`, the rows say what happened, and its line is where the choice was.
pub(super) fn table(
    all: &[Trashed],
    pick: &Pick,
    last: Option<&(Vec<State>, Line)>,
    screen: &Screen,
) -> Vec<Line> {
    let bytes = size(all.iter().map(|item| item.bytes).sum());
    let items = count(all.len(), "item");
    let text = format!("  {items}, {bytes}. They still take space until deleted.");
    let head = vec![vec![label("Trash"), dim(text)]];
    let rows = rows(all, pick, last.map(|(states, _)| &states[..]), screen);
    let Some(at) = pick.at else {
        let lines = screen.lay_out(&[head, rows]);
        return [lines, hint(all, screen)].concat();
    };
    let mut lines = screen.page(&[head]);
    // An empty line, and the titles.
    let start = lines.len() + 2;
    let list = start..start + all.len();
    // In the columns of the list of `purgd scan`.
    lines.extend(screen.lay_out_at(" ", &[rows]));
    let keys = "↑↓ move, Space ticks, r restores, d deletes for good, q leaves";
    let mut below = vec![vec![vec![dim(keys)]]];
    let number = pick.ticked(all).count();
    if last.is_none() && number > 0 {
        let restore = plain(format!("Restore {number}    "));
        let delete = red(format!("Delete {number} for good…"));
        below.push(vec![vec![restore, delete]]);
    }
    lines.extend(screen.page(&below));
    if let Some((_, line)) = last {
        lines.extend([Vec::new(), line.clone()]);
    }
    screen.scroll(lines, list, all.len(), 16, &picking(at, all.len()))
}

/// The titles, and a row for each item.
fn rows(all: &[Trashed], pick: &Pick, states: Option<&[State]>, screen: &Screen) -> Vec<Line> {
    let notes = if screen.is_wide() { 26 } else { 2 };
    // Paths say more than when it was.
    let has_age = screen.is_piped() || screen.width >= 60;
    // Without anybody to scroll, paths are more useful whole.
    let most = match pick.at {
        None if screen.is_piped() => usize::MAX,
        _ => screen
            .inner()
            .saturating_sub(notes + if has_age { 30 } else { 18 }),
    };
    let paths = all.iter().map(|item| screen.tidy(&item.path));
    let paths = paths.map(|path| shorten(&path, most));
    // Of all, so that nothing jumps while scrolling.
    let widest = paths.clone().map(|path| plain(path).width()).max();
    let widest = widest.unwrap_or(0).max(6).min(most);
    let row = |start: [Span; 2], [size, path]: [Span; 2], note, moved: &str| {
        let size = [size.right(8), plain("  ")];
        let rest = [
            path.tab(most),
            // With a gap after a long one.
            dim(shorten(note, notes.saturating_sub(4))).left(notes - 2),
            dim(if has_age { moved } else { "" }),
        ];
        [&start[..], &size, &rest].concat()
    };
    let indent = plain(if pick.at.is_some() { "   " } else { "  " });
    let titles = [dim("Size"), dim("Was at").left(widest)];
    let mut lines = vec![row([plain("  "), indent], titles, "", "Moved")];
    for (i, (item, path)) in all.iter().zip(paths).enumerate() {
        let state = states.map(|states| &states[i]);
        let mark = match (pick.at, state) {
            (None, _) => plain("  "),
            (_, Some(state)) => state.sign(),
            _ if pick.is_on[i] => State::Waiting.sign(),
            _ => State::NotChosen.sign(),
        };
        let start = [pick.here(i), mark];
        let [size, text] = what(item, path, state, screen.inner().saturating_sub(16));
        if let Some(State::Failed(_)) = state {
            // The reason needs the whole row.
            lines.push([&start[..], &[size.right(8), plain("  "), text]].concat());
            continue;
        }
        let note = item.name.as_deref().unwrap_or("not by purgd");
        let moved = item.moved.map_or("unknown".to_owned(), ago);
        lines.push(row(start, [size, text], note, &moved));
    }
    lines
}

/// The size, and the path or why it failed.
pub(super) fn what(item: &Trashed, path: String, state: Option<&State>, room: usize) -> [Span; 2] {
    let size = size(item.bytes);
    match state {
        Some(State::Done) => [dim(size), dim(path)],
        Some(State::Failed(why)) => [bold(size), plain(cut(&why.to_string(), room))],
        _ => [bold(size), plain(path)],
    }
}
