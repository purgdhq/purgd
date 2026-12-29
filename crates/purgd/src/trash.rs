use std::collections::{BTreeSet, HashMap};
use std::iter;
use std::sync::atomic::Ordering;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use purgd_core::store::{Action, Status};
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::moves::{Moves, State};
use crate::scan::end_if_stopped;
use crate::screen::picture::{Pick, after_question, picking, turn};
use crate::screen::{Line, Screen, Span, Style, alarm, bold, dim, green, label, plain, red};
use crate::text::{ago, count, cut, names, shorten, size, split, width_of};

/// More are only counted, so that a large clean doesn't fill the window.
const MOST_NAMES: usize = 10;
/// The user's rules can have long ones, and paths can be longer still.
const LONGEST_NAME: usize = 40;

#[derive(Subcommand)]
pub enum TrashCommand {
    /// Move items back to where they were
    Restore {
        /// Names or paths from `purgd trash`
        #[arg(required = true)]
        items: Vec<String>,
    },
    /// Delete items for good. Without any, all that purgd moved
    Delete { items: Vec<String> },
}

pub fn trash(engine: &Engine, screen: &mut Screen, command: Option<&TrashCommand>) -> Outcome {
    let all = list(engine, screen)?;
    let items: Vec<_> = all.iter().map(|item| (&*item.id, &*item.path)).collect();
    let find = |text: &String| match find(text, &screen.home, &items)? {
        Some(i) => Ok(i),
        None => {
            let error = format!("{text} isn't in the Trash.");
            Err(Failure::with_command(
                error,
                "See what is in it.",
                "purgd trash",
            ))
        }
    };
    let named = |texts: &[String]| -> Result<Vec<&Trashed>, Failure> {
        // Two texts can mean the same item.
        let places = texts.iter().map(find).collect::<Result<BTreeSet<_>, _>>()?;
        Ok(places.into_iter().map(|i| &all[i]).collect())
    };
    match command {
        Some(TrashCommand::Restore { items }) => {
            let work = Work::new(false, named(items)?);
            let (done, ()) = work.run(engine, screen, &|line, _| vec![line], || ())?;
            done.tell(screen)
        }
        Some(TrashCommand::Delete { items }) => {
            let mut chosen = named(items)?;
            if items.is_empty() {
                chosen = all.iter().filter(|item| item.is_ours()).collect();
            }
            if chosen.is_empty() {
                let error = "Nothing that purgd moved is in the Trash.";
                return Err(Failure::with_command(
                    error,
                    "See all of the Trash.",
                    "purgd trash",
                ));
            }
            if screen.options.json || !screen.can_ask {
                let next = "Run the same command in a terminal to confirm.";
                return Err(Failure::new("Nothing was deleted.", next));
            }
            delete(engine, screen, chosen)
        }
        None if !screen.options.json && screen.can_ask && !screen.options.quiet => {
            browse(engine, screen, all)
        }
        None => {
            match all.is_empty() {
                _ if screen.options.json => screen.json(&json!(all)),
                true => empty(screen),
                false => {
                    let pick = Pick::new(vec![false; all.len()], false);
                    screen.print_all(table(&all, &pick, None, screen));
                }
            }
            Ok(true)
        }
    }
}

fn list(engine: &Engine, screen: &mut Screen) -> Result<Vec<Trashed>, Failure> {
    let all = screen.working(&engine.stop, "Looking into the Trash", || engine.trash())?;
    end_if_stopped(engine)?;
    Ok(all)
}

/// The list stays above the result if there is room, and says what happened to each item.
fn delete(engine: &Engine, screen: &mut Screen, items: Vec<&Trashed>) -> Outcome {
    let Some(pick) = confirm(&items, screen) else {
        screen.print([dim("Nothing was deleted.")]);
        return Ok(true);
    };
    let has_list = screen.has_room_for_more();
    let work = Work::new(true, items);
    let picture = |line: Line, screen: &Screen| match has_list {
        true => work.deleting(&pick, line, screen),
        false => vec![line],
    };
    let (done, ()) = work.run(engine, screen, &picture, || ())?;
    if !has_list {
        return done.tell(screen);
    }
    screen.record(&picture(done.line(), screen));
    let hidden = done.items.iter().enumerate();
    let hidden = hidden.filter(|(i, _)| !work.moves.is_in_view(*i));
    let hidden = hidden.filter_map(|(_, (_, action))| action.as_ref());
    let failed = hidden.filter(|action| action.result != Status::Done);
    done.tell_rest(failed, screen);
    Ok(done.is_whole())
}

/// The list goes in the end, but what happened stays.
fn browse(engine: &Engine, screen: &mut Screen, all: Vec<Trashed>) -> Outcome {
    let mut done = Vec::new();
    let is_empty = match all.is_empty() {
        true => Ok(true),
        false => use_keys(engine, screen, all, &mut done),
    };
    // Before an error, as it was done all the same.
    let mut is_fine = true;
    for done in together(done) {
        is_fine &= done.tell(screen)?;
    }
    if is_empty? {
        empty(screen);
    }
    Ok(is_fine)
}

