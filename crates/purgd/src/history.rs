//! `purgd history`: what was cleaned, and when.

use purgd_core::engine::{Engine, History, Run};
use serde_json::json;

use crate::Outcome;
use crate::screen::{Line, Screen, bold, dim, green, label, plain, size, yellow};

const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";

pub fn history(engine: &Engine, screen: &mut Screen) -> Outcome {
    let history = engine.history()?;
    if screen.options.json {
        screen.json(&json!(history));
        return Ok(true);
    }
    let freed = bold(format!("  {}", size(history.freed_bytes)));
    let head = vec![
        label("Freed for good"),
        freed,
        dim("  since you started using purgd"),
    ];
    if screen.options.quiet {
        screen.print(head);
        return Ok(true);
    }
    let (runs, note) = (
        &history.runs,
        "Space counts as freed only when it leaves the Trash.",
    );
    let note = vec![dim(format!("{note} Kept on this computer only."))];
    if runs.is_empty() {
        let none = vec![plain("Nothing was cleaned yet.")];
        screen.show(&[vec![head], vec![none], vec![note]]);
        return Ok(true);
    }
    let limit = if screen.options.verbose {
        runs.len()
    } else {
        runs.len().min(20)
    };
    let titles = [
        dim("When").left(15),
        dim("What").left(20),
        dim("Size").right(8),
    ];
    let mut rows = vec![[&titles[..], &[dim("  Items")]].concat()];
    rows.extend(
        runs[..limit]
            .iter()
            .flat_map(|run| row(run, &history, screen)),
    );
    if runs.len() > limit {
        let more = runs.len() - limit;
        rows.push(vec![dim(format!("and {more} older · purgd history -v"))]);
    }
    screen.show(&[vec![head], chart(&history), rows, vec![note]]);
    Ok(true)
}

/// Two lines of bars, one for each month.
fn chart(history: &History) -> Vec<Line> {
    let most = history.months.iter().map(|(_, bytes)| *bytes).max();
    let line = |below: u64| {
        let bars = history.months.iter().map(|(_, bytes)| {
            // At least a thin line, so that an empty month is seen too.
            let level = (bytes * 16).div_ceil(most.unwrap_or(0).max(1)).max(1);
            let level = level.saturating_sub(below).min(8) as usize;
            dim(" ▁▂▃▄▅▆▇█"
                .chars()
                .skip(level)
                .take(1)
                .collect::<String>()
                .repeat(3)
                + " ")
        });
        let mut bars: Line = bars.collect();
        if let Some(now) = bars.last_mut() {
            *now = green(&*now.1);
        }
        bars
    };
    let first = month(&history.months[0].0);
    let text = dim(format!("  per month, {first} to now"));
    vec![line(8), [line(0), vec![text]].concat()]
}

fn row(run: &Run, history: &History, screen: &Screen) -> Vec<Line> {
    let (year, day, time) = (&run.when[..4], &run.when[8..10], &run.when[11..16]);
    let when = match history.now.starts_with(&run.when[..10]) {
        true => format!("today {time}"),
        false if history.now.starts_with(year) => format!("{} {day}", month(&run.when)),
        false => format!("{} {day} {year}", month(&run.when)),
    };
    let what = match (&*run.what, &run.error) {
        ("clean", None) => plain("Moved to Trash"),
        ("restore", None) => plain("Restored"),
        (_, None) => green("Deleted for good"),
        ("clean", _) => yellow("! Not moved"),
        ("restore", _) => yellow("! Not restored"),
        _ => yellow("! Not deleted"),
    };
    let mut names = match &run.items[..] {
        [_, _, ..] if run.what == "delete" => format!("{} items from the Trash", run.items.len()),
        [first, second, _, ..] => format!("{first}, {second}, {} more", run.items.len() - 2),
        names => names.join(", "),
    };
    if let Some(error) = &run.error {
        names += &format!(" · {error}");
    }
    let line = vec![
        dim(when).left(15),
        what.left(20),
        bold(size(run.bytes)).right(8),
    ];
    screen.beside(line, 13, plain(format!("  {names}")))
}

/// `Aug` for `2026-08`.
fn month(date: &str) -> &'static str {
    let number: usize = date[5..7].parse().unwrap_or(1);
    &MONTHS[number * 3 - 3..number * 3]
}
