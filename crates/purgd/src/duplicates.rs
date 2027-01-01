//! Files that the user has more than once, by file: `purgd clean duplicates` to choose, and
//! `purgd explain duplicates` to look.

use purgd_core::engine::{Engine, Failure, Report};
use serde_json::json;

use crate::Outcome;
use crate::clean::old_scan;
use crate::list::{End, List, Make, as_json, end, stay};
use crate::rounds::Rounds;
use crate::scan::last_scan;
use crate::screen::{Line, Screen, bold, dim, green, look_first, plain};
use crate::text::size;

/// Names all of them at once.
pub const NAME: &str = "duplicates";
pub const COMMAND: &str = "purgd clean duplicates";

pub fn clean(engine: &Engine, screen: &mut Screen, is_yes: bool, is_new: bool) -> Outcome {
    if is_yes {
        let error = "Nothing was moved: only you can say which duplicates go.";
        return Err(Failure::new(error, "Run it without --yes to choose."));
    }
    let mut rounds = Rounds::default();
    let result = choose(engine, screen, &mut rounds, is_new);
    rounds.end(result, screen)
}

fn choose(engine: &Engine, screen: &mut Screen, rounds: &mut Rounds, mut is_new: bool) -> Outcome {
    let make: Make = &|found, report, _, _| {
        let mut list = List::of_duplicates(found, report);
        list.head = old_scan(engine, found);
        list.is_plan = true;
        list.stays = true;
        list
    };
    loop {
        let mut found = last_scan(engine, screen, None, is_new)?;
        if screen.options.json && found.report().duplicates.items == 0 {
            screen.json(&as_json(0, &[], &[]));
            return Ok(true);
        }
        if !screen.can_ask || screen.options.json {
            let report = found.report();
            if report.duplicates.items == 0 {
                screen.print(none());
                return Ok(true);
            }
            if !screen.options.json {
                let head = old_scan(engine, &found);
                let mut list = make(&found, &report, true, screen);
                let lines = [head, vec![Vec::new()], list.all_rows(screen)];
                screen.print_all(lines.concat());
            }
            let next = "Run it in a terminal to choose.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        match stay(&mut found, rounds, false, make, engine, screen)? {
            Some(End::ScanAgain) => is_new = true,
            Some(End::Cleaned(is_whole)) => return Ok(is_whole),
            None if rounds.is_empty() => {
                screen.print(none());
                return Ok(true);
            }
            Some(End::Left) if rounds.is_empty() => {
                screen.print([dim("Nothing was moved.")]);
                return Ok(true);
            }
            left => {
                let none_left = left
                    .is_none()
                    .then(|| vec![bold("No duplicates are left.")]);
                return end(rounds, none_left, 0, screen);
            }
        }
    }
}

pub fn explain(engine: &Engine, screen: &mut Screen) -> Outcome {
    let found = last_scan(engine, screen, None, false)?;
    let report = found.report();
    if screen.options.json {
        let items = report.copies().into_iter().map(|i| &report.items[i]);
        screen.json(&json!(items.collect::<Vec<_>>()));
        return Ok(true);
    }
    if report.duplicates.items == 0 {
        screen.print(none());
        return Ok(true);
    }
    let mut list = List::of_duplicates(&found, &report);
    list.has_boxes = false;
    let rows = list.all_rows(screen);
    screen.print_all([old_scan(engine, &found), vec![Vec::new()], rows].concat());
    screen.advise_free(look_first, report.duplicates.bytes, COMMAND);
    Ok(true)
}

fn none() -> Line {
    vec![green("✓  "), bold("No duplicates found.")]
}

/// The hint where they are left. `start` is "You have" or "You also have".
pub fn advise(start: &str, bytes: u64, screen: &mut Screen) {
    let title = [
        plain(format!("{start} ")),
        look_first(size(bytes)),
        plain(" in duplicates. Check them with"),
    ];
    screen.advise_with(look_first, &title, COMMAND);
}

/// What is free again if one of each stays, of those that are still there after a clean.
pub fn left(report: &Report) -> u64 {
    let copies = report.copies().into_iter();
    let copies = copies.map(|i| report.items[i].finding);
    let is_there = |path: &std::path::Path| path.symlink_metadata().is_ok();
    let copies = copies.filter(|copy| {
        let other = copy.may_be_duplicate_of.as_deref();
        is_there(&copy.path) && other.is_some_and(is_there)
    });
    copies.map(|copy| copy.freed).sum()
}
