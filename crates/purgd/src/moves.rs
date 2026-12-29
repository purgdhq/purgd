//! What happens to the items of a list after a yes. The list stays, and its rows change.

use std::mem::take;
use std::ops::Range;
use std::sync::Mutex;

use purgd_core::engine::Reason;
use purgd_core::store::{Action, Status};

use crate::screen::picture::around;
use crate::screen::{Line, Screen, Span, dim, green, plain, red};

pub struct Moves {
    /// One for each row.
    states: Mutex<Vec<State>>,
    /// The rows of what moves, in the order in which it moves.
    order: Vec<usize>,
    /// The rows on the screen. They only change to show the next item.
    shown: Mutex<Range<usize>>,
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
    pub fn new(states: Vec<State>, order: Vec<usize>) -> Self {
        Self {
            states: Mutex::new(states),
            order,
            shown: Mutex::default(),
        }
    }

    pub fn states(&self) -> Vec<State> {
        self.states.lock().unwrap().clone()
    }

    /// Of what moves.
    pub fn rows(&self) -> impl Iterator<Item = usize> {
        self.order.iter().copied()
    }

    pub fn set(&self, row: usize, action: &Action) {
        self.states.lock().unwrap()[row] = match &action.result {
            Status::Failed(why) => State::Failed(why.clone().into()),
            _ => State::Done,
        };
    }

    /// The `note` goes first if there is no room for all of it.
    pub fn progress(&self, sign: Span, name: &str, note: &str, screen: &Screen) -> Line {
        let states = self.states.lock().unwrap();
        let waiting = self.order.iter();
        let waiting = waiting.filter(|i| matches!(states[**i], State::Waiting));
        let all = self.order.len();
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
        let states = self.states.lock().unwrap();
        let mut order = self.order.iter();
        let next = order.find(|i| matches!(states[**i], State::Waiting));
        let shown = take(&mut *self.shown.lock().unwrap());
        let first = match shown.is_empty() {
            true => around(at, length, room),
            false => shown.start.min(length - room),
        };
        let first = match next {
            Some(next) => first.clamp((next + 1).saturating_sub(room), *next),
            None => first,
        };
        *self.shown.lock().unwrap() = first..first + room;
        (first, format!("{} more not shown", length - room))
    }

    /// What failed, but isn't in a row on the screen.
    pub fn out_of_view(&self) -> Vec<(usize, Reason)> {
        let states = self.states.lock().unwrap();
        let shown = take(&mut *self.shown.lock().unwrap());
        // Empty if all of them fit.
        let is_hidden = |i: &usize| !shown.is_empty() && !shown.contains(i);
        let failed = states.iter().enumerate().filter(|(i, _)| is_hidden(i));
        let failed = failed.filter_map(|(i, state)| match state {
            State::Failed(why) => Some((i, why.clone())),
            _ => None,
        });
        failed.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Output;

    #[test]
    fn the_next_one_is_always_in_view() {
        let moves = Moves::new(vec![State::Waiting; 4], vec![2, 1, 0]);
        // Two of the four fit. The others stay if they can.
        let follow = || moves.follow(2, 3, 4);
        let done = |i: usize| moves.states.lock().unwrap()[i] = State::Done;
        assert_eq!(follow(), (2, "2 more not shown".to_owned()));
        *moves.shown.lock().unwrap() = 1..3;
        assert_eq!(follow().0, 1);
        done(2);
        assert_eq!(follow().0, 1);
        done(1);
        assert_eq!(follow().0, 0);
        assert_eq!(*moves.shown.lock().unwrap(), 0..2);

        let progress = |columns| {
            let screen = Screen::new(Box::new(Output::default()), columns, true);
            let line = moves.progress(green("⠋"), "Moving to the Trash", ", slowly", &screen);
            line.iter().map(|span| &*span.1).collect::<String>()
        };
        assert_eq!(progress(34), "⠋  Moving to the Trash  2 of 3");
        assert_eq!(progress(40), "⠋  Moving to the Trash  ▪▪▫  2 of 3");
        assert!(progress(100).ends_with("▪▪▫  2 of 3, slowly"));
    }
}
