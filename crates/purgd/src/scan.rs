//! `purgd scan`: what takes space, grouped by how safe it is.

use std::cmp::Reverse;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use purgd_core::engine::{Engine, Failure, Found, Group, Progress, Report, Sum};
use serde_json::json;

use crate::Outcome;
use crate::screen::{
    Line, Screen, Span, alarm, bar, bold, count, dim, green, label, look_first, next, plain,
    shorten, size, width_of, yellow,
};

/// Items below this are only counted.
const SMALL: u64 = 1_000_000;

/// How far the scan is.
#[derive(Clone, Copy, Default)]
struct State {
    programs: Option<usize>,
    bytes: u64,
    files: u64,
    is_explaining: bool,
}

/// Scans with moving signs. Everything but `history` and the Trash starts with this.
pub fn look<'e>(engine: &'e Engine, screen: &mut Screen, save: bool) -> Result<Found<'e>, Failure> {
    let (disk, used) = engine.used();
    let home = &engine.home.path;
    let state = Mutex::new(State::default());
    let picture = |spinner: &str| {
        let state = *state.lock().unwrap();
        let place = format!("{}, {disk}, {} used", home.display(), size(used));
        steps(state, spinner, &place, used)
    };
    let progress = |progress| {
        let mut state = state.lock().unwrap();
        match progress {
            Progress::Programs(count) => state.programs = Some(count),
            Progress::Scanning { bytes, files } => {
                // Reports can overtake each other.
                state.bytes = bytes.max(state.bytes);
                state.files = files.max(state.files);
            }
            Progress::Explaining => state.is_explaining = true,
        }
    };
    let (found, saved) = screen.during(&engine.stop, &picture, || {
        let found = engine.scan(&progress)?;
        let saved = if save { found.save() } else { Ok(()) };
        Ok::<_, Failure>((found, saved))
    })?;
    go_on(engine)?;
    if let Err(error) = saved {
        eprintln!("! This scan wasn't saved. {} {}", error.error, error.next);
    }
    Ok(found)
}

/// Fails if the user pressed Ctrl+C.
pub fn go_on(engine: &Engine) -> Result<(), Failure> {
    match engine.stop.load(Ordering::Relaxed) {
        true => Err(Failure::new("Stopped. Nothing was changed.", "")),
        false => Ok(()),
    }
}

/// The steps while scanning, each with its sign.
fn steps(state: State, spinner: &str, place: &str, used: u64) -> Vec<Line> {
    let step = |sign: Span, name: &str, rest: Line| {
        let start = [sign.left(3), plain(name).left(28)];
        start.into_iter().chain(rest).collect::<Line>()
    };
    let later = |name: &str| vec![dim("·  "), dim(name)];
    let mut lines = vec![step(green("✓"), "Found your home folder", vec![dim(place)])];
    let Some(programs) = state.programs else {
        lines.push(step(green(spinner), "Checking running programs", vec![]));
        lines.extend([later("Scanning"), later("Explaining what was found")]);
        return lines;
    };
    let programs = vec![dim(count(programs, "program"))];
    lines.push(step(green("✓"), "Checked running programs", programs));
    if state.is_explaining {
        let scanned = vec![dim(size(state.bytes))];
        lines.push(step(green("✓"), "Scanned", scanned));
        lines.push(step(green(spinner), "Explaining what was found", vec![]));
        return lines;
    }
    // The rest can't be read, or isn't in files.
    let percent = (state.bytes * 100 / used.max(1)).min(99);
    let mut rest = bar(percent, 100, 26).to_vec();
    let files = match state.files {
        files @ 1_000_000.. => format!("{:.1}M", files as f64 / 1e6),
        files => files.to_string(),
    };
    rest.push(plain(format!("  {percent}%")));
    let done = size(state.bytes);
    rest.push(dim(format!("  {done} of {}, {files} files", size(used))));
    lines.push(step(green(spinner), "Scanning", rest));
    lines.push(later("Explaining what was found"));
    lines
}

/// `230 GB in 4.0 s`
pub fn took(report: &Report) -> String {
    format!("{} in {:.1} s", size(report.scanned_bytes), report.seconds)
}

/// The items of a group that take space, largest first.
pub fn of(report: &Report, group: Group) -> Vec<usize> {
    let items = report.items.iter().enumerate();
    let items = items.filter(|(_, item)| item.group == group && item.finding.freed > 0);
    let mut items: Vec<_> = items.map(|(i, _)| i).collect();
    items.sort_by_key(|i| Reverse(report.items[*i].finding.freed));
    items
}

/// Programs that purgd couldn't check.
pub fn unchecked(report: &Report) -> Option<Line> {
    let names: Vec<_> = report.unchecked.iter().map(String::as_str).collect();
    let text = format!(
        "Couldn't look inside {}; Linux keeps them private.",
        names.join(", ")
    );
    (!names.is_empty()).then(|| vec![dim("·  "), dim(text)])
}

