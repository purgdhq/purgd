//! What changes in its place: lists to pick from, questions and progress.

use std::panic::resume_unwind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use super::{Line, Screen, Span, Style, bold, green, plain, red, width_of_line};
use crate::keys::{self, Drawn, Key, Keys, Lent, Listening};
use crate::text::{shorten, width_of};

const TICK: Duration = Duration::from_millis(85);
pub const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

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
        let keys = self.is_real.then(|| Keys::open(&mut self.drawn))??;
        if self.is_fancy {
            keys.ask_background();
        }
        Some(keys)
    }

    /// Only Ctrl+C is `None`, and every other key is for `press`. What comes next replaces the
    /// picture, unless it is kept.
    pub fn pick<S, T>(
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
            self.shade = keys.as_ref().and_then(|_| keys::shade());
            self.draw(&picture(state, self));
            let key = match (self.pressed.pop_front(), &keys) {
                (None, Some(keys)) => keys.next(None),
                (key, _) => key.or(Some(Key::Interrupt)),
            };
            if key == Some(Key::Interrupt) {
                self.is_stopped = true;
                return None;
            }
            if let Some(answer) = key.and_then(|key| press(state, key)) {
                return Some(answer);
            }
        }
    }

    /// Buttons are never shortened: people have to see what they can answer. `more` is below the
    /// question, and `keys` says what the keys do.
    pub fn question(
        &self,
        question: &[Span],
        more: &str,
        buttons: &[(Style, &str)],
        at: usize,
        keys: &str,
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
        let mut lines = self.fold(line, self.width.saturating_sub(1));
        for more in more.lines() {
            let more = vec![plain("   "), plain(more)];
            lines.extend(self.fold(more, self.width.saturating_sub(1)));
        }
        let row = buttons.concat();
        match !self.is_terminal || width_of_line(&row) < self.width {
            true => lines.push(row),
            false => lines.extend(buttons),
        }
        if self.is_tall() {
            lines.push(Vec::new());
        }
        lines.extend(self.about_keys(keys));
        lines
    }

    pub fn working<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        name: &str,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<T, E> {
        let picture =
            |sign: Span, _: &Self| vec![Vec::new(), vec![sign, plain(format!("  {name}"))]];
        self.during(stop, &picture, work)
    }

    /// While another program works that can ask for a password here. `work` gets what to call once
    /// that must not be stopped any more. Until then, Ctrl+C stops it and sets `stop`.
    pub fn lend<T>(
        &mut self,
        stop: &Arc<AtomicBool>,
        picture: &dyn Fn(&Self) -> Vec<Line>,
        work: impl FnOnce(&dyn Fn()) -> T,
    ) -> T {
        if self.is_fancy {
            self.measure();
            self.draw(&picture(self));
        }
        let _listening = self.is_real.then(|| Listening::new(stop));
        keys::watch_ends();
        let lent = if self.is_real { Lent::new() } else { None };
        if lent.is_none() {
            // Then it writes below what is there.
            self.keep_picture();
        }
        let result = work(&|| lent.iter().for_each(Lent::keep_going));
        drop(lent);
        self.is_stopped |= stop.load(Ordering::Relaxed);
        result
    }

    /// Ctrl+C sets `stop`. What comes next replaces the picture, unless it is kept. Its last sign
    /// says how the work ended.
    pub fn during<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        picture: &dyn Fn(Span, &Self) -> Vec<Line>,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<T, E> {
        self.until_key(stop, &[Key::Interrupt], picture, work).1
    }

    /// The same, but Esc ends only the work. Then there is no result.
    pub fn during_or_back<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        picture: &dyn Fn(Span, &Self) -> Vec<Line>,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> Result<Option<T>, E> {
        let keys = [Key::Interrupt, Key::Escape];
        match self.until_key(stop, &keys, picture, work) {
            (Some(Key::Escape), _) => Ok(None),
            (_, result) => result.map(Some),
        }
    }

    /// Any of these `ends` stops the work. Returns which one it was.
    fn until_key<T: Send, E: Send>(
        &mut self,
        stop: &Arc<AtomicBool>,
        ends: &[Key],
        picture: &dyn Fn(Span, &Self) -> Vec<Line>,
        work: impl FnOnce() -> Result<T, E> + Send,
    ) -> (Option<Key>, Result<T, E>) {
        let keys = if self.is_fancy { self.keys() } else { None };
        // Without keys, Ctrl+C is a signal.
        let is_heard = self.is_real && keys.is_none();
        let _listening = is_heard.then(|| Listening::new(stop));
        let mut end = None;
        let press = |key: Key| {
            // After Esc, Ctrl+C still ends all of it.
            if ends.contains(&key) && end != Some(Key::Interrupt) {
                end = Some(key);
                stop.store(true, Ordering::Relaxed);
            }
        };
        let result = match self.is_fancy {
            true => self.draw_during(keys.as_ref(), press, stop, picture, work),
            false => {
                self.remove_picture();
                work()
            }
        };
        if end == Some(Key::Escape) {
            stop.store(false, Ordering::Relaxed);
        }
        self.is_stopped |= stop.load(Ordering::Relaxed);
        (end, result)
    }

    fn draw_during<T: Send, E: Send>(
        &mut self,
        keys: Option<&Keys>,
        mut press: impl FnMut(Key),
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
                    Some(keys) => keys.next(Some(TICK)).into_iter().for_each(&mut press),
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

/// Of so many `buttons`. Returns the one that was pressed.
pub fn turn(at: &mut usize, buttons: usize, key: Key) -> Option<usize> {
    match key {
        Key::Left => *at = at.saturating_sub(1),
        Key::Right => *at = (*at + 1).min(buttons - 1),
        Key::Char('\t') => *at = (*at + 1) % buttons,
        _ => {}
    }
    (key == Key::Enter).then_some(*at)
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
