use purgd_core::age::Age;
use purgd_core::engine::{Engine, Run};
use purgd_core::store::What;
use serde_json::json;

use crate::Outcome;
use crate::screen::rows::{Columns, Place, Row, START, Sorted};
use crate::screen::{Line, Screen, bold, dim, next, plain, yellow};
use crate::text::{age, count, size, width_of};
use crate::trash;

pub fn history(engine: &Engine, screen: &mut Screen) -> Outcome {
    let history = engine.history()?;
    if screen.options.json {
        screen.json(&json!(history));
        return Ok(true);
    }
    let freed = bold(size(history.freed_bytes));
    let head = vec![plain("   Freed "), freed, plain(" in total")];
    if screen.options.quiet {
        screen.print(head);
        return Ok(true);
    }
    let runs = &history.runs;
    if runs.is_empty() {
        screen.print([plain("Nothing was cleaned yet.")]);
        return Ok(true);
    }
    // Read first, so that nothing is below the list while it takes time.
    let trash = trash::ours(engine, screen);
    let most = if screen.options.verbose {
        runs.len()
    } else {
        20
    };
    let mut lines = vec![Vec::new()];
    if history.freed_bytes > 0 {
        lines.extend([head, Vec::new()]);
    }
    lines.extend(table(&runs[..most.min(runs.len())], screen));
    if runs.len() > most {
        let older = runs.len() - most;
        let text = format!("{older} older entries. To see all: purgd history -v");
        lines.push(vec![plain(" ".repeat(START)), dim(text)]);
    }
    screen.print_all(lines);
    if trash > 0 {
        let title = [
            next(size(trash)),
            plain(" is still in the Trash. Free it with"),
        ];
        screen.advise_with(next, &title, "purgd trash");
    }
    Ok(true)
}

pub fn table(runs: &[Run], screen: &Screen) -> Vec<Line> {
    let rows = runs.iter().map(|run| Row {
        mark: if run.error.is_some() {
            yellow(" ! ")
        } else {
            plain("")
        },
        bytes: run.bytes,
        place: Place::default(),
        name: what(run),
        last: match run.age {
            Age::Today => format!("today {}", &run.when[11..16]),
            other => age(other),
        },
        is_kept: false,
    });
    let rows: Vec<_> = rows.collect();
    let widest = rows.iter().map(|row| width_of(&row.name)).max();
    let last = rows.iter().map(|row| width_of(&row.last)).max();
    let columns = Columns::with_both(widest.unwrap_or(0), last.unwrap_or(0), screen);
    let mut lines = vec![columns.titles("What", "When", Sorted::Safety)];
    for (row, run) in rows.into_iter().zip(runs) {
        lines.push(columns.row(false, row));
        if let Some(why) = &run.error {
            // What to do next only helped at the time.
            let why = vec![plain(" ".repeat(START)), dim(&*why.error)];
            lines.extend(screen.fold(why, screen.width.saturating_sub(1)));
        }
    }
    lines
}

/// "Moved 4 items to Trash".
fn what(run: &Run) -> String {
    let items = match &run.items[..] {
        [only] => only.clone(),
        all => count(all.len(), "item"),
    };
    let (done, not_done, end) = match run.what {
        What::Clean => ("Moved", "Not moved", " to Trash"),
        What::Restore => ("Restored", "Not restored", ""),
        What::Remove => ("Removed", "Not removed", ""),
        What::Delete => ("Deleted", "Not deleted", " for good"),
    };
    match &run.error {
        None => format!("{done} {items}{end}"),
        Some(_) if run.is_known => format!("{not_done}: {items}"),
        Some(_) => format!("Not known: {items}"),
    }
}
