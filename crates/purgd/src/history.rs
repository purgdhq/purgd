use purgd_core::engine::{Engine, History, Run};
use purgd_core::store::What;
use serde_json::json;

use crate::Outcome;
use crate::screen::{Line, Screen, Span, bold, dim, green, label, plain, yellow};
use crate::text::{count, size};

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
    let note =
        "Space is freed when it leaves the Trash, or with an app. Kept on this computer only.";
    let note = vec![dim(note)];
    if runs.is_empty() {
        screen.show(&[vec![head]]);
        screen.end([plain("Nothing was cleaned yet.")]);
        return Ok(true);
    }
    let all = screen.options.verbose;
    let limit = if all { usize::MAX } else { 20 };
    let mut titles = columns(dim("When"), dim("What"), dim("Size"));
    if screen.is_piped() || screen.inner() > 52 {
        titles.push(dim("  Items"));
    }
    let mut rows = vec![titles];
    let shown = runs.iter().take(limit);
    rows.extend(shown.flat_map(|run| row(run, &history, screen)));
    if runs.len() > limit {
        let more = runs.len() - limit;
        rows.push(vec![dim(format!(
            "  {more} older entries. To see all: purgd history -v"
        ))]);
    }
    screen.show(&[vec![head], chart(&history, screen), rows, vec![note]]);
    Ok(true)
}

pub fn chart(history: &History, screen: &Screen) -> Vec<Line> {
    let room = screen.inner().saturating_sub(2);
    let text = |month: &str| format!("  per month, {month} to now");
    let beside = room.saturating_sub(text("Jan").len());
    let wide = (beside / history.months.len()).clamp(4, 8) - 1;
    // In the smallest windows only the newest.
    let left_out = history.months.len().saturating_sub(room / (wide + 1));
    let months = &history.months[left_out..];
    let most = months.iter().map(|(_, bytes)| *bytes).max();
    let line = |below: u64| {
        let bars = months.iter().map(|(_, bytes)| {
            // At least a thin line, so that an empty month is seen too.
            let level = (bytes * 24).div_ceil(most.unwrap_or(0).max(1)).max(1);
            let level = level.saturating_sub(below).min(8) as usize;
            dim(BARS[level].repeat(wide) + " ")
        });
        let mut bars: Line = [plain("  ")].into_iter().chain(bars).collect();
        if let Some(now) = bars.last_mut() {
            *now = green(&*now.1);
        }
        bars
    };
    let first = months.first().map_or("", |(date, _)| month(date));
    let text = match text(first) {
        text if beside >= months.len() * (wide + 1) => text,
        _ => format!("  {first} to now"),
    };
    let last = [line(0), vec![dim(text)]].concat();
    match most {
        // Nothing but thin lines.
        Some(0) => vec![last],
        _ => vec![line(16), line(8), last],
    }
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
    let what = match (run.what, &run.error) {
        _ if !run.is_known => yellow("!  Not known"),
        (What::Clean, None) => plain("Moved to Trash"),
        (What::Restore, None) => plain("Restored"),
        (What::Remove, None) => green("Removed for good"),
        (_, None) => green("Deleted for good"),
        (What::Clean, _) => yellow("!  Not moved"),
        (What::Restore, _) => yellow("!  Not restored"),
        (What::Remove, _) => yellow("!  Not removed"),
        _ => yellow("!  Not deleted"),
    };
    let mut names = match &run.items[..] {
        [_, _, ..] if run.what == What::Delete => {
            format!("{} items from the Trash", run.items.len())
        }
        [first, second, _, ..] => format!(
            "{first}, {second}, {}",
            count(run.items.len() - 2, "more item")
        ),
        names => names.join(", "),
    };
    if let Some(why) = &run.error {
        // What to do next only helped at the time.
        let reason = why.error.trim_end_matches('.');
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

fn month(date: &str) -> &'static str {
    let number: usize = date[5..7].parse().unwrap_or(1);
    &MONTHS[number * 3 - 3..number * 3]
}
