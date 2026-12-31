//! What moves, before and after the yes: one row for each, with its size and its name. The rows of
//! the question stay in their places while it happens.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use purgd_core::engine::Reason;
use purgd_core::store::Status;

use crate::screen::rows::{AGE, Columns, GAP, START, Shown, room_for_names};
use crate::screen::{
    FEW, Line, NAME, Screen, Span, Style, bar, bold, dim, green, plain, red, width_of_line, yellow,
};
use crate::text::{size, split, width_of, wrap};

pub struct Row {
    pub bytes: u64,
    pub name: String,
    /// Beside the name if there is room for all of them.
    pub note: String,
    /// It isn't Safe, so the user should look at it before the yes.
    pub needs_look: bool,
}

pub struct Moves {
    rows: Vec<Row>,
    /// Where the notes start.
    widest: usize,
    /// How many of the last rows purgd doesn't know.
    unknown: usize,
    /// For each thing that moves, in this order, the row that it is in.
    order: Vec<usize>,
    states: Mutex<Vec<State>>,
    /// The first row on the screen, while the user can scroll.
    first: AtomicUsize,
}

#[derive(Clone)]
enum State {
    /// With how much of it has to move until it is done.
    Waiting(usize),
    /// With what was really freed, if that was measured.
    Done(Option<u64>),
    Failed(Reason),
}

