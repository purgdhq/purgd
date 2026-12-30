//! Gets a scan, new or from last time, and shows how far it is.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use purgd_core::engine::{Engine, Failure, Found, Progress};

use crate::screen::{Line, Screen, Span, bar, dim, green, plain, width_of_line};
use crate::text::{count, shorten, size};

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
    let (found, item) = match item {
        Some(item) => (found, item),
        None => {
            // It can be new since then, or something that has to stay, which isn't saved.
            let found = match found.saved {
                Some(_) => scan_now(engine, screen, None)?,
                None => found,
            };
            let item = found.report().find(text, &home)?;
            (found, item)
        }
    };
    let is_scanned = true;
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

pub(super) fn took(what: &str, seconds: f64) -> Line {
    let time = match seconds {
        ..0.1 => format!("{:.0} ms", seconds * 1000.0),
        _ => format!("{seconds:.1} s"),
    };
    vec![green("✓  "), plain(format!("Scanned {what} in {time}"))]
}

/// With the first of the `details` that fits.
pub fn in_progress(sign: Span, name: &str, details: &[Line], screen: &Screen) -> Vec<Line> {
    let start = vec![sign, plain(format!("  {name}  "))];
    let details = screen.first_that_fits(details, width_of_line(&start));
    let line = [start, details].concat();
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
