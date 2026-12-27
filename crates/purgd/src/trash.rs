//! `purgd trash`: see, restore or delete what is in the Trash.

use std::sync::atomic::Ordering;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::screen::{
    Line, Pick, Screen, Style, ago, bold, count, dim, green, label, plain, red, size,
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
        Some(i) => Ok(&all[i]),
        None => {
            let error = format!("{text} isn't in the Trash.");
            Err(Failure::new(error, "To see what is: purgd trash"))
        }
    };
    match command {
        Some(TrashCommand::Restore { items }) => {
            let chosen = items.iter().map(find).collect::<Result<Vec<_>, _>>()?;
            act(engine, screen, false, &chosen)
        }
        Some(TrashCommand::Delete { items }) => {
            let mut chosen = items.iter().map(find).collect::<Result<Vec<_>, _>>()?;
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
                true => screen.print([plain("The Trash is empty.")]),
                false => screen.show(&table(
                    &all,
                    &Pick::new(vec![false; all.len()], false),
                    screen,
                )),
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
        let picture = |pick: &Pick, screen: &Screen| screen.lay_out(&table(&all, pick, screen));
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
        screen.print([plain("The Trash is empty.")]);
    }
    Ok(is_fine)
}

fn table(all: &[Trashed], pick: &Pick, screen: &Screen) -> Vec<Vec<Line>> {
    let bytes = size(all.iter().map(|item| item.bytes).sum());
    let items = count(all.len(), "item");
    let text = format!("  {items} · {bytes} · still taking space until deleted");
    let notes = if screen.is_wide() { 26 } else { 2 };
    // Without anybody to scroll, paths are more useful whole.
    let is_whole = !screen.is_fancy && pick.at.is_none();
    let paths = all.iter().map(|item| plain(screen.tidy(&item.path)));
    let places = match is_whole {
        true => paths.clone().map(|path| path.width()).max().unwrap_or(0),
        false => screen.inner().saturating_sub(notes + 29),
    };
    let row = |here, mark, size: crate::screen::Span, path: crate::screen::Span, note, moved| {
        let (path, note) = (path.left(places), dim(note).left(notes - 2));
        let space = || plain("  ");
        vec![
            here,
            mark,
            size.right(8),
            space(),
            path,
            space(),
            note,
            dim(moved),
        ]
    };
    let space = || plain("  ");
    let head = row(
        space(),
        space(),
        dim("Size"),
        dim("Was at"),
        "",
        "Moved".to_owned(),
    );
    let mut lines = vec![head];
    let window = screen.window(pick, 9, 1);
    let shown = all.iter().zip(paths).enumerate();
    for (i, (item, path)) in shown.take(window.end).skip(window.start) {
        let mark = green(if pick.is_on[i] { "● " } else { "  " });
        let note = item.name.as_deref().unwrap_or("not by purgd");
        let moved = item.moved.map_or("unknown".to_owned(), ago);
        lines.push(row(
            pick.here(i),
            mark,
            bold(size(item.bytes)),
            path,
            note,
            moved,
        ));
    }
    let mut parts = vec![vec![vec![label("Trash"), dim(text)]], lines];
    if pick.at.is_some() {
        let mut keys =
            "↑↓ move · Space select · r restore · d delete for good · q leave".to_owned();
        if window.len() < all.len() {
            keys += &format!(" · {} of {} shown", window.len(), all.len());
        }
        let number = pick.ticked(all).count();
        let restore = plain(format!("Restore {number}    "));
        let delete = red(format!("Delete {number} for good…"));
        let buttons = match number {
            0 => vec![dim("Select items with Space.")],
            _ => vec![restore, delete],
        };
        parts.extend([vec![vec![dim(keys)]], vec![buttons]]);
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
    let name = if is_delete {
        "Deleting for good"
    } else {
        "Restoring"
    };
    let results = screen.working(&engine.stop, name, || match is_delete {
        true => engine.delete(items),
        false => engine.restore(items),
    })?;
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
    Ok(is_fine)
}
