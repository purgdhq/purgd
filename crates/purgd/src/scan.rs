use std::iter;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use purgd_core::catalog::Verdict;
use purgd_core::engine::{Engine, Failure, Found, Group, Progress, Report, Sum};
use serde_json::json;

use crate::Outcome;
use crate::hidden;
use crate::screen::{
    Line, Screen, Span, alarm, bar, bold, dim, green, label, look_first, next, plain, yellow,
};
use crate::steps::{Step, Steps, keep, progress};
use crate::text::{count, size};

/// Items below this are only counted.
pub const SMALL: u64 = 1_000_000;

#[derive(Clone, Copy, Default)]
struct State {
    programs: Option<usize>,
    bytes: u64,
    files: u64,
    /// The bytes and the seconds it took.
    scanned: Option<(u64, f64)>,
    /// How many items were found.
    explained: Option<usize>,
}

pub fn scan_in_steps<'e>(
    engine: &'e Engine,
    screen: &mut Screen,
) -> Result<(Found<'e>, Steps), Failure> {
    let (disk, used) = engine.used();
    let home = engine.home.path.display();
    let place = [
        format!("{home}, {disk}, {} used", size(used)),
        format!("{} used", size(used)),
    ];
    let state = Mutex::new(State::default());
    let progress = |progress| {
        let mut state = state.lock().unwrap();
        match progress {
            Progress::Programs(count) => state.programs = Some(count),
            Progress::Scanning { bytes, files } => {
                // Reports can overtake each other.
                state.bytes = bytes.max(state.bytes);
                state.files = files.max(state.files);
            }
            Progress::Explaining { bytes, seconds } => state.scanned = Some((bytes, seconds)),
        }
    };
    let mut steps = Steps::default();
    let now = || {
        let found = Step::done("Found your home folder", details(place.clone()));
        let others = scanning(*state.lock().unwrap(), used);
        iter::once(found).chain(others).collect()
    };
    let found = steps.run(engine, screen, &now, || {
        let found = engine.scan(&progress)?;
        state.lock().unwrap().explained = Some(found.explained());
        Ok(found)
    })?;
    end_if_stopped(engine)?;
    Ok((found, steps))
}

/// Fails if the user pressed Ctrl+C.
pub fn end_if_stopped(engine: &Engine) -> Result<(), Failure> {
    match engine.stop.load(Ordering::Relaxed) {
        true => Err(Failure::new("Stopped. Nothing was changed.", "")),
        false => Ok(()),
    }
}

fn details<const N: usize>(texts: [String; N]) -> Vec<Line> {
    texts.map(|text| vec![dim(text)]).into()
}

fn scanning(state: State, used: u64) -> Vec<Step> {
    let programs = match state.programs {
        Some(programs) => {
            let programs = details([count(programs, "program")]);
            Step::done("Checked running programs", programs)
        }
        None => Step::now("Checking running programs", Vec::new()),
    };
    let scan = match state.scanned {
        Some((bytes, seconds)) => {
            Step::done("Scanned", details([took(bytes, seconds), size(bytes)]))
        }
        None if state.programs.is_none() => Step::later("Scanning"),
        None => {
            // The rest can't be read, or isn't in files.
            let percent = (state.bytes * 100 / used.max(1)).min(99);
            let files = match state.files {
                files @ 1_000_000.. => format!("{:.1}M", files as f64 / 1e6),
                files => files.to_string(),
            };
            Step::now(
                "Scanning",
                progress(percent, state.bytes, used, Some(&files)),
            )
        }
    };
    let explain = match state.explained {
        Some(items) => Step::done("Explained what was found", details([count(items, "item")])),
        None if state.scanned.is_none() => Step::later("Explaining what was found"),
        None => Step::now("Explaining what was found", Vec::new()),
    };
    vec![programs, scan, explain]
}

fn took(bytes: u64, seconds: f64) -> String {
    format!("{} in {seconds:.1} s", size(bytes))
}