/// Returns whether nothing is left in the Trash.
fn use_keys(
    engine: &Engine,
    screen: &mut Screen,
    all: Vec<Trashed>,
    done: &mut Vec<Done>,
) -> Result<bool, Failure> {
    let mut list = List::new(all);
    while let Some(is_delete) = screen.ask(&mut list, &List::picture, &List::press) {
        let List { all, pick, .. } = &list;
        let chosen: Vec<_> = pick.ticked(all).collect();
        if is_delete && confirm(&chosen, screen).is_none() {
            if screen.is_stopped {
                break;
            }
            // With what was ticked.
            continue;
        }
        let work = Work::in_list(is_delete, chosen, pick);
        let picture = |line: Line, screen: &Screen| {
            let last = (work.moves.states(), line);
            table(all, pick, Some(&last), screen)
        };
        let (now_done, now) = work.run(engine, screen, &picture, || engine.trash())?;
        let last = (work.moves.states(), now_done.line());
        done.push(now_done);
        if engine.stop.load(Ordering::Relaxed) {
            break;
        }
        let now = now?;
        if now.is_empty() {
            return Ok(true);
        }
        list.last = Some(Last { shown: last, now });
    }
    Ok(false)
}

/// The Trash with keys.
struct List {
    all: Vec<Trashed>,
    pick: Pick,
    last: Option<Last>,
}

/// What the last `r` or `d` did. It is shown until the next key.
struct Last {
    shown: (Vec<State>, Line),
    /// What is in the Trash since then.
    now: Vec<Trashed>,
}

impl List {
    fn new(all: Vec<Trashed>) -> Self {
        let pick = Pick::new(vec![false; all.len()], true);
        let last = None;
        Self { all, pick, last }
    }

    fn picture(&self, screen: &Screen) -> Vec<Line> {
        let last = self.last.as_ref().map(|last| &last.shown);
        table(&self.all, &self.pick, last, screen)
    }

