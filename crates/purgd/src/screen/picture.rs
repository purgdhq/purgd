//! What changes in its place: lists to pick from, questions and progress.

use std::ops::Range;
use std::panic::resume_unwind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use super::{Line, Screen, Span, Style, bold, dim, green, plain, red};
use crate::keys::{self, Drawn, Key, Keys, Listening};
use crate::text::{shorten, width_of};

const TICK: Duration = Duration::from_millis(85);
pub const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub struct Pick {
    /// `None` if this is only shown.
    pub at: Option<usize>,
    pub button: usize,
    pub is_on: Vec<bool>,
}

impl Pick {
    pub fn new(is_on: Vec<bool>, is_open: bool) -> Self {
        Self {
            at: is_open.then_some(0),
            button: 0,
            is_on,
        }
    }

    pub fn press(&mut self, key: Key) {
        let Some(at) = &mut self.at else { return };
        match key {
            Key::Up => *at = at.saturating_sub(1),
            Key::Down => *at = (*at + 1).min(self.is_on.len() - 1),
            Key::Char(' ') => self.is_on[*at] ^= true,
            _ => {}
        }
    }

    pub fn ticked<'l, T>(&self, list: &'l [T]) -> impl Iterator<Item = &'l T> {
        let list = list.iter().zip(&self.is_on);
        list.filter(|(_, is_on)| **is_on).map(|(entry, _)| entry)
    }

    pub fn here(&self, i: usize) -> Span {
        bold(if self.at == Some(i) { "› " } else { "  " })
    }
}

impl Screen {
    /// Before something else than this screen writes to the terminal, or nothing for a while.
    pub fn remove_picture(&mut self) {
        self.write("");
    }

    /// The picture becomes normal output, and the next one starts below it.
    pub fn keep_picture(&mut self) {
        match &mut *keys::taken() {
            Some(taken) => taken.drawn = Drawn::default(),
            None => self.drawn = Drawn::default(),
        }
    }

    /// The last picture, which stays.
    pub fn record(&mut self, lines: &[Line]) {
        self.draw(lines);
        self.keep_picture();
    }

    fn keys(&mut self) -> Option<Keys> {
        self.is_real.then(|| Keys::open(&mut self.drawn))?
    }

    /// `None` if the user wants out. What comes next replaces the picture, unless it is kept.
    pub fn ask<S, T>(
        &mut self,
        state: &mut S,
        picture: &dyn Fn(&S, &Self) -> Vec<Line>,
        press: &dyn Fn(&mut S, Key) -> Option<T>,
    ) -> Option<T> {
        let keys = self.keys();
        if keys.as_ref().is_some_and(Keys::forget_typed) {
            self.is_stopped = true;
            return None;
        }
        loop {
            self.measure();
            self.draw(&picture(state, self));
            let key = match (self.pressed.pop_front(), &keys) {
                (None, Some(keys)) => keys.next(None),
                (key, _) => key.or(Some(Key::Interrupt)),
            };
            match key {
                Some(Key::Escape | Key::Char('q' | 'n')) => return None,
                Some(Key::Interrupt) => {
                    self.is_stopped = true;
                    return None;
                }
                _ => {}
            }
            if let Some(answer) = key.and_then(|key| press(state, key)) {
                return Some(answer);
            }
        }
    }

    pub fn choose(
        &mut self,
        question: &[Span],
        buttons: &[(Style, &str)],
        first: usize,
    ) -> Option<usize> {
        let picture = |at: &usize, screen: &Self| {
            let lines = screen.with_buttons(question, buttons, *at);
            [vec![Vec::new()], lines].concat()
        };
        let press = |at: &mut usize, key| turn(at, buttons.len(), key).then_some(*at);
        let mut at = first;
        self.ask(&mut at, &picture, &press)
    }

    /// Buttons are never shortened: people have to see what they can answer.
    pub fn with_buttons(
        &self,
        question: &[Span],
        buttons: &[(Style, &str)],
        at: usize,
    ) -> Vec<Line> {
        let buttons = buttons.iter().enumerate().map(|(i, (style, text))| {
            let button = match i == at {
                true => Span(*style, format!("[ {text} ]")),
                false => plain(format!("  {text}  ")),
            };
            vec![plain("  "), button]
        });
        let buttons: Vec<Line> = buttons.collect();
        let line = [&[bold("?  ")], question].concat();
        let fits = |line: &Line| {
            let used: usize = line.iter().map(Span::width).sum();
            !self.is_terminal || used < self.width
        };
        let (row, all) = (buttons.concat(), [&line[..], &buttons.concat()].concat());
        if self.is_wide() && fits(&all) {
            return vec![all];
        }
        let mut lines = self.fold(line, self.width.saturating_sub(1));
        match fits(&row) {
            true => lines.push(row),
            false => lines.extend(buttons),
        }
        lines
    }