pub fn unchecked(report: &Report) -> Option<Line> {
    let names: Vec<_> = report.unchecked.iter().map(String::as_str).collect();
    let names = names.join(", ");
    let text = format!("Couldn't look inside {names}; Linux keeps them private.");
    (!names.is_empty()).then(|| vec![dim(format!("  {text}"))])
}

pub fn scan(engine: &Engine, screen: &mut Screen, all: bool) -> Outcome {
    let (found, _) = scan_in_steps(engine, screen)?;
    let has_steps = keep(screen);
    let report = found.report();
    if let Err(error) = found.save(&report) {
        let text = format!("This scan wasn't saved. {} {}", error.error, error.next);
        screen.warn_aside(&text);
    }
    if screen.options.json {
        screen.json(&json!(report));
        return Ok(true);
    }
    let sums = sums(&report, screen);
    if screen.options.quiet {
        sums.into_iter().for_each(|line| screen.print(line));
        return Ok(true);
    }
    if !has_steps {
        screen.print([]);
        let took = took(report.scanned_bytes, report.seconds);
        screen.done(format!("Scanned {took}"));
    }
    let mut parts = vec![vec![vec![label("Your home folder")]], sums];
    if !screen.is_fancy {
        // As one block it is easier to read without the bold heading.
        let sums = parts.pop().unwrap_or_default();
        parts[0].extend(sums);
    }
    parts.extend(lists(&report, all, screen));
    parts.extend(notes(&report, screen));
    screen.show(&parts);

    if engine.rules_error().is_some() {
        let title = alarm("Your rules have a mistake, so purgd can't clean.");
        screen.advise(title, "purgd rules check");
    } else if report.safe.items > 0 {
        let title = format!("Ready to free {}?", size(report.safe.bytes));
        screen.advise(next(title), "purgd clean");
    } else if report.review.items > 0 {
        advise_look(&report, screen);
    } else {
        screen.end(all_tidy());
    }
    Ok(true)
}

/// The items of each group, and what is hidden.
fn lists(report: &Report, all: bool, screen: &Screen) -> Vec<Vec<Line>> {
    let groups = [Group::Safe, Group::Review, Group::System];
    let [safe, review, system] = groups.map(|group| report.in_group(group));
    let title = match all {
        true => "Safe items",
        false => "Biggest safe items",
    };
    let has_command = |i: &&usize| {
        let entry = &report.items[**i].finding.entry;
        entry.tool_command.is_some()
    };
    let about = match system.iter().filter(has_command).count() {
        0 => "  purgd can't clean these itself.",
        commands if commands == system.len() => {
            "  purgd can't clean these itself. Run the command shown."
        }
        _ => "  purgd can't clean these itself. Some have a command to run.",
    };
    let list = |title, items| list(title, report, items, all, screen);
    let mut parts = vec![list(vec![dim(title)], &safe)];
    if all {
        parts.push(list(vec![dim("Needs a look")], &review));
    }
    parts.push(list(vec![label("System"), dim(about)], &system));
    parts.push(hidden::part(report, screen));
    parts
}

/// What purgd couldn't look at.
fn notes(report: &Report, screen: &Screen) -> Vec<Vec<Line>> {
    let mut parts = Vec::new();
    if !report.not_compared.is_empty() {
        let downloads = count(report.not_compared.len(), "download");
        let text = format!("  Couldn't check {downloads} for copies. To list them: --json");
        parts.push(vec![vec![dim(text)]]);
    }
    if screen.options.verbose {
        let folders = count(report.unreadable, "folder");
        let text = format!("  Couldn't read {folders}, so some sizes are too low.");
        let unread = (report.unreadable > 0).then(|| vec![dim(text)]);
        parts.push(unchecked(report).into_iter().chain(unread).collect());
    }
    parts
}

/// If only items that need a look are left.
pub fn advise_look(report: &Report, screen: &mut Screen) {
    let Sum { bytes, items } = report.review;
    let need = if items == 1 { "needs" } else { "need" };
    let title = format!(
        "{}, {}, {need} a look first.",
        count(items, "item"),
        size(bytes)
    );
    screen.advise(look_first(title), "purgd explain <item>");
}

