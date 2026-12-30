//! Files that the user has more than once, by file: `purgd clean duplicates` to choose, and
//! `purgd explain duplicates` to look.

use purgd_core::engine::{Engine, Failure, Found, Report};
use serde_json::json;

use crate::Outcome;
use crate::clean::came_from;
use crate::list::{End, List, as_json};
use crate::scan::last_scan;
use crate::screen::{Line, Screen, bold, dim, green, look_first, plain};
use crate::text::size;

/// Names all of them at once.
pub const NAME: &str = "duplicates";
pub const COMMAND: &str = "purgd clean duplicates";

pub fn clean(engine: &Engine, screen: &mut Screen, is_yes: bool, mut is_new: bool) -> Outcome {
    if is_yes {
        let error = "Nothing was moved: only you can say which duplicates go.";
        return Err(Failure::new(error, "Run it without --yes to choose."));
    }
    loop {
        let found = last_scan(engine, screen, None, is_new)?;
        let report = found.report();
        if report.duplicates.items == 0 {
            match screen.options.json {
                true => screen.json(&as_json(0, &[], &[])),
                false => screen.print(none()),
            }
            return Ok(true);
        }
        let head = head(engine, &found);
        let mut list = List::of_duplicates(&found, &report).below(head.clone());
        if !screen.can_ask || screen.options.json {
            if !screen.options.json {
                let lines = [head, vec![Vec::new()], list.all_rows(screen)];
                screen.print_all(lines.concat());
            }
            let next = "Run it in a terminal to choose.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        match list.for_plan().open(false, engine, screen)? {
            End::ScanAgain => is_new = true,
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left => {
                screen.print([dim("Nothing was moved.")]);
                return Ok(true);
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
    let rows = List::of_duplicates(&found, &report)
        .without_boxes()
        .all_rows(screen);
    screen.print_all([head(engine, &found), vec![Vec::new()], rows].concat());
    screen.advise_free(look_first, report.duplicates.bytes, COMMAND);
    Ok(true)
}

fn head(engine: &Engine, found: &Found) -> Vec<Line> {
    vec![Vec::new(), came_from(engine, found, true, plain)]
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
