//! `purgd trash`: see, restore or delete what is in the Trash.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::screen::{
    Line, Pick, Screen, Span, Style, ago, alarm, bold, count, dim, green, label, plain, red,
    shorten, size,
};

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
            Err(Failure::new(error, "To see what is: purgd trash"))
        }
    };
    let named = |texts: &[String]| -> Result<Vec<&Trashed>, Failure> {
        // Two texts can mean the same item.
        let places = texts.iter().map(find).collect::<Result<BTreeSet<_>, _>>()?;
        Ok(places.into_iter().map(|i| &all[i]).collect())
    };
    match command {
        Some(TrashCommand::Restore { items }) => act(engine, screen, false, &named(items)?),
        Some(TrashCommand::Delete { items }) => {
            let mut chosen = named(items)?;
            if items.is_empty() {
                chosen = all.iter().filter(|item| item.name.is_some()).collect();
            }
            if chosen.is_empty() {
                let error = "Nothing that purgd moved is in the Trash.";
                return Err(Failure::new(error, "To see all of it: purgd trash"));
            }
            if screen.options.json || !screen.can_ask {
                let next = "Run it in a terminal to confirm.";
                return Err(Failure::new("Nothing was deleted.", next));
            }
            Ok(!confirm(&chosen, screen) || act(engine, screen, true, &chosen)?)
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
                    screen.show(&table(&all, &pick, screen));
                    screen.print_all(hint(&all, screen));
                }
            }
            Ok(true)
        }
    }
}

fn list(engine: &Engine, screen: &mut Screen) -> Result<Vec<Trashed>, Failure> {
    screen.working(&engine.stop, "Looking into the Trash", || engine.trash())
}

/// Lets the user pick and act, until there is nothing left or they leave.
fn browse(engine: &Engine, screen: &mut Screen, mut all: Vec<Trashed>) -> Outcome {
    let mut is_fine = true;
    while !all.is_empty() && !engine.stop.load(Ordering::Relaxed) {
        let mut pick = Pick::new(vec![false; all.len()], true);
        let picture = |pick: &Pick, screen: &Screen| {
            let mut lines = screen.lay_out(&table(&all, pick, screen));
            if !pick.is_on.contains(&true) {
                lines.extend(hint(&all, screen));
            }
            lines
        };
        let press = |pick: &mut Pick, key| {
            pick.press(key);
            let is_act = matches!(key, Key::Char('r' | 'd')) && pick.is_on.contains(&true);
            is_act.then_some(key == Key::Char('d'))
        };
        let answer = screen.ask(&mut pick, &picture, &press);
        screen.draw(&[]);
        let Some(is_delete) = answer else {
            return Ok(is_fine);
        };
        let chosen: Vec<_> = pick.ticked(&all).collect();
        if !is_delete || confirm(&chosen, screen) {
            is_fine &= act(engine, screen, is_delete, &chosen)?;
        }
        all = list(engine, screen)?;
    }
    if all.is_empty() {
        empty(screen);
    }
    Ok(is_fine)
}

fn empty(screen: &mut Screen) {
    screen.print([plain("The Trash is empty.")]);
    screen.suggest_scan("Want to free space?");
}

/// `purgd trash delete` only takes what purgd moved.
fn hint(all: &[Trashed], screen: &Screen) -> Vec<Line> {
    let ours = all.iter().filter(|item| item.name.is_some());
    let bytes: Vec<_> = ours.map(|item| item.bytes).collect();
    if bytes.is_empty() {
        return Vec::new();
    }
    let title = format!("Free {} for good?", size(bytes.iter().sum()));
    screen.hint(alarm(title), "purgd trash delete", "This can't be undone.")
}

