//! `purgd trash`: what is in the Trash, and what to do with it.

mod list;
mod question;
mod work;

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use purgd_core::store::Status;
use serde_json::json;

use self::list::{Last, List, table};
use self::question::confirm;
use self::work::{Done, Work, together};
use crate::Outcome;
use crate::scan::end_if_stopped;
use crate::screen::picture::Pick;
use crate::screen::{Line, Screen, dim, plain};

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

fn empty(screen: &mut Screen) {
    screen.print([plain("The Trash is empty.")]);
}
