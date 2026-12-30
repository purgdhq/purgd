use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use purgd_core::engine::{Engine, Failure, Found, Group, Progress, Report, quote};
use serde_json::json;

use crate::Outcome;
use crate::explain::system;
use crate::list::{End, List};
use crate::screen::{
    FEW, Line, Screen, Span, alarm, bar, bold, dim, green, look_first, next, plain, yellow,
};
use crate::text::{count, names, shorten, size, width_of};

/// Items below this are not worth a line of their own.
pub const SMALL: u64 = 1_000_000;

#[derive(Clone, Copy, Default)]
struct State {
    bytes: u64,
    files: u64,
    /// The bytes and the seconds it took.
    scanned: Option<(u64, f64)>,
    is_done: bool,
}

/// Looks at everything, or at one folder, and keeps where the items are for the next time.
pub fn scan_now<'e>(
    engine: &'e Engine,
    screen: &mut Screen,
    folder: Option<&Path>,
) -> Result<Found<'e>, Failure> {
    let state = Mutex::new(State::default());
    let progress = |progress| {
        let mut state = state.lock().unwrap();
        match progress {
            Progress::Scanning { bytes, files } => {
                // Reports can overtake each other.
                state.bytes = bytes.max(state.bytes);
                state.files = files.max(state.files);
            }
            Progress::Explaining { bytes, seconds } => state.scanned = Some((bytes, seconds)),
        }
    };
    let used = folder.is_none().then(|| engine.used().1);
    let picture = |sign, screen: &Screen| scanning(*state.lock().unwrap(), used, sign, screen);
    let found = screen.during(&engine.stop, &picture, || {
        let found = match folder {
            Some(folder) => engine.scan_folder(folder, &progress),
            None => engine.scan(&progress),
        }?;
        state.lock().unwrap().is_done = true;
        Ok::<_, Failure>(found)
    })?;
    end_if_stopped(engine)?;
    if let Err(error) = found.save(&found.report()) {
        let text = format!("This scan wasn't saved. {} {}", error.error, error.next);
        screen.warn_aside(&text);
    }
    Ok(found)
}

/// Looks again at the places from the last scan. Scans if there is none that covers this, or if the
/// user wants a new one.
pub fn last_scan<'e>(
    engine: &'e Engine,
    screen: &mut Screen,
    folder: Option<&Path>,
    is_new: bool,
) -> Result<Found<'e>, Failure> {
    if !is_new {
        // Without its own database purgd can still scan.
        let saved = screen.working(&engine.stop, "Checking your last scan", || {
            Ok::<_, Failure>(engine.saved(folder).ok().flatten())
        })?;
        end_if_stopped(engine)?;
        if let Some(found) = saved {
            return Ok(found);
        }
    }
    scan_now(engine, screen, folder)
}

pub struct One<'e> {
    pub found: Found<'e>,
    pub item: usize,
    /// If not, its place was known.
    pub is_scanned: bool,
}

/// The item that a text means, with as little work as possible: only its place if that is known,
/// or the last scan, or a new one.
pub fn find_one<'e>(
    engine: &'e Engine,
    screen: &mut Screen,
    text: &str,
) -> Result<One<'e>, Failure> {
    let home = screen.home.clone();
    let checking = format!("Checking {}", shorten(text, 40));
    let known = screen.working(&engine.stop, &checking, || engine.known(text))?;
    end_if_stopped(engine)?;
    if let Some(found) = known {
        let item = found.report().find(text, &home)?;
        let is_scanned = false;
        return Ok(One {
            found,
            item,
            is_scanned,
        });
    }
    let found = last_scan(engine, screen, None, false)?;
    let item = found.report().look_up(text, &home)?;
    let is_scanned = true;
    if let Some(item) = item {
        return Ok(One {
            found,
            item,
            is_scanned,
        });
    }
    // It can be new since then, or something that has to stay, which isn't saved.
    let found = match found.saved {
        Some(_) => scan_now(engine, screen, None)?,
        None => found,
    };
    let item = found.report().find(text, &home)?;
    Ok(One {
        found,
        item,
        is_scanned,
    })
}

/// Fails if the user pressed Ctrl+C.
pub fn end_if_stopped(engine: &Engine) -> Result<(), Failure> {
    match engine.stop.load(Ordering::Relaxed) {
        true => Err(Failure::new("Stopped. Nothing was changed.", "")),
        false => Ok(()),
    }
}

/// One line. Without `used`, nobody knows how much is still to come.
fn scanning(state: State, used: Option<u64>, sign: Span, screen: &Screen) -> Vec<Line> {
    if let (Some((bytes, seconds)), true) = (state.scanned, state.is_done) {
        return vec![Vec::new(), took(&size(bytes), seconds)];
    }
    if state.scanned.is_some() {
        return in_progress(sign, "Explaining what was found", &[], screen);
    }
    let details = match used {
        Some(used) => {
            // The rest can't be read, or isn't in files.
            let percent = (state.bytes * 100 / used.max(1)).min(99);
            progress(percent, state.bytes, used)
        }
        None => {
            let (bytes, files) = (size(state.bytes), count(state.files as usize, "file"));
            vec![vec![dim(format!("{bytes:>7}, {files}"))], vec![dim(bytes)]]
        }
    };
    in_progress(sign, "Scanning", &details, screen)
}

fn took(what: &str, seconds: f64) -> Line {
    let time = match seconds {
        ..0.1 => format!("{:.0} ms", seconds * 1000.0),
        _ => format!("{seconds:.1} s"),
    };
    vec![green("✓  "), plain(format!("Scanned {what} in {time}"))]
}