    /// Leaves out the entries of a list that don't fit. `view` gets how many do, and returns the
    /// first of them and what to say below. They are left out after the layout, so that nothing
    /// jumps while scrolling.
    pub fn scroll(
        &self,
        mut lines: Vec<Line>,
        list: Range<usize>,
        length: usize,
        view: &dyn Fn(usize) -> (usize, String),
    ) -> Vec<Line> {
        let tall = (list.len() / length.max(1)).max(1);
        let height = self.height.saturating_sub(1);
        if lines.len() <= height {
            return lines;
        }
        let others = lines.len() - list.len() + 1;
        let room = (height.saturating_sub(others) / tall).clamp(1, length.max(1));
        let (start, text) = view(room);
        let rest = lines.split_off(list.end);
        lines.truncate(list.start + (start + room) * tall);
        lines.drain(list.start..list.start + start * tall);
        lines.push(vec![plain(" ".repeat(18)), dim(text)]);
        lines.extend(rest);
        lines
    }

    pub fn working<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        name: &str,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let picture = |sign: Span, _: &Self| vec![vec![sign, plain(format!("  {name}"))]];
        self.during(stop, &picture, work)
    }

    /// Ctrl+C sets `stop`. What comes next replaces the picture, unless it is kept. Its last sign
    /// says how the work ended.
    pub fn during<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        picture: &dyn Fn(Span, &Self) -> Vec<Line>,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let keys = if self.is_fancy { self.keys() } else { None };
        // Without keys, Ctrl+C is a signal.
        let is_heard = self.is_real && keys.is_none();
        let _listening = is_heard.then(|| Listening::new(stop));
        let result = match self.is_fancy {
            true => self.draw_during(keys.as_ref(), stop, picture, work),
            false => {
                self.remove_picture();
                work()
            }
        };
        self.is_stopped |= stop.load(Ordering::Relaxed);
        result
    }

    fn draw_during<T: Send, E: Send>(
        &mut self,
        keys: Option<&Keys>,
        stop: &AtomicBool,
        picture: &dyn Fn(Span, &Self) -> Vec<Line>,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let (is_done, drawer) = (AtomicBool::new(false), thread::current());
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let result = work();
                is_done.store(true, Ordering::Release);
                keys::wake();
                drawer.unpark();
                result
            });
            for spinner in SPINNER.iter().cycle() {
                // After a panic it is finished without being done.
                if is_done.load(Ordering::Acquire) || worker.is_finished() {
                    break;
                }
                self.measure();
                self.draw(&picture(green(*spinner), self));
                match keys {
                    Some(keys) if keys.next(Some(TICK)) == Some(Key::Interrupt) => {
                        stop.store(true, Ordering::Relaxed);
                    }
                    Some(_) => {}
                    None => thread::park_timeout(TICK),
                }
            }
            worker.join().unwrap_or_else(|panic| resume_unwind(panic))
        });
        let sign = match result.is_ok() && !stop.load(Ordering::Relaxed) {
            true => green("✓"),
            false => red("✕"),
        };
        // What is printed next has to fit too.
        self.measure();
        self.draw(&picture(sign, self));
        result
    }

    /// In one go and over the picture before it, so that the screen is never empty in between.
    fn draw(&mut self, lines: &[Line]) {
        // What is above the window can't be replaced.
        let lines = &lines[lines.len().saturating_sub(self.height.saturating_sub(1))..];
        let texts = lines
            .iter()
            .map(|line| self.paint(&clip(line, self.width.saturating_sub(1))) + "\x1b[K\n");
        let text: String = texts.collect();
        let mut taken = keys::taken();
        let drawn = match &mut *taken {
            Some(taken) => &mut taken.drawn,
            None => &mut self.drawn,
        };
        if drawn.text == text {
            return;
        }
        let codes = drawn.to_first_line() + &text + "\x1b[J";
        let lines = lines.len();
        *drawn = Drawn { text, lines };
        self.send(&codes);
    }
}

/// The picture after a yes: `last` is where the question was, which had `height` lines at the end.
/// The list was laid out with it, so the same rows fit.
pub fn after_question(mut lines: Vec<Line>, height: usize, last: Vec<Line>) -> Vec<Line> {
    lines.truncate(lines.len() - height);
    lines.extend(last);
    lines
}

/// The first of the `room` entries around the one `at` which the user is.
pub fn around(at: usize, length: usize, room: usize) -> usize {
    at.saturating_sub(room / 2).min(length.saturating_sub(room))
}

/// For `Screen::scroll`, while the user picks.
pub fn picking(at: usize, length: usize) -> impl Fn(usize) -> (usize, String) {
    move |room| {
        let text = format!("{room} of {length}, ↑↓ for more");
        (around(at, length, room), text)
    }
}

/// Returns whether one was pressed.
pub fn turn(at: &mut usize, buttons: usize, key: Key) -> bool {
    match key {
        Key::Left => *at = at.saturating_sub(1),
        Key::Right => *at = (*at + 1).min(buttons - 1),
        Key::Char('\t') => *at = (*at + 1) % buttons,
        _ => {}
    }
    key == Key::Enter
}

fn clip(line: &[Span], width: usize) -> Line {
    let mut left = width;
    let spans = line.iter().map(|Span(style, text)| {
        let text = shorten(text, left);
        left -= width_of(&text);
        Span(*style, text)
    });
    spans.collect()
}