pub fn scan(engine: &Engine, screen: &mut Screen, all: bool) -> Outcome {
    let found = look(engine, screen, true)?;
    let report = found.report();
    if screen.options.json {
        screen.json(&json!(report));
        return Ok(true);
    }
    let sums = sums(&report, screen);
    if screen.options.quiet {
        sums.into_iter().for_each(|line| screen.print(line));
        return Ok(true);
    }
    let groups = [Group::Safe, Group::Review, Group::System];
    let [safe, review, system] = groups.map(|group| of(&report, group));
    screen.done(format!("Scanned {}", took(&report)));
    let title = if all {
        "Safe items"
    } else {
        "Biggest safe items"
    };
    let mut parts = vec![vec![vec![label("Your home folder")]], sums];
    if !screen.is_fancy {
        // As one block it is easier to read without the bold heading.
        let sums = parts.pop().unwrap_or_default();
        parts[0].extend(sums);
    }
    let list = |title, items| list(title, &report, items, all, screen);
    parts.push(list(vec![dim(title)], &safe));
    if all {
        parts.push(list(vec![dim("Needs a look")], &review));
    }
    let about = "  These need administrator rights. Run the command shown to clean one.";
    parts.push(list(vec![label("System"), dim(about)], &system));
    if screen.options.verbose {
        let folders = count(report.unreadable, "folder");
        let text = format!("·  Couldn't read {folders}, so some sizes are too low.");
        let unread = (report.unreadable > 0).then(|| vec![dim(text)]);
        parts.push(unchecked(&report).into_iter().chain(unread).collect());
    }
    screen.show(&parts);

    if engine.rules_error().is_some() {
        let text = "Nothing can be cleaned until it's fixed.";
        screen.advise(
            alarm("Your rules file has a mistake."),
            "purgd rules check",
            text,
        );
    } else if !safe.is_empty() {
        let title = format!("Ready to free {}?", size(report.safe.bytes));
        let text = "See the plan first. Nothing moves until you say yes.";
        screen.advise(next(title), "purgd clean", text);
    } else if !review.is_empty() {
        let title = format!("{} needs a look first.", size(report.review.bytes));
        screen.advise(
            look_first(title),
            "purgd explain <item>",
            "See what it is, then decide.",
        );
    } else {
        all_tidy(screen);
    }
    Ok(true)
}

pub fn all_tidy(screen: &mut Screen) {
    screen.advise(next("All tidy."), "purgd scan", "Check again any time.");
}

/// One line for each group, and one for the Trash.
fn sums(report: &Report, screen: &Screen) -> Vec<Line> {
    let has_bars = screen.is_wide() && screen.is_fancy;
    let most = report.safe.bytes.max(report.review.bytes);
    let row = |name: Span, sum: Sum| {
        let (style, items) = (name.0, count(sum.items, "item"));
        let start = [name.left(14), bold(size(sum.bytes)).right(10)];
        let mut line: Line = start.into_iter().chain([dim(items).right(11)]).collect();
        if has_bars {
            let [full, _] = bar(sum.bytes, most, 8);
            line.extend([plain("    "), Span(style, full.1)]);
        }
        line
    };
    let amount = |bytes| dim(size(bytes)).right(10);
    let mut kept = vec![dim("Kept").left(14), amount(report.kept_bytes)];
    if has_bars {
        kept.push(dim(" ".repeat(15) + "your files, apps, private folders"));
    }
    let mut lines = vec![
        row(green("Safe to clean"), report.safe),
        row(yellow("Needs a look"), report.review),
        kept,
    ];
    if report.trash_bytes >= SMALL {
        let trash = size(report.trash_bytes);
        let text = format!("{trash} is in the Trash. To free it: purgd trash");
        lines.push(vec![dim(text)]);
    }
    lines
}

/// How many to list of these, largest first: all but the small ones, or three.
pub fn listed(sizes: impl Iterator<Item = u64>, all: bool) -> usize {
    match all {
        true => sizes.take_while(|size| *size >= SMALL).count(),
        false => sizes.take(3).count(),
    }
}

/// Items with their size, name, and where they are or what cleans them.
fn list(title: Line, report: &Report, items: &[usize], all: bool, screen: &Screen) -> Vec<Line> {
    if items.is_empty() {
        return Vec::new();
    }
    let findings: Vec<_> = items.iter().map(|i| report.items[*i].finding).collect();
    let shown = listed(findings.iter().map(|finding| finding.freed), all);
    let (shown, left) = findings.split_at(shown);
    let names = shown.iter().map(|finding| width_of(&finding.entry.name));
    let longest = names.max().unwrap_or(0).min(36) + 3;
    let mut lines = vec![title];
    for finding in shown {
        let entry = &finding.entry;
        let place = entry.tool_command.clone();
        let place = place.unwrap_or_else(|| match screen.tidy(&finding.path) {
            // As short as in the plan. Without a window, paths are more useful whole.
            path if screen.is_fancy && screen.is_wide() => shorten(&path, screen.inner() - 49),
            path => path,
        });
        let size = plain(size(finding.freed)).right(8);
        let line = vec![size, plain("  "), plain(&entry.name).left(longest)];
        lines.extend(screen.beside(line, 10, dim(place)));
    }
    let more = match all {
        true => {
            let bytes = left.iter().map(|finding| finding.freed).sum();
            format!(
                "{}, {} in total",
                count(left.len(), "small item"),
                size(bytes)
            )
        }
        false => format!("{} more. To see them all: purgd scan --all", left.len()),
    };
    if !left.is_empty() {
        lines.push(vec![plain(" ".repeat(10)), dim(more)]);
    }
    lines
}