/// With the first of the `details` that fits.
pub fn in_progress(sign: Span, name: &str, details: &[Line], screen: &Screen) -> Vec<Line> {
    let start = vec![sign, plain(format!("  {name}  "))];
    let used = start.iter().map(Span::width).sum();
    let line = [start, screen.first_that_fits(details, used)].concat();
    let stop = vec![dim("   Ctrl+C stops it.")];
    vec![Vec::new(), line, Vec::new(), stop]
}

/// The same with less and less in it. Numbers keep their width, so that what is beside them stays
/// in its place.
pub fn progress(percent: u64, bytes: u64, all: u64) -> Vec<Line> {
    let percent_text = plain(format!("{percent:>2}%"));
    let sizes = dim(format!("  {:>7} of {}", size(bytes), size(all)));
    let with_bar = |cells| {
        let rest = [plain("  "), percent_text.clone(), sizes.clone()];
        [&bar(percent, 100, cells)[..], &rest].concat()
    };
    vec![
        with_bar(28),
        with_bar(10),
        vec![percent_text.clone(), sizes.clone()],
        vec![percent_text.clone()],
    ]
}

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
            screen.print_all(sums(&report).into_iter().chain(trash).collect());
            return Ok(true);
        }
        let bytes = size(report.scanned_bytes);
        let what = match folder {
            Some(_) => format!("{}, {bytes}", screen.tidy(&found.folder)),
            None => bytes,
        };
        let mut head = vec![Vec::new(), took(&what, report.seconds)];
        let sums = sums(&report);
        if !sums.is_empty() {
            head.extend([vec![Vec::new()], sums].concat());
        }
        let choice = report.choose(&[], true);
        let (items, ticked) = (&choice.items, &choice.ticked);
        let mut list = List::new(&found, &report, items, ticked, folder.is_some());
        let trash = in_trash(&report);
        list = list.below(head.clone()).with_trash(trash.clone());
        list = list.with_rest().sorted(engine.order());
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
    lines.extend(screen.page(&[system(report, screen)]));
    if let Some(note) = in_use_note(found, report, screen) {
        lines.extend([Vec::new(), note]);
    }
    if !report.not_compared.is_empty() {
        let downloads = count(report.not_compared.len(), "download");
        let text = format!("   Couldn't check {downloads} for copies. To list them: --json");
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
    let text = match all.len() {
        0 => return None,
        1 => format!("   {} stays, because it is in use.", all[0]),
        many => format!(
            "   {} stay, because they are in use.",
            names(&all, many, " and ")
        ),
    };
    // Two with the same name would not say which.
    all.sort_unstable();
    all.dedup();
    let is_clear = items.len() <= FEW && all.len() == items.len();
    if is_clear && (screen.is_piped() || width_of(&text) < screen.width) {
        return Some(vec![dim(text)]);
    }
    let freed: Vec<_> = items.iter().copied().zip(named.map(|f| f.freed)).collect();
    let (number, bytes) = (count(items.len(), "item"), size(found.bytes(&freed)));
    let (stay, they_are) = match items.len() {
        1 => ("stays", "it is"),
        _ => ("stay", "they are"),
    };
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

/// Only the groups with something in them.
fn sums(report: &Report) -> Vec<Line> {
    let groups = [
        (green("Safe to clean"), report.safe),
        (yellow("Needs a look"), report.review),
    ];
    let groups = groups.into_iter().filter(|(_, sum)| sum.items > 0);
    let lines = groups.map(|(name, sum)| {
        let (bytes, items) = (bold(size(sum.bytes)), dim(count(sum.items, "item")));
        vec![plain("   "), name.left(16), bytes.right(8), items.right(11)]
    });
    let mut lines: Vec<_> = lines.collect();
    if report.unknown.items > 0 {
        let bytes = bold(size(report.unknown.bytes)).right(8);
        let decide = dim("   you decide");
        lines.push(vec![plain("   "), plain("Unknown").left(16), bytes, decide]);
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
    let used = scan.iter().map(Span::width).sum();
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Output;

    /// What stays beside a name is whole, and starts in the same place for every number.
    #[test]
    fn narrow_windows_leave_out_details() {
        let show = |state: State, columns| {
            let screen = Screen::new(Box::new(Output::default()), columns, true);
            let lines = scanning(state, Some(45_100_000_000), green("⠋"), &screen);
            let text: String = lines[1].iter().map(|span| &*span.1).collect();
            text.chars()
                .skip(3)
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        let mut state = State {
            bytes: 19_200_000_000,
            files: 1_234_567,
            ..State::default()
        };
        let bar = |full, empty| "━".repeat(full) + &"─".repeat(empty);
        let sizes = "42%  19.2 GB of 45.1 GB";
        assert_eq!(show(state, 30), "Scanning  42%");
        assert_eq!(show(state, 40), format!("Scanning  {sizes}"));
        assert_eq!(show(state, 60), format!("Scanning  {}  {sizes}", bar(4, 6)));
        assert_eq!(
            show(state, 80),
            format!("Scanning  {}  {sizes}", bar(12, 16))
        );
        state.bytes = 800_000_000;
        assert_eq!(show(state, 40), "Scanning   1%   800 MB of 45.1 GB");
        state.scanned = Some((45_100_000_000, 12.34));
        assert_eq!(show(state, 40), "Explaining what was found");
        state.is_done = true;
        assert_eq!(show(state, 40), "Scanned 45.1 GB in 12.3 s");
    }
}