impl Moves {
    /// In each part, the largest rows come first.
    pub fn new(mut rows: Vec<Row>, order: Vec<usize>, unknown: usize) -> Self {
        let widest = rows.iter().map(|row| width_of(&row.name)).max();
        let widest = widest.unwrap_or(0).min(NAME);
        for row in &mut rows {
            row.note = note(row, &row.note, widest);
        }
        let mut left = vec![0; rows.len()];
        order.iter().for_each(|row| left[*row] += 1);
        let states = left.into_iter().map(State::Waiting).collect();
        Self {
            rows,
            widest,
            unknown,
            order,
            states: Mutex::new(states),
            first: AtomicUsize::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// `number` is the place in the order.
    pub fn set(&self, number: usize, result: &Status) {
        let state = &mut self.states.lock().unwrap()[self.order[number]];
        *state = match (result, &*state) {
            (Status::Failed(why), _) => State::Failed(why.clone().into()),
            (_, State::Waiting(left)) if *left > 1 => State::Waiting(left - 1),
            (_, State::Waiting(_)) => State::Done(None),
            (_, state) => state.clone(),
        };
    }

    /// This was done, and freed so much.
    pub fn set_freed(&self, number: usize, bytes: u64) {
        self.states.lock().unwrap()[self.order[number]] = State::Done(Some(bytes));
    }

    /// How many rows moved, at least in part, if this says so for each place in the order.
    pub fn moved(&self, is_done: impl Fn(usize) -> bool) -> usize {
        let rows = self.order.iter().enumerate();
        let rows = rows.filter(|(number, _)| is_done(*number));
        rows.map(|(_, row)| row).collect::<HashSet<_>>().len()
    }

    /// How many rows are finished, one way or the other.
    fn finished(&self) -> usize {
        let states = self.states.lock().unwrap();
        let is_waiting = |state: &&State| matches!(state, State::Waiting(_));
        states.len() - states.iter().filter(is_waiting).count()
    }

    pub fn scroll(&mut self, is_down: bool) {
        let first = self.first.get_mut();
        // The picture stops at the last one.
        *first = if is_down {
            *first + 1
        } else {
            first.saturating_sub(1)
        };
    }

    /// All that moves, as far as the user scrolled. The window has so many `others` lines. What
    /// needs a look can be `kept`.
    pub fn asked(&self, is_kept: bool, others: usize, screen: &Screen) -> Vec<Line> {
        let rows = self.rows.iter().map(|row| match row.needs_look && is_kept {
            true => kept(row, note(row, "kept", self.widest), screen),
            false => lines(row, waiting(row), screen),
        });
        let first = self.first.load(Ordering::Relaxed);
        let (first, lines) = self.fit(&rows.collect::<Vec<_>>(), first, others, screen);
        self.first.store(first, Ordering::Relaxed);
        lines
    }

    /// The same rows, each with ✓ once it is done.
    pub fn moving(&self, others: usize, screen: &Screen) -> Vec<Line> {
        let states = self.states.lock().unwrap().clone();
        let rows = self
            .rows
            .iter()
            .zip(&states)
            .map(|(row, state)| match state {
                State::Waiting(_) => lines(row, waiting(row), screen),
                State::Done(freed) => done(row, *freed, screen),
                State::Failed(_) => lines(row, red(" ✕ "), screen),
            });
        self.fit(&rows.collect::<Vec<_>>(), 0, others, screen).1
    }

    /// Safety rule 3: what purgd doesn't know is right above the question and says so. It stays in
    /// view, and the user scrolls the rows above it first. Returns how far they could scroll.
    fn fit(
        &self,
        rows: &[Vec<Line>],
        first: usize,
        others: usize,
        screen: &Screen,
    ) -> (usize, Vec<Line>) {
        let (room, edge) = (screen.room(others), self.edge(screen));
        let (known, unknown) = rows.split_at(rows.len() - self.unknown);
        let text = match self.unknown {
            0 => {
                let (shown, lines) = fit(known, first, room);
                return (shown.rows.start, shown.with_arrows(lines, edge));
            }
            1 => "purgd doesn't know this one, so make sure you check it:",
            _ => "purgd doesn't know these, so make sure you check them:",
        };
        let line = vec![plain("   "), plain(text)];
        let mut heading = screen.fold(line, screen.width.saturating_sub(1));
        let (mut start, mut above) = (0, Vec::new());
        if !known.is_empty() {
            heading.insert(0, Vec::new());
            let below = heading.len() + unknown.iter().map(Vec::len).sum::<usize>();
            let (shown, lines) = fit(known, first, room.saturating_sub(below).max(1));
            start = shown.rows.start;
            above = shown.with_arrows(lines, edge);
        }
        let room = room.saturating_sub(above.len() + heading.len()).max(1);
        let (shown, lines) = fit(unknown, first - start, room);
        let lines = shown.with_arrows(lines, edge);
        let start = start + shown.rows.start;
        (start, [above, heading, lines].concat())
    }

    /// Where a list with these names has its arrows, or further right if a name goes on there.
    fn edge(&self, screen: &Screen) -> usize {
        let widest = self.rows.iter().map(|row| width_of(&row.name)).max();
        let widest = widest.unwrap_or(0);
        let end = START + widest.min(room_for_names(screen));
        Columns::new(widest, AGE, screen).edge().max(end)
    }

    /// The last picture: what `also` failed and what failed now with the reasons, then what moved.
    pub fn ended(&self, also: Vec<(Row, Reason)>, others: usize, screen: &Screen) -> Vec<Line> {
        let states = self.states.lock().unwrap().clone();
        let (mut failed, mut all_done) = (Vec::new(), Vec::new());
        for (row, why) in &also {
            failed.push(failure(row, why, screen));
        }
        for (row, state) in self.rows.iter().zip(&states) {
            match state {
                State::Waiting(_) => {}
                State::Done(freed) => all_done.push(done(row, *freed, screen)),
                State::Failed(why) => failed.push(failure(row, why, screen)),
            }
        }
        let more = failed.len().saturating_sub(FEW);
        failed.truncate(FEW);
        let mut failed = failed.concat();
        if more > 0 {
            failed.push(below_names(format!("{more} more stayed")));
        }
        let others = others + failed.len();
        let room = screen.room(others);
        let (shown, mut lines) = fit(&all_done, 0, room);
        if !shown.has_end() {
            // Nobody can scroll there any more, so words say that there is more.
            let (shown, some) = fit(&all_done, 0, room.saturating_sub(1));
            lines = some;
            let hidden = all_done.len() - shown.rows.len();
            lines.push(below_names(format!("and {hidden} more")));
        }
        [failed, lines].concat()
    }

    /// What it does and how far it is.
    pub fn progress(&self, sign: Span, name: &str, screen: &Screen) -> Line {
        let (done, all) = (self.finished(), self.len());
        let width = all.to_string().len();
        let text = dim(format!("  {done:>width$} of {all}"));
        let with_bar = [
            &[text.clone(), plain("  ")][..],
            &bar(done as u64, all as u64, 20),
        ];
        let start = vec![sign, plain("  "), bold(name)];
        let details = [with_bar.concat(), vec![text]];
        let details = screen.first_that_fits(&details, width_of_line(&start));
        [start, details].concat()
    }
}

/// In a column of its own, for all rows.
fn note(row: &Row, text: &str, widest: usize) -> String {
    match text.is_empty() {
        true => String::new(),
        false => " ".repeat(widest.saturating_sub(width_of(&row.name))) + text,
    }
}

/// It stays, so it is dim.
fn kept(row: &Row, note: String, screen: &Screen) -> Vec<Line> {
    let name = row.name.clone();
    let row = Row { name, note, ..*row };
    let mut lines = lines(&row, plain(""), screen);
    lines
        .iter_mut()
        .flatten()
        .for_each(|span| span.0 = Style::Dim);
    lines
}

fn below_names(text: String) -> Line {
    vec![plain(" ".repeat(START)), dim(text)]
}

/// In front of a row that didn't move yet.
fn waiting(row: &Row) -> Span {
    match row.needs_look {
        true => yellow(" ! "),
        false => plain(""),
    }
}

/// A name is never shortened here, since people have to see all that goes.
fn lines(row: &Row, sign: Span, screen: &Screen) -> Vec<Line> {
    let room = match screen.is_piped() {
        true => usize::MAX,
        false => room_for_names(screen),
    };
    let mut names = split(&row.name, room).into_iter();
    let start = vec![
        plain("   "),
        sign.left(3),
        plain(size(row.bytes)).right(8),
        plain(GAP),
        plain(names.next().unwrap_or_default()),
    ];
    let more = names.map(|name| vec![plain(" ".repeat(START)), plain(name)]);
    let mut lines: Vec<_> = [start].into_iter().chain(more).collect();
    let used = width_of(&row.name) + 2 + width_of(&row.note);
    if !row.note.is_empty() && used <= room {
        lines[0].push(dim(format!("  {}", row.note)));
    }
    lines
}

fn done(row: &Row, freed: Option<u64>, screen: &Screen) -> Vec<Line> {
    let row = Row {
        bytes: freed.unwrap_or(row.bytes),
        name: row.name.clone(),
        note: row.note.clone(),
        needs_look: false,
    };
    lines(&row, green(" ✓ "), screen)
}

/// With the reason beside the name, or below if there is no room.
fn failure(row: &Row, why: &Reason, screen: &Screen) -> Vec<Line> {
    let row = Row {
        bytes: row.bytes,
        name: row.name.clone(),
        note: String::new(),
        needs_look: row.needs_look,
    };
    let mut lines = lines(&row, red(" ✕ "), screen);
    let (why, room) = (why.to_string(), room_for_names(screen));
    let used = width_of(&row.name) + 2;
    if used + width_of(&why) <= room {
        lines[0].push(dim(format!("  {why}")));
        return lines;
    }
    let more = wrap(&why, room.max(1)).into_iter();
    lines.extend(more.map(below_names));
    lines
}

/// The rows that fit, from the one `first` on or an earlier one, so that no room stays empty.
fn fit(rows: &[Vec<Line>], first: usize, room: usize) -> (Shown, Vec<Line>) {
    let fitting = |rows: &mut dyn Iterator<Item = &Vec<Line>>| {
        let mut used = 0;
        let fits = |row: &&Vec<Line>| {
            used += row.len();
            used <= room
        };
        rows.take_while(fits).count().max(1)
    };
    let last = rows.len().saturating_sub(fitting(&mut rows.iter().rev()));
    let first = first.min(last);
    let end = rows.len().min(first + fitting(&mut rows[first..].iter()));
    let lines = rows[first..end].concat();
    (Shown::new(first..end, rows.len()), lines)
}

#[cfg(test)]
mod tests {
    use purgd_core::engine::Failure;

    use super::*;
    use crate::tests::{Output, text_of};

    fn moves(names: &[&str], order: &[usize]) -> Moves {
        let rows = names.iter().map(|name| Row {
            bytes: 2_000_000,
            name: (*name).to_owned(),
            note: String::new(),
            needs_look: false,
        });
        Moves::new(rows.collect(), order.to_vec(), 0)
    }

    fn screen(columns: usize) -> Screen {
        Screen::new(Box::new(Output::default()), columns, true)
    }

    fn texts(lines: Vec<Line>) -> Vec<String> {
        let lines = lines.iter();
        lines
            .map(|line| text_of(line).trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_row_is_done_with_its_last_part() {
        let moves = moves(&["one", "two"], &[0, 1, 0]);
        moves.set(0, &Status::Done);
        assert_eq!(moves.finished(), 0);
        moves.set(1, &Status::Failed(Failure::new("No.", "")));
        moves.set(2, &Status::Done);
        assert_eq!(moves.finished(), 2);
        let rows = texts(moves.moving(0, &screen(60)));
        assert_eq!(rows, ["    ✓     2 MB   one", "    ✕     2 MB   two"]);
        // What failed comes first, and says why.
        let rows = texts(moves.ended(Vec::new(), 0, &screen(60)));
        assert_eq!(rows, ["    ✕     2 MB   two  No.", "    ✓     2 MB   one"]);
    }

    #[test]
    fn everything_that_goes_can_be_seen() {
        let long = "a/long/path/".repeat(5);
        let mut moves = moves(&["one", &long, "three", "four", "five"], &[0, 1, 2, 3, 4]);
        // Five lines are left.
        let screen = screen(50);
        let mut seen = String::new();
        for _ in 0..9 {
            let rows = texts(moves.asked(false, 18, &screen));
            let is_more = rows[0].ends_with('↑') || rows.last().unwrap().ends_with('↓');
            assert!(rows.len() <= 5 && is_more, "{rows:?}");
            let name = |row: &String| row.trim_end_matches(['↑', '↓']).trim().to_owned();
            seen += &rows.iter().map(name).collect::<String>();
            moves.scroll(true);
        }
        moves.asked(false, 18, &screen);
        assert!(*moves.first.get_mut() < 5, "no further than the last one");
        for name in ["one", &long, "three", "four", "five"] {
            assert!(seen.contains(name), "no {name} in {seen}");
        }
        let rows = texts(moves.moving(18, &screen));
        assert!(rows.last().unwrap().ends_with('↓'), "{rows:?}");
        // Nobody can scroll in what stays on the screen.
        (0..5).for_each(|i| moves.set(i, &Status::Done));
        let rows = texts(moves.ended(Vec::new(), 18, &screen));
        assert_eq!(rows.last().unwrap().trim_start(), "and 2 more");
    }

    /// Safety rule 3.
    #[test]
    fn what_purgd_does_not_know_stays_in_view() {
        let names = ["one", "two", "three", "four", "~/a", "~/b"];
        // Everything fits, then only some of the first, then only some of all.
        for (others, is_in_view) in [(4, true), (14, true), (19, false)] {
            let mut moves = moves(&names, &[0, 1, 2, 3, 4, 5]);
            moves.unknown = 2;
            moves.rows[4].needs_look = true;
            let (screen, mut seen) = (screen(60), String::new());
            for _ in 0..9 {
                let rows = texts(moves.asked(false, others, &screen));
                assert!(rows.len() <= 23 - others, "{rows:?}");
                let heading = "   purgd doesn't know these, so make sure you check them:";
                let at = rows.iter().position(|row| row == heading).unwrap();
                assert_eq!(rows[at - 1], "");
                let is_all = rows[at + 1..].len() == 2 && rows[at + 1].starts_with("    ! ");
                assert_eq!(is_all, is_in_view, "{rows:?}");
                seen += &rows.concat();
                moves.scroll(true);
            }
            assert!(names.iter().all(|name| seen.contains(name)), "{seen}");
        }
    }

    #[test]
    fn at_most_three_say_why_they_stayed() {
        let moves = moves(&["1", "2", "3", "4", "5"], &[0, 1, 2, 3, 4]);
        (0..5).for_each(|i| moves.set(i, &Status::Failed(Failure::new("No.", ""))));
        let rows = texts(moves.ended(Vec::new(), 0, &screen(60)));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3].trim_start(), "2 more stayed");
    }

    #[test]
    fn progress_fits_every_window() {
        let moves = moves(&["one", "two", "three"], &[2, 1, 0]);
        moves.set(0, &Status::Done);
        let line = |columns| {
            let line = moves.progress(green("⠋"), "Moving to the Trash", &screen(columns));
            texts(vec![line]).remove(0)
        };
        assert_eq!(line(40), "⠋  Moving to the Trash  1 of 3");
        let bar = "━".repeat(7) + &"─".repeat(13);
        assert_eq!(line(80), format!("⠋  Moving to the Trash  1 of 3  {bar}"));
    }
}
