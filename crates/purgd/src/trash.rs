use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use purgd_core::store::{Action, Status};
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::screen::{
    Line, Pick, Screen, Span, Style, ago, alarm, bold, count, dim, green, label, next, picking,
    plain, red, shorten, size, turn,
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
        Some(TrashCommand::Restore { items }) => {
            let is_fine = act(engine, screen, false, &named(items)?)?;
            look_back(screen);
            Ok(is_fine)
        }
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
            if !confirm(&chosen, screen) {
                screen.print([dim("Nothing was deleted.")]);
                return Ok(true);
            }
            let is_fine = act(engine, screen, true, &chosen)?;
            look_back(screen);
            Ok(is_fine)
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
                    screen.print_all(table(&all, &pick, screen));
                }
            }
            Ok(true)
        }
    }
}

fn list(engine: &Engine, screen: &mut Screen) -> Result<Vec<Trashed>, Failure> {
    screen.working(&engine.stop, "Looking into the Trash", || engine.trash())
}

fn browse(engine: &Engine, screen: &mut Screen, mut all: Vec<Trashed>) -> Outcome {
    let mut is_fine = true;
    let mut pick = Pick::new(vec![false; all.len()], true);
    while !all.is_empty() && !engine.stop.load(Ordering::Relaxed) {
        let picture = |pick: &Pick, screen: &Screen| table(&all, pick, screen);
        let press = |pick: &mut Pick, key| {
            pick.press(key);
            let is_act = matches!(key, Key::Char('r' | 'd')) && pick.is_on.contains(&true);
            is_act.then_some(key == Key::Char('d'))
        };
        let answer = screen.ask(&mut pick, &picture, &press);
        let Some(is_delete) = answer else {
            return Ok(is_fine);
        };
        let chosen: Vec<_> = pick.ticked(&all).collect();
        if is_delete && !confirm(&chosen, screen) {
            if screen.is_stopped {
                return Ok(is_fine);
            }
            // With what was ticked.
            continue;
        }
        is_fine &= act(engine, screen, is_delete, &chosen)?;
        all = list(engine, screen)?;
        pick = Pick::new(vec![false; all.len()], true);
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

fn look_back(screen: &mut Screen) {
    if !screen.options.json {
        let text = "What was moved, restored and deleted.";
        screen.advise(next("Want to look back?"), "purgd history", text);
    }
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

fn table(all: &[Trashed], pick: &Pick, screen: &Screen) -> Vec<Line> {
    let bytes = size(all.iter().map(|item| item.bytes).sum());
    let items = count(all.len(), "item");
    let text = format!("  {items}, {bytes}. They still take space until deleted.");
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
    let paths = paths.map(|path| plain(shorten(&path, most)));
    // Of all, so that nothing jumps while scrolling.
    let widest = paths.clone().map(|path| path.width()).max().unwrap_or(0);
    let row = |start: [Span; 2], [size, path]: [Span; 2], note, moved: &str| {
        let size = [size.right(8), plain("  ")];
        let rest = [
            path.tab(most),
            dim(note).left(notes - 2),
            dim(if has_age { moved } else { "" }),
        ];
        [&start[..], &size, &rest].concat()
    };
    let indent = plain(if pick.at.is_some() { "    " } else { "  " });
    let titles = [dim("Size"), dim("Was at").left(widest.max(6).min(most))];
    let mut lines = vec![row([plain("  "), indent], titles, "", "Moved")];
    for (i, (item, path)) in all.iter().zip(paths).enumerate() {
        let mark = match (pick.at, pick.is_on[i]) {
            (None, _) => plain("  "),
            (_, true) => green("[✓] "),
            (_, false) => dim("[ ] "),
        };
        let note = item.name.as_deref().unwrap_or("not by purgd");
        let moved = item.moved.map_or("unknown".to_owned(), ago);
        let what = [bold(size(item.bytes)), path];
        lines.push(row([pick.here(i), mark], what, note, &moved));
    }
    let head = vec![vec![label("Trash"), dim(text)]];
    // An empty line, and the titles.
    let start = screen.lay_out(std::slice::from_ref(&head)).len() + 2;
    let list = start..start + all.len();
    let Some(at) = pick.at else {
        let lines = screen.lay_out(&[head, lines]);
        return [lines, hint(all, screen)].concat();
    };
    let keys = "↑↓ move, Space select, r restore, d delete for good, q leave";
    let mut parts = vec![head, lines, vec![vec![dim(keys)]]];
    let number = pick.ticked(all).count();
    if number > 0 {
        let restore = plain(format!("Restore {number}    "));
        let delete = red(format!("Delete {number} for good…"));
        parts.push(vec![vec![restore, delete]]);
    }
    let mut lines = screen.lay_out(&parts);
    if number == 0 {
        lines.extend(hint(all, screen));
    }
    screen.scroll(lines, list, all.len(), &picking(at, all.len()))
}

/// Shows exactly what would be deleted.
fn confirm(items: &[&Trashed], screen: &mut Screen) -> bool {
    let bytes = size(items.iter().map(|item| item.bytes).sum());
    let number = count(items.len(), "item");
    let question = [
        red(format!("Delete {number}, {bytes}, for good?")),
        plain(" This can't be undone."),
    ];
    let delete = format!("Delete {bytes} for good");
    let buttons = [(Style::Danger, &*delete), (Style::Button, "Keep them")];
    let picture = |pick: &Pick, screen: &Screen| {
        let rows = items.iter().enumerate().map(|(i, item)| {
            let most = screen.inner().saturating_sub(12);
            let path = plain(shorten(&screen.tidy(&item.path), most));
            let size = bold(size(item.bytes)).right(8);
            vec![pick.here(i), size, plain("  "), path]
        });
        let mut lines = screen.lay_out(&[rows.collect()]);
        lines.push(Vec::new());
        lines.extend(screen.with_buttons(&question, &buttons, pick.button));
        let view = picking(pick.at.unwrap_or(0), items.len());
        screen.scroll(lines, 1..1 + items.len(), items.len(), &view)
    };
    let press = |pick: &mut Pick, key| {
        if key != Key::Char(' ') {
            pick.press(key);
        }
        turn(&mut pick.button, 2, key).then_some(pick.button == 0)
    };
    let mut pick = Pick::new(vec![true; items.len()], true);
    pick.button = 1;
    screen.ask(&mut pick, &picture, &press) == Some(true)
}

fn act(engine: &Engine, screen: &mut Screen, is_delete: bool, items: &[&Trashed]) -> Outcome {
    let results = match is_delete {
        true => screen.working(&engine.stop, "Deleting for good", || engine.delete(items)),
        false => screen.working(&engine.stop, "Restoring", || engine.restore(items)),
    }?;
    let (done, failed): (Vec<_>, Vec<_>) = results.iter().partition(|a| a.result == Status::Done);
    // Fewer results if it was stopped.
    let is_fine = done.len() == items.len();
    if screen.options.json {
        screen.json(&json!(results));
        return Ok(is_fine);
    }
    let bytes = size(done.iter().map(|action| action.bytes).sum());
    let number = count(done.len(), "item");
    match is_delete {
        _ if done.is_empty() => {}
        true => screen.done(format!("Deleted {bytes} for good, {number}")),
        false => screen.done(format!("Restored {bytes}, {number}")),
    }
    let why = |action: &&Action| format!("{}: {}", screen.tidy(&action.path), action.result);
    let failed = failed.iter().map(why).collect();
    screen.few(&red("✕  "), failed, "stay in the Trash.");
    screen.warn_unlogged(&results);
    if results.len() < items.len() {
        let left = count(items.len() - done.len(), "item");
        screen.warn(format!("Stopped. {number} done, {left} left in the Trash."));
    }
    Ok(is_fine)
}
