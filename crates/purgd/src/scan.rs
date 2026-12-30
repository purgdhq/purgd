mod get;

use purgd_core::engine::{Engine, Found, Group, Report, quote};
use serde_json::json;

use crate::Outcome;
use crate::list::{End, List};
use crate::screen::{
    FEW, Line, Screen, alarm, bold, dim, green, look_first, next, plain, width_of_line, yellow,
};
use crate::text::{count, names, size, width_of};
use get::took;
pub use get::{One, end_if_stopped, find_one, in_progress, last_scan, progress, scan_now};

/// Items below this are not worth a line of their own.
pub const SMALL: u64 = 1_000_000;

/// `folder` is the text that the user gave.
pub fn scan(engine: &Engine, screen: &mut Screen, folder: Option<&str>) -> Outcome {
    let folder = match folder {
        // A name alone is a folder too.
        Some(text) => Some(engine.path_of(text)?.unwrap_or_else(|| text.into())),
        None => None,
    };
    loop {
        let found = scan_now(engine, screen, folder.as_deref())?;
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
        let bytes = size(report.scanned_bytes);
        let what = match folder {
            Some(_) => format!("{}, {bytes}", screen.tidy(&found.folder)),
            None => bytes,
        };
        let mut head = vec![Vec::new(), took(&what, report.seconds)];
        let sums = sums(&report, screen);
        if !sums.is_empty() {
            head.extend([vec![Vec::new()], sums].concat());
        }
        let choice = report.choose(&[], true);
        let (items, ticked) = (&choice.items, &choice.ticked);
        let mut list = List::new(&found, &report, items, ticked, folder.is_some());
        let trash = in_trash(&report);
        list = list
            .below(head.clone())
            .with_trash(trash.clone())
            .with_rest();
        if let Some(trash) = trash {
            head.splice(1..2, beside_scan(head[1].clone(), &trash, screen));
        }
        let can_pick = screen.can_ask && engine.rules_error().is_none() && !items.is_empty();
        if !can_pick {
            screen.print_all(head);
            print_all(&list, &found, &report, screen);
            advise(engine, &found, &report, screen);
            return Ok(true);
        }
        match list.open(false, engine, screen)? {
            End::ScanAgain => {}
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left if screen.is_stopped => {
                head.truncate(2);
                screen.print_all(head);
                return Ok(true);
            }
            End::Left => {
                screen.print_all(head);
                advise(engine, &found, &report, screen);
                return Ok(true);
            }
        }
    }
}

/// Every item, for scripts and where nobody can press keys.
fn print_all(list: &List, found: &Found, report: &Report, screen: &mut Screen) {
    let mut lines = Vec::new();
    if !report.choose(&[], true).items.is_empty() {
        lines.push(Vec::new());
        lines.extend(list.lines(screen));
    }
    if let Some(note) = in_use_note(found, report, screen) {
        lines.extend([Vec::new(), note]);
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

/// Names what would be in the list if no program used it, or says how much it is.
pub fn in_use_note(found: &Found, report: &Report, screen: &Screen) -> Option<Line> {
    let items = report.in_use();
    let named = items.iter().map(|item| report.items[*item].finding);
    let mut all: Vec<_> = named.clone().map(|f| f.entry.name.clone()).collect();
    let (stay, they_are) = match all.len() {
        0 => return None,
        1 => ("stays", "it is"),
        _ => ("stay", "they are"),
    };
    let who = names(&all, all.len(), " and ");
    let text = format!("   {who} {stay}, because {they_are} in use.");
    // Two with the same name would not say which.
    all.sort_unstable();
    all.dedup();
    let is_clear = items.len() <= FEW && all.len() == items.len();
    if is_clear && (screen.is_piped() || width_of(&text) < screen.width) {
        return Some(vec![dim(text)]);
    }
    let freed: Vec<_> = items.iter().copied().zip(named.map(|f| f.freed)).collect();
    let (number, bytes) = (count(items.len(), "item"), size(found.bytes(&freed)));
    let text = format!("   {number}, {bytes}, {stay} because {they_are} in use.");
    Some(vec![dim(text + "  See which: purgd explain")])
}

/// Cleans what was found in this scan.
pub fn command(found: &Found, screen: &Screen) -> String {
    match found.folder.as_os_str().is_empty() {
        true => "purgd clean".to_owned(),
        false => format!("purgd clean {}", quote(&screen.tidy(&found.folder))),
    }
}

/// The end of a scan.
fn advise(engine: &Engine, found: &Found, report: &Report, screen: &mut Screen) {
    let clean = command(found, screen);
    if engine.rules_error().is_some() {
        let title = alarm("Your rules have a mistake, so purgd can't clean.");
        screen.advise(title, "purgd rules check");
    } else if report.safe.items > 0 {
        screen.advise_free(next, report.safe.bytes, &clean);
    } else if report.review.items > 0 {
        screen.advise_free(look_first, report.review.bytes, &clean);
    } else {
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