pub fn all_tidy() -> Line {
    vec![green("✓  "), bold("All tidy.")]
}

fn sums(report: &Report, screen: &Screen) -> Vec<Line> {
    let has_bars = screen.is_wide() && screen.is_fancy;
    let most = report.safe.bytes.max(report.review.bytes);
    let row = |name: Span, sum: Sum| {
        let (style, items) = (name.0, count(sum.items, "item"));
        let start = [plain("  "), name.left(14), bold(size(sum.bytes)).right(10)];
        let mut line: Line = start.into_iter().chain([dim(items).right(11)]).collect();
        if has_bars {
            let [full, _] = bar(sum.bytes, most, 8);
            line.extend([plain("    "), Span(style, full.1)]);
        }
        line
    };
    let amount = |bytes| dim(size(bytes)).right(10);
    let mut kept = vec![dim("  Kept").left(16), amount(report.kept_bytes)];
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
        let text = format!("  {trash} is in the Trash. To free it: purgd trash");
        lines.push(vec![dim(text)]);
    }
    lines
}

/// All but the small ones, or three.
pub fn listed(sizes: impl Iterator<Item = u64>, all: bool) -> usize {
    match all {
        true => sizes.take_while(|size| *size >= SMALL).count(),
        false => sizes.take(3).count(),
    }
}

fn list(title: Line, report: &Report, items: &[usize], all: bool, screen: &Screen) -> Vec<Line> {
    if items.is_empty() {
        return Vec::new();
    }
    let findings: Vec<_> = items.iter().map(|i| report.items[*i].finding).collect();
    let shown = listed(findings.iter().map(|finding| finding.freed), all);
    let (shown, left) = findings.split_at(shown);
    let mut lines = vec![title];
    for finding in shown {
        let entry = &finding.entry;
        let place = entry.tool_command.clone();
        let place = place.unwrap_or_else(|| screen.short(&finding.path));
        let size = plain(size(finding.freed)).right(8);
        let mut name = entry.name.clone();
        // The others that need a look have their own list.
        if entry.tool_command.is_some() && finding.verdict == Verdict::Review {
            name += ", needs a look";
        }
        let line = vec![size, plain("  "), plain(name).tab(screen.name(10))];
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Demo, Output, without_codes};

    /// What stays beside a name is whole, and starts in the same place for every number.
    #[test]
    fn narrow_windows_leave_out_details() {
        let demo = Demo::new();
        let show = |state: State, columns| {
            let output = Output::default();
            let mut screen = Screen::new(Box::new(output.clone()), columns, true);
            let steps = || scanning(state, 45_100_000_000);
            let mut list = Steps::default();
            list.run(&demo.engine, &mut screen, &steps, || Ok(()))
                .unwrap();
            let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
            let line = text.lines().rfind(|line| line.contains("Scann"));
            line.unwrap()
                .trim_end()
                .chars()
                .skip(30)
                .collect::<String>()
        };
        let mut state = State {
            programs: Some(212),
            bytes: 19_200_000_000,
            files: 1_234_567,
            ..State::default()
        };
        let bar = |full, empty| "━".repeat(full) + &"─".repeat(empty);
        let sizes = "42%  19.2 GB of 45.1 GB";
        assert_eq!(show(state, 40), "42%");
        assert_eq!(show(state, 60), sizes);
        let all = format!("{sizes},   1.2M files");
        assert_eq!(show(state, 80), format!("{}  {all}", bar(4, 6)));
        assert_eq!(show(state, 120), format!("{}  {all}", bar(11, 15)));
        (state.bytes, state.files) = (800_000_000, 999_999);
        assert_eq!(show(state, 40), " 1%");
        assert_eq!(show(state, 60), " 1%   800 MB of 45.1 GB");
        state.scanned = Some((45_100_000_000, 12.34));
        assert_eq!(show(state, 40), "45.1 GB");
        assert_eq!(show(state, 60), "45.1 GB in 12.3 s");
    }
}
