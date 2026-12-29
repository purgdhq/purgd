//! What happens to the items of a list after a yes. The list stays, and its rows change.

use std::ops::Range;
use std::sync::Mutex;

use purgd_core::engine::Reason;
use purgd_core::store::Status;

use crate::screen::picture::around;
use crate::screen::{Line, Screen, Span, dim, green, plain, red};

pub struct Moves {
    rows: Mutex<Rows>,
    /// For each thing that moves, in this order, the rows that it is in: the one of its item, and
    /// then the one of its part if that has one.
    order: Vec<Vec<usize>>,
    /// The rows on the screen. They only change to show the next item.
    shown: Mutex<Range<usize>>,
}

struct Rows {
    states: Vec<State>,
    /// How much of each has to move until it is done.
    left: Vec<usize>,
}

#[derive(Clone)]
pub enum State {
    NotChosen,
    Waiting,
    Done,
    Failed(Reason),
}

impl State {
    /// Each sign is another one, not only another colour.
    pub fn sign(&self) -> Span {
        match self {
            State::NotChosen => dim("[ ]"),
            State::Waiting => green("[✓]"),
            State::Done => green(" ✓ "),
            State::Failed(_) => red(" ✕ "),
        }
    }
}

impl Moves {
    /// With one state for each row.
    pub fn new(states: Vec<State>, order: Vec<Vec<usize>>) -> Self {
        let mut left = vec![0; states.len()];
        for row in order.iter().flatten() {
            left[*row] += 1;
        }
        Self {
            rows: Mutex::new(Rows { states, left }),
            order,
            shown: Mutex::default(),
        }
    }

    pub fn states(&self) -> Vec<State> {
        self.rows.lock().unwrap().states.clone()
    }

    /// `number` is the place in the order.
    pub fn set(&self, number: usize, result: &Status) {
        let Rows { states, left } = &mut *self.rows.lock().unwrap();
        for row in &self.order[number] {
            left[*row] -= 1;
            match result {
                Status::Failed(why) => states[*row] = State::Failed(why.clone().into()),
                _ if left[*row] == 0 && !matches!(states[*row], State::Failed(_)) => {
                    states[*row] = State::Done;
                }
                _ => {}
            }
        }
    }

    /// The `note` goes first if there is no room for all of it.
    pub fn progress(&self, sign: Span, name: &str, note: &str, screen: &Screen) -> Line {
        let states = self.states();
        let mut items: Vec<_> = self.order.iter().map(|rows| rows[0]).collect();
        items.sort_unstable();
        items.dedup();
        let all = items.len();
        let waiting = items.iter();
        let waiting = waiting.filter(|i| matches!(states[**i], State::Waiting));
        let done = all - waiting.count();
        // One mark for each, as long as that fits.
        let cells = all.min(20);
        let full = done * cells / all.max(1);
        let marks = [green("▪".repeat(full)), dim("▫".repeat(cells - full))];
        let text = format!("{done} of {all}");
        let details = [
            [&marks[..], &[dim(format!("  {text}{note}"))]].concat(),
            [&marks[..], &[dim(format!("  {text}"))]].concat(),
            vec![dim(text)],
        ];
        let start = vec![sign, plain(format!("  {name}  "))];
        let used = start.iter().map(Span::width).sum();
        [start, screen.first_that_fits(&details, used)].concat()
    }

    /// Moves the rows on the screen no further than needed for the next item.
    pub fn follow(&self, room: usize, at: usize, length: usize) -> (usize, String) {
        let states = self.states();
        let mut order = self.order.iter().filter_map(|rows| rows.last());
        let next = order.find(|i| matches!(states[**i], State::Waiting));
        let mut shown = self.shown.lock().unwrap();
        let first = match shown.is_empty() {
            true => around(at, length, room),
            false => shown.start.min(length - room),
        };
        let first = match next {
            Some(next) => first.clamp((next + 1).saturating_sub(room), *next),
            None => first,
        };
        *shown = first..first + room;
        let hidden = states
            .iter()
            .enumerate()
            .filter(|(i, state)| !shown.contains(i) && !matches!(state, State::NotChosen));
        let more = match hidden.count() {
            0 => String::new(),
            more => format!("{more} more in the list"),
        };
        (first, more)
    }

    pub fn is_in_view(&self, row: usize) -> bool {
        let shown = self.shown.lock().unwrap();
        // Empty if all of them fit.
        shown.is_empty() || shown.contains(&row)
    }
}

#[cfg(test)]
mod tests {
    use purgd_core::engine::Failure;

    use super::*;
    use crate::tests::Output;

    #[test]
    fn the_next_one_is_always_in_view() {
        let order = [2, 1, 0].map(|row| vec![row]);
        let moves = Moves::new(vec![State::Waiting; 4], order.into());
        // Two of the four fit. The others stay if they can.
        let follow = || moves.follow(2, 3, 4);
        assert_eq!(follow(), (2, "2 more in the list".to_owned()));
        *moves.shown.lock().unwrap() = 1..3;
        assert_eq!(follow().0, 1);
        moves.set(0, &Status::Done);
        assert_eq!(follow().0, 1);
        moves.set(1, &Status::Done);
        assert_eq!(follow().0, 0);
        assert!(moves.is_in_view(1) && !moves.is_in_view(2));

        let progress = |columns| {
            let screen = Screen::new(Box::new(Output::default()), columns, true);
            let line = moves.progress(green("⠋"), "Moving to the Trash", ", slowly", &screen);
            line.iter().map(|span| &*span.1).collect::<String>()
        };
        assert_eq!(progress(34), "⠋  Moving to the Trash  2 of 3");
        assert_eq!(progress(40), "⠋  Moving to the Trash  ▪▪▫  2 of 3");
        assert!(progress(100).ends_with("▪▪▫  2 of 3, slowly"));
    }

    #[test]
    fn an_item_is_done_with_its_last_part() {
        // An item with two parts that go, and another item.
        let order = vec![vec![0, 1], vec![0, 2], vec![3]];
        let is_done = |moves: &Moves| {
            let states = moves.states().into_iter();
            let states = states.map(|state| state.sign().1.trim().to_owned());
            states.collect::<Vec<_>>().join("")
        };
        let moves = Moves::new(vec![State::Waiting; 4], order.clone());
        moves.set(0, &Status::Done);
        assert_eq!(is_done(&moves), "[✓]✓[✓][✓]");
        moves.set(1, &Status::Done);
        assert_eq!(is_done(&moves), "✓✓✓[✓]");
        let moves = Moves::new(vec![State::Waiting; 4], order);
        moves.set(0, &Status::Failed(Failure::new("No.", "")));
        moves.set(1, &Status::Done);
        assert_eq!(is_done(&moves), "✕✕✓[✓]");
    }
}
