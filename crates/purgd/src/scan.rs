mod get;

pub use purgd_core::engine::SMALL;
use purgd_core::engine::{Engine, Found, Group, Report, quote};
use serde_json::json;

use crate::Outcome;
use crate::duplicates;
use crate::list::{End, List, end, stay};
use crate::rounds::Rounds;
use crate::screen::{
    Line, Screen, bold, dim, green, look_first, next, plain, width_of_line, yellow,
};
use crate::text::{count, names, size};
use get::took;
pub use get::{end_if_stopped, find_one, in_progress, last_scan, progress, scan_now};

/// `folder` is the text that the user gave.
pub fn scan(engine: &Engine, screen: &mut Screen, folder: Option<&str>) -> Outcome {
    let mut rounds = Rounds::default();
    let result = look(engine, screen, folder, &mut rounds);
    rounds.end(result, screen)
}

fn look(
    engine: &Engine,
    screen: &mut Screen,
    folder: Option<&str>,
    rounds: &mut Rounds,
) -> Outcome {
    let folder = match folder {
        // A name alone is a folder too.
        Some(text) => Some(engine.path_of(text)?.unwrap_or_else(|| text.into())),
        None => None,
    };
    loop {
        let mut found = scan_now(engine, screen, folder.as_deref())?;
        let report = found.report();
        if screen.options.json {
            screen.json(&json!(report));
            return Ok(true);
        }
        if screen.options.quiet {
            let trash = in_trash(&report);
            let trash = trash.map(|text| [vec![plain(BESIDE)], text].concat());
            screen.print_all(sums(&report, screen).into_iter().chain(trash).collect());
            return Ok(true);
        }
        let mut has_rows = false;
        if screen.can_ask {
            drop(report);
            let left = stay(&mut found, rounds, false, &list_of, engine, screen)?;
            has_rows = left.is_some();
            match left {
                Some(End::ScanAgain) => continue,
                Some(End::Cleaned(is_whole)) => return Ok(is_whole),
                _ if !rounds.is_empty() => {
                    let none_left = (!has_rows).then(|| all_tidy(&found, &found.report()));
                    return end(rounds, none_left, 0, screen);
                }
                _ => {}
            }
        }
        // What stays when nothing was done.
        let report = found.report();
        let mut head = head(&found, &report, screen);
        if let Some(trash) = in_trash(&report) {
            head.splice(1..2, beside_scan(head[1].clone(), &trash, screen));
        }
        if screen.is_stopped {
            head.truncate(2);
            screen.print_all(head);
            return Ok(true);
        }
        screen.print_all(head);
        if !has_rows {
            let list = list_of(&found, &report, true, screen);
            print_all(&list, &report, screen);
        }
        advise(&found, &report, screen);
        return Ok(true);
    }
}

/// What was scanned, and what it adds up to.
fn head(found: &Found, report: &Report, screen: &Screen) -> Vec<Line> {
    let bytes = size(report.scanned_bytes);
    let what = match found.folder.as_os_str().is_empty() {
        true => bytes,
        false => format!("{}, {bytes}", screen.tidy(&found.folder)),
    };
    let mut head = vec![Vec::new(), took(&what, report.seconds)];
    let sums = sums(report, screen);
    if !sums.is_empty() {
        head.extend([vec![Vec::new()], sums].concat());
    }
    head
}

fn list_of<'v>(
    found: &'v Found<'v>,
    report: &'v Report<'v>,
    is_first: bool,
    screen: &Screen,
) -> List<'v> {
    let mut choice = report.choose(&[], true);
    if !is_first {
        choice.ticked.clear();
    }
    let mut rows = found.grouped(report, &choice.items);
    rows.extend(
        [found.in_use(report), found.duplicates(report)]
            .into_iter()
            .flatten(),
    );
    if !rows.is_empty() {
        rows.extend(found.kept_by_apps(report));
    }
    let is_folder = !found.folder.as_os_str().is_empty();
    let mut list = List::new(found, report, rows, &choice.ticked, is_folder);
    list.trash = in_trash(report);
    list.head = head(found, report, screen);
    list.stays = true;
    list
}