fn table(all: &[Trashed], pick: &Pick, screen: &Screen) -> Vec<Vec<Line>> {
    let bytes = size(all.iter().map(|item| item.bytes).sum());
    let items = count(all.len(), "item");
    let text = format!("  {items}, {bytes}. They still take space until deleted.");
    let notes = if screen.is_wide() { 26 } else { 2 };
    // Without anybody to scroll, paths are more useful whole.
    let most = match !screen.is_fancy && pick.at.is_none() {
        true => usize::MAX,
        false => screen.inner().saturating_sub(notes + 28),
    };
    let paths = all.iter().map(|item| screen.tidy(&item.path));
    let paths = paths.map(|path| plain(shorten(&path, most)));
    // Of all, so that nothing jumps while scrolling.
    let widest = paths.clone().map(|path| path.width()).max().unwrap_or(0);
    let row = |start: [Span; 2], [size, path]: [Span; 2], note, moved: &str| {
        let size = [size.right(8), plain("  ")];
        let rest = [path.tab(most), dim(note).left(notes - 2), dim(moved)];
        [&start[..], &size, &rest].concat()
    };
    let titles = [dim("Size"), dim("Was at").left(widest.max(6).min(most))];
    let mut lines = vec![row([plain("  "), plain("  ")], titles, "", "Moved")];
    // In narrow windows the texts around the list take more lines.
    let window = screen.window(pick, if screen.is_wide() { 10 } else { 12 }, 1);
    let shown = all.iter().zip(paths).enumerate();
    for (i, (item, path)) in shown.take(window.end).skip(window.start) {
        let mark = green(if pick.is_on[i] { "● " } else { "  " });
        let note = item.name.as_deref().unwrap_or("not by purgd");
        let moved = item.moved.map_or("unknown".to_owned(), ago);
        let what = [bold(size(item.bytes)), path];
        lines.push(row([pick.here(i), mark], what, note, &moved));
    }
    let mut parts = vec![vec![vec![label("Trash"), dim(text)]], lines];
    if pick.at.is_some() {
        let mut keys = "↑↓ move, Space select, r restore, d delete for good, q leave".to_owned();
        if window.len() < all.len() {
            keys += &format!(". {} of {} shown", window.len(), all.len());
        }
        let number = pick.ticked(all).count();
        let restore = plain(format!("Restore {number}    "));
        let delete = red(format!("Delete {number} for good…"));
        parts.push(vec![vec![dim(keys)]]);
        if number > 0 {
            parts.push(vec![vec![restore, delete]]);
        }
    }
    parts
}

/// Shows exactly what would be deleted.
fn confirm(items: &[&Trashed], screen: &mut Screen) -> bool {
    let rest = " This can't be undone, not even from the Trash.";
    let title = vec![red("Delete for good?"), plain(rest)];
    let lines = items.iter().map(|item| {
        let path = format!("  {}", screen.tidy(&item.path));
        vec![bold(size(item.bytes)).right(8), plain(path)]
    });
    let lines = lines.collect();
    screen.show(&[vec![title], lines]);
    let bytes = size(items.iter().map(|item| item.bytes).sum());
    let delete = format!("Delete {bytes} for good");
    let buttons = [(Style::Danger, &*delete), (Style::Button, "Keep them")];
    let is_sure = screen.choose(&[], &buttons, 1) == Some(0);
    if !is_sure {
        screen.print([dim("Nothing was deleted.")]);
    }
    is_sure
}

fn act(engine: &Engine, screen: &mut Screen, is_delete: bool, items: &[&Trashed]) -> Outcome {
    let results = match is_delete {
        true => screen.working(&engine.stop, "Deleting for good", || engine.delete(items)),
        false => screen.working(&engine.stop, "Restoring", || engine.restore(items)),
    }?;
    let (done, failed): (Vec<_>, Vec<_>) = results.iter().partition(|a| a.result == "done");
    // Fewer results if it was stopped.
    let is_fine = done.len() == items.len();
    if screen.options.json {
        screen.json(&json!(results));
        return Ok(is_fine);
    }
    let bytes = size(done.iter().map(|action| action.bytes).sum());
    match is_delete {
        _ if done.is_empty() => {}
        true => screen.done(format!("Deleted for good. {bytes} is free now.")),
        false => screen.done(format!("Restored {bytes} to where it was.")),
    }
    for action in &failed {
        let text = format!("{}: {}", screen.tidy(&action.path), action.result);
        screen.print([red("✕ "), plain(text)]);
    }
    screen.warn_unlogged(&results);
    if results.len() < items.len() {
        let left = count(items.len() - done.len(), "item");
        let done = count(done.len(), "item");
        screen.warn(format!("Stopped. {done} done, {left} left in the Trash."));
    }
    Ok(is_fine)
}