    /// Returns whether to delete what is ticked, or else to restore it.
    fn press(&mut self, key: Key) -> Option<bool> {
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

fn empty(screen: &mut Screen) {
    screen.print([plain("The Trash is empty.")]);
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
fn table(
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
fn what(item: &Trashed, path: String, state: Option<&State>, room: usize) -> [Span; 2] {
    let size = size(item.bytes);
    match state {
        Some(State::Done) => [dim(size), dim(path)],
        Some(State::Failed(why)) => [bold(size), plain(cut(&why.to_string(), room))],
        _ => [bold(size), plain(path)],
    }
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

/// Shows exactly what would be deleted. After a no there is no `Pick`.
fn confirm(items: &[&Trashed], screen: &mut Screen) -> Option<Pick> {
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
fn question(items: &[&Trashed], pick: &Pick, screen: &Screen) -> Vec<Line> {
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

/// What would be deleted, or is being deleted, above `below`.
fn listed(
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

/// What is on the screen meanwhile, with a line about how far it is.
type Picture<'p> = &'p dyn Fn(Line, &Screen) -> Vec<Line>;

struct Work<'w> {
    is_delete: bool,
    items: Vec<&'w Trashed>,
    moves: Moves,
}

impl<'w> Work<'w> {
    /// In a list of its own.
    fn new(is_delete: bool, items: Vec<&'w Trashed>) -> Self {
        let pick = Pick::new(vec![true; items.len()], true);
        Self::in_list(is_delete, items, &pick)
    }

    /// The `items` are the ticked rows.
    fn in_list(is_delete: bool, items: Vec<&'w Trashed>, pick: &Pick) -> Self {
        let states = pick.is_on.iter().map(|is_on| match is_on {
            true => State::Waiting,
            false => State::NotChosen,
        });
        let rows = (0..pick.is_on.len()).filter(|i| pick.is_on[*i]);
        Self {
            is_delete,
            items,
            moves: Moves::new(states.collect(), rows.map(|row| vec![row]).collect()),
        }
    }

    /// `then` still belongs to it, so the picture stays until it is done.
    fn run<T: Send>(
        &self,
        engine: &Engine,
        screen: &mut Screen,
        picture: Picture,
        then: impl FnOnce() -> T + Send,
    ) -> Result<(Done, T), Failure> {
        let name = match self.is_delete {
            true => "Deleting for good",
            false => "Restoring",
        };
        let picture = |sign: Span, screen: &Screen| {
            let progress = self.moves.progress(sign, name, "", screen);
            picture(progress, screen)
        };
        let mut number = 0;
        let mut on_item = |action: &Action| {
            self.moves.set(number, &action.result);
            number += 1;
        };
        screen.during(&engine.stop, &picture, || {
            let results = match self.is_delete {
                true => engine.delete(&self.items, &mut on_item),
                false => engine.restore(&self.items, &mut on_item),
            }?;
            // Fewer than the items if it was stopped.
            let results = results.into_iter().map(Some).chain(iter::repeat(None));
            let items = self.items.iter().map(|item| (*item).clone());
            let done = Done {
                is_delete: self.is_delete,
                items: items.zip(results).collect(),
            };
            Ok((done, then()))
        })
    }

    /// The list of the question, with `last` where that was.
    fn deleting(&self, pick: &Pick, last: Line, screen: &Screen) -> Vec<Line> {
        let question = question(&self.items, pick, screen);
        let height = question.len();
        let (at, length) = (pick.at.unwrap_or(0), self.items.len());
        let follow = |room| self.moves.follow(room, at, length);
        let states = self.moves.states();
        let lines = listed(&self.items, pick, Some(&states), question, &follow, screen);
        after_question(lines, height, vec![last])
    }
}

struct Done {
    is_delete: bool,
    /// Without an `Action` if it was stopped before that one.
    items: Vec<(Trashed, Option<Action>)>,
}

/// What was restored, and what was deleted, as one each.
fn together(all: Vec<Done>) -> Vec<Done> {
    let mut kinds: Vec<Done> = Vec::new();
    for done in all {
        // Only what failed can be there again, and now something else happened to it.
        let is_again = |old: &Trashed| done.items.iter().any(|(new, _)| new.is_same(old));
        for kind in &mut kinds {
            kind.items.retain(|(item, _)| !is_again(item));
        }
        match kinds
            .iter_mut()
            .find(|kind| kind.is_delete == done.is_delete)
        {
            Some(kind) => kind.items.extend(done.items),
            None => kinds.push(done),
        }
    }
    kinds.retain(|kind| !kind.items.is_empty());
    kinds
}

impl Done {
    fn results(&self) -> impl Iterator<Item = &Action> {
        self.items.iter().filter_map(|(_, action)| action.as_ref())
    }

    fn good(&self) -> impl Iterator<Item = &Action> {
        self.results()
            .filter(|action| action.result == Status::Done)
    }

    fn is_whole(&self) -> bool {
        self.good().count() == self.items.len()
    }

    /// Of what was done. The path says more if several have the same name.
    fn names(&self, screen: &Screen) -> String {
        let is_done = |action: &Action| action.result == Status::Done;
        let done = self.items.iter();
        let done = done.filter(|(_, action)| action.as_ref().is_some_and(is_done));
        let done: Vec<_> = done.map(|(item, _)| item).collect();
        let longest = match screen.is_piped() {
            true => usize::MAX,
            false => LONGEST_NAME.min(screen.inner()),
        };
        let name = |item: &Trashed| {
            let same = done.iter().filter(|other| other.name == item.name);
            let name = item.name.clone().filter(|_| same.count() == 1);
            shorten(&name.unwrap_or_else(|| screen.tidy(&item.path)), longest)
        };
        let all: Vec<_> = done.iter().map(|item| name(item)).collect();
        names(&all, MOST_NAMES, " and ")
    }

    fn line(&self) -> Line {
        let bytes = size(self.good().map(|action| action.bytes).sum());
        let number = self.good().count();
        let items = count(number, "item");
        let text = match self.is_delete {
            true if number == 0 => return vec![bold("Nothing was deleted.")],
            false if number == 0 => return vec![bold("Nothing was restored.")],
            true => format!("Deleted {bytes} for good, {items}"),
            false => format!("Restored {bytes}, {items}"),
        };
        vec![green("✓  "), plain(text)]
    }

    /// Without a list.
    fn tell(&self, screen: &mut Screen) -> Outcome {
        if screen.options.json {
            screen.json(&json!(self.results().collect::<Vec<_>>()));
            return Ok(self.is_whole());
        }
        if self.good().next().is_some() {
            screen.print(self.line());
            if !screen.options.quiet {
                screen.print([plain("   "), dim(self.names(screen))]);
            }
        }
        let failed = self.results().filter(|a| a.result != Status::Done);
        self.tell_rest(failed, screen);
        Ok(self.is_whole())
    }

    /// What `failed`, and what else there is to know.
    fn tell_rest<'d>(&'d self, failed: impl Iterator<Item = &'d Action>, screen: &mut Screen) {
        let why = |action: &Action| format!("{}: {}", screen.tidy(&action.path), action.result);
        let failed = failed.map(why).collect();
        screen.few(&red("✕  "), failed, "left in the Trash.");
        screen.warn_unlogged(self.results());
        if self.results().count() < self.items.len() {
            let done = self.good().count();
            let left = count(self.items.len() - done, "item");
            let done = count(done, "item");
            screen.warn(format!("Stopped. {done} done, {left} left in the Trash."));
        }
    }
}
