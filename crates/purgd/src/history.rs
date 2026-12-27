//! `purgd history`: what was cleaned, and when.

use purgd_core::engine::{Engine, History, Run};
use serde_json::json;

use crate::Outcome;
use crate::screen::{Line, Screen, Span, bold, dim, green, label, next, plain, size, yellow};

const BARS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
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
    let runs = &history.runs;
    let note = "Space counts as freed only when it leaves the Trash. Kept on this computer only.";
    let note = vec![dim(note)];
    if runs.is_empty() {
        screen.show(&[vec![head]]);
        screen.suggest_scan("Nothing was cleaned yet.");
        return Ok(true);
    }
    let all = screen.options.verbose;
    let limit = if all { usize::MAX } else { 20 };
    let mut titles = columns(dim("When"), dim("What"), dim("Size"));
    titles.push(dim("  Items"));
    let mut rows = vec![titles];
    let shown = runs.iter().take(limit);
    rows.extend(shown.flat_map(|run| row(run, &history, screen)));
    if runs.len() > limit {
        let more = runs.len() - limit;
        rows.push(vec![dim(format!(
            "  {more} older. To see them all: purgd history -v"
        ))]);
    }
    screen.show(&[vec![head], chart(&history), rows, vec![note]]);
    let text = "Restore what is still in the Trash.";
    screen.advise(next("Want something back?"), "purgd trash", text);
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
            dim(BARS[level].repeat(3) + " ")
        });
        let mut bars: Line = [plain("  ")].into_iter().chain(bars).collect();
        if let Some(now) = bars.last_mut() {
            *now = green(&*now.1);
        }
        bars
    };
    let first = month(&history.months[0].0);
    let text = dim(format!("  per month, {first} to now"));
    vec![line(8), [line(0), vec![text]].concat()]
}

fn columns(when: Span, what: Span, size: Span) -> Line {
    vec![plain("  "), when.left(15), what.left(20), size.right(8)]
}

pub fn row(run: &Run, history: &History, screen: &Screen) -> Vec<Line> {
    let (year, day, time) = (&run.when[..4], &run.when[8..10], &run.when[11..16]);
    let when = match history.now.starts_with(&run.when[..10]) {
        true => format!("today {time}"),
        false if history.now.starts_with(year) => format!("{} {day}", month(&run.when)),
        false => format!("{} {day} {year}", month(&run.when)),
    };
    let what = match (&*run.what, &run.error) {
        _ if !run.is_known => yellow("! Not known"),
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
        // What to do next only helped at the time.
        let reason = error
            .split(". ")
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        let (first, rest) = reason.split_at(reason.chars().next().map_or(0, char::len_utf8));
        names += &format!(", {}{rest}", first.to_lowercase());
    }
    let bytes = if run.is_known {
        size(run.bytes)
    } else {
        String::new()
    };
    let line = columns(dim(when), what, bold(bytes));
    screen.beside(line, 15, plain(format!("  {names}")))
}

/// `Aug` for `2026-08`.
fn month(date: &str) -> &'static str {
    let number: usize = date[5..7].parse().unwrap_or(1);
    &MONTHS[number * 3 - 3..number * 3]
}
