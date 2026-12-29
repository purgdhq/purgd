//! Asks before anything is deleted for good, with all that would be.

use std::collections::HashMap;

use purgd_core::engine::Trashed;

use super::list::what;
use crate::keys::Key;
use crate::moves::State;
use crate::screen::picture::{Pick, picking, turn};
use crate::screen::{Line, Screen, Span, Style, dim, plain, red};
use crate::text::{count, shorten, size, split, width_of};

/// Shows exactly what would be deleted. After a no there is no `Pick`.
pub(super) fn confirm(items: &[&Trashed], screen: &mut Screen) -> Option<Pick> {
    let picture = |pick: &Pick, screen: &Screen| {
        let question = question(items, pick, screen);
        let view = picking(pick.at.unwrap_or(0), items.len());
        listed(items, pick, None, question, &view, screen)
    };
    let press = |pick: &mut Pick, key| {
        if key != Key::Char(' ') {
            pick.press(key);
        }
        turn(&mut pick.button, 2, key).then_some(pick.button == 0)
    };
    let mut pick = Pick::new(vec![true; items.len()], true);
    pick.button = 1;
    let answer = screen.ask(&mut pick, &picture, &press);
    (answer == Some(true)).then_some(pick)
}

/// What is below the list.
pub(super) fn question(items: &[&Trashed], pick: &Pick, screen: &Screen) -> Vec<Line> {
    let bytes = size(items.iter().map(|item| item.bytes).sum());
    let number = count(items.len(), "item");
    let question = [
        red(format!("Delete {number}, {bytes} for good?")),
        plain(" This can't be undone."),
    ];
    let delete = format!("Delete {bytes} for good");
    let buttons = [(Style::Danger, &*delete), (Style::Button, "Keep them")];
    let mut lines = whole_path(items, pick, screen);
    lines.extend(screen.with_buttons(&question, &buttons, pick.button));
    lines
}

/// The whole path of the row with the cursor, if there was too little room for one of them. It has
/// the same height for each row, so that nothing moves.
fn whole_path(items: &[&Trashed], pick: &Pick, screen: &Screen) -> Vec<Line> {
    let paths = items.iter().map(|item| screen.tidy(&item.path));
    let paths: Vec<_> = paths.collect();
    let room = path_room(items, screen);
    if paths.iter().all(|path| width_of(path) <= room) {
        return Vec::new();
    }
    let lines = paths.iter().map(|path| split(path, screen.inner()));
    let lines: Vec<_> = lines.collect();
    let height = lines.iter().map(Vec::len).max().unwrap_or(0);
    let here = lines[pick.at.unwrap_or(0)].iter();
    let mut here: Vec<_> = here.map(|line| vec![plain("  "), plain(line)]).collect();
    // With an empty line after it.
    here.resize(height + 1, Vec::new());
    here
}

fn path_room(items: &[&Trashed], screen: &Screen) -> usize {
    let names = extra_names(items);
    let widest = names.values().map(|name| width_of(name)).max();
    screen.inner().saturating_sub(12 + widest.unwrap_or(0))
}

/// Items that were at the same path only differ in the name that `purgd trash delete` takes.
fn extra_names(items: &[&Trashed]) -> HashMap<usize, String> {
    let mut number = HashMap::new();
    for item in items {
        *number.entry(&item.path).or_insert(0) += 1;
    }
    let same = items.iter().enumerate();
    let same = same.filter(|(_, item)| number[&item.path] > 1);
    same.map(|(i, item)| (i, format!("  {}", item.id)))
        .collect()
}

/// What would be deleted, or is being deleted, above `below`.
pub(super) fn listed(
    items: &[&Trashed],
    pick: &Pick,
    states: Option<&[State]>,
    below: Vec<Line>,
    view: &dyn Fn(usize) -> (usize, String),
    screen: &Screen,
) -> Vec<Line> {
    let (room, names) = (path_room(items, screen), extra_names(items));
    let rows = items.iter().enumerate().map(|(i, item)| {
        let state = states.map(|states| &states[i]);
        let start = match state {
            None => pick.here(i),
            Some(State::Waiting | State::NotChosen) => plain("  "),
            Some(state) => {
                let Span(style, sign) = state.sign();
                Span(style, sign.trim().to_owned()).left(2)
            }
        };
        let path = shorten(&screen.tidy(&item.path), room);
        let [size, text] = what(item, path, state, room);
        let name = names.get(&i).map_or("", String::as_str);
        vec![start, size.right(8), plain("  "), text, dim(name)]
    });
    let mut lines = screen.lay_out(&[rows.collect()]);
    lines.push(Vec::new());
    lines.extend(below);
    screen.scroll(lines, 1..1 + items.len(), items.len(), 18, view)
}