/// Every item, for scripts and where nobody can press keys.
fn print_all(list: &List, report: &Report, screen: &mut Screen) {
    let mut lines = Vec::new();
    if !list.is_empty() {
        lines.push(Vec::new());
        lines.extend(list.lines(screen));
    }
    if report.not_compared > 0 {
        let files = count(report.not_compared, "file");
        let text = format!("   Didn't compare {files}, so there can be more duplicates.");
        lines.extend([Vec::new(), vec![dim(text)]]);
    }
    if screen.options.verbose && report.unreadable > 0 {
        let folders = count(report.unreadable, "folder");
        let text = format!("   Couldn't read {folders}, so some sizes are too low.");
        lines.extend([Vec::new(), vec![dim(text)]]);
    }
    screen.print_all(lines);
}

/// "purgd clean", for what was found in this scan.
pub fn command(verb: &str, found: &Found, screen: &Screen) -> String {
    match found.folder.as_os_str().is_empty() {
        true => format!("purgd {verb}"),
        false => format!("purgd {verb} {}", quote(&screen.tidy(&found.folder))),
    }
}

/// Safety rule 4: programs that can have files open without purgd knowing.
pub fn unchecked(report: &Report) -> String {
    let programs: Vec<_> = report.unchecked.iter().cloned().collect();
    let who = match &programs[..] {
        [only] => format!("{only} has open."),
        all => {
            let names = names(all, all.len());
            format!("{} background programs have open: {names}.", all.len())
        }
    };
    format!("purgd can't see which files {who}")
}

/// The end of a scan.
fn advise(found: &Found, report: &Report, screen: &mut Screen) {
    if screen.options.verbose && !report.unchecked.is_empty() {
        let lines = screen.page(&[vec![vec![dim(unchecked(report))]]]);
        screen.print_all(lines);
    }
    let clean = command("clean", found, screen);
    if report.safe.items > 0 {
        screen.advise_free(next, report.safe.bytes, &clean);
    } else if report.review.items > 0 {
        screen.advise_free(look_first, report.review.bytes, &clean);
    } else if report.duplicates.items > 0 {
        duplicates::advise("You have", report.duplicates.bytes, screen);
    } else if report.in_use().is_empty() {
        screen.end(all_tidy(found, report));
    }
}

/// For when nothing is offered. In one folder purgd may not know any of the files.
pub fn all_tidy(found: &Found, report: &Report) -> Line {
    let is_everything = found.folder.as_os_str().is_empty();
    let has_own_files = !report.in_group(Group::Unknown).is_empty();
    let text = match (is_everything, has_own_files) {
        (true, _) => "All tidy.",
        // Those can be ticked in the list.
        (false, true) => "Nothing here that purgd can clean by itself.",
        (false, false) => "Nothing here that purgd can clean.",
    };
    vec![green("✓  "), bold(text)]
}

/// Only the groups with something in them, in one line if there is room.
fn sums(report: &Report, screen: &Screen) -> Vec<Line> {
    let groups = [
        (green("Safe"), report.safe),
        (yellow("Needs a look"), report.review),
        (plain("Unknown"), report.unknown),
    ];
    let mut lines: Vec<Line> = Vec::new();
    for (name, sum) in groups.into_iter().filter(|(_, sum)| sum.items > 0) {
        let group = vec![plain("   "), name, plain(" "), bold(size(sum.bytes))];
        let width = width_of_line(&group);
        let fits = |line: &Line| screen.is_piped() || width_of_line(line) + width < screen.width;
        match lines.last_mut().filter(|line| fits(line)) {
            Some(line) => line.extend(group),
            None => lines.push(group),
        }
    }
    lines
}

fn in_trash(report: &Report) -> Option<Line> {
    let trash = size(report.trash_bytes);
    let text = format!("{trash} is in the Trash: purgd trash");
    (report.trash_bytes >= SMALL).then(|| vec![dim(text)])
}

/// Between the line of a scan and what is beside it. As wide as what is below it is in.
const BESIDE: &str = "   ";

/// The line of a scan with the Trash, or both below each other if there is no room.
pub fn beside_scan(scan: Line, trash: &Line, screen: &Screen) -> Vec<Line> {
    let used = width_of_line(&scan);
    let beside = [vec![plain(BESIDE)], trash.clone()].concat();
    let fits = screen.is_piped()
        || !screen
            .first_that_fits(std::slice::from_ref(&beside), used)
            .is_empty();
    match fits {
        true => vec![[scan, beside].concat()],
        false => vec![scan, beside],
    }
}
