//! `purgd trash`: what is in the Trash, and what to do with it.

mod list;
mod question;
mod work;

use std::collections::BTreeSet;

use clap::Subcommand;
use purgd_core::engine::{Engine, Failure, Trashed, find};
use serde_json::json;

use self::list::{List, table};
use self::question::Answer;
use self::work::{Work, nothing};
use crate::Outcome;
use crate::rounds::Rounds;
use crate::scan::end_if_stopped;
use crate::screen::{Screen, alarm, plain};
use crate::text::size;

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
            Work::new(false, named(items)?, None, screen).run(false, engine, screen)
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
            let mut work = Work::new(true, chosen, None, screen);
            match work.ask(screen) {
                Answer::Yes => work.run(true, engine, screen),
                Answer::No | Answer::Leave => nothing(screen),
            }
        }
        None if !screen.options.json && screen.can_ask && !screen.options.quiet => {
            browse(engine, screen, all)
        }
        None => {
            match all.is_empty() {
                _ if screen.options.json => screen.json(&json!(all)),
                true => screen.print([plain("The Trash is empty.")]),
                false => {
                    screen.print_all(table(&all, screen));
                    let ours = all.iter().filter(|item| item.is_ours());
                    let ours: Vec<_> = ours.map(|item| item.bytes).collect();
                    // This only takes what purgd moved.
                    if !ours.is_empty() {
                        let title = format!("Free {} for good?", size(ours.iter().sum()));
                        screen.advise(alarm(title), "purgd trash delete");
                    }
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

/// How much is in it that purgd moved. Nothing if it can't be read, as `purgd trash` says why.
pub fn ours(engine: &Engine, screen: &mut Screen) -> u64 {
    let all = list(engine, screen).unwrap_or_default();
    let ours = all.iter().filter(|item| item.is_ours());
    ours.map(|item| item.bytes).sum()
}

/// Until the user leaves or nothing is left. Only what was done stays in the terminal.
fn browse(engine: &Engine, screen: &mut Screen, all: Vec<Trashed>) -> Outcome {
    let mut list = List::new(all);
    let result = pick(&mut list, engine, screen);
    let is_whole = list.rounds.tell(screen);
    if result? {
        screen.print([plain("The Trash is empty.")]);
    }
    Ok(is_whole)
}

/// Returns whether nothing is left.
fn pick(list: &mut List, engine: &Engine, screen: &mut Screen) -> Outcome {
    while !list.is_empty() {
        let is_delete = match screen.pick(list, &List::picture, &List::press) {
            None | Some(Next::Leave) => return Ok(false),
            Some(Next::Open) => {
                list.open(engine, screen);
                continue;
            }
            Some(Next::Restore) => false,
            Some(Next::Delete) => true,
        };
        let mut work = Work::new(is_delete, list.chosen(), Some(list.bytes()), screen);
        let answer = if is_delete {
            work.ask(screen)
        } else {
            Answer::Yes
        };
        match answer {
            Answer::Yes => {}
            // With what was ticked.
            Answer::No => {
                list.close_card();
                continue;
            }
            Answer::Leave => return Ok(false),
        }
        let results = work.act(true, engine, screen)?;
        if screen.is_stopped {
            list.rounds.tell(screen);
            work.tell(true, &results, screen);
            list.rounds = Rounds::default();
            return Ok(false);
        }
        let round = work.round(results);
        let all = work.look_again(engine, screen);
        list.rounds.add(round);
        let all = all?;
        if screen.is_stopped {
            return Ok(false);
        }
        list.renew(all);
    }
    Ok(true)
}

/// What the user wants after the list.
enum Next {
    /// This can take a while.
    Open,
    Restore,
    Delete,
    Leave,
}
