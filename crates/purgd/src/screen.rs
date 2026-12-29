use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::ops::Range;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use std::{env, iter, thread};

use purgd_core::store::Action;
use purgd_core::walker::DAY;

use crate::Options;
use crate::keys::{self, Drawn, Key, Keys, Listening};

const TICK: Duration = Duration::from_millis(85);
/// Wider than this, lines get hard to follow.
const WIDEST: usize = 100;
/// The most that names and paths take with something after them.
pub const NAME: usize = 36;
/// The most that failed or was left out that is worth a line of its own.
pub const FEW: usize = 3;
pub const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

#[derive(Clone)]
pub struct Span(pub Style, pub String);

pub type Line = Vec<Span>;

pub struct Screen {
    pub options: Options,
    /// Paths in here are shown with `~`.
    pub home: PathBuf,
    out: Box<dyn Write>,
    pub width: usize,
    height: usize,
    /// With colours and moving signs.
    pub is_fancy: bool,
    /// Not a pipe or a file, where lines can have any length.
    is_terminal: bool,
    /// Not a test.
    is_real: bool,
    pub can_ask: bool,
    /// The user pressed Ctrl+C.
    pub is_stopped: bool,
    /// Keys that a test presses.
    pub pressed: VecDeque<Key>,
    /// Like `Taken::drawn`, for when no keys are read.
    drawn: Drawn,
    /// Some of the output could not be written.
    pub is_broken: bool,
}

macro_rules! styles {
    ($($style:ident $code:literal $($name:ident)?,)*) => {
        /// One of the terminal's own colours, so that purgd follows the user's theme.
        #[derive(Clone, Copy)]
        pub enum Style {
            $($style,)*
        }

        impl Style {
            fn code(self) -> &'static str {
                match self {
                    $(Self::$style => $code,)*
                }
            }
        }

        $($(pub fn $name(text: impl Into<String>) -> Span {
            Span(Style::$style, text.into())
        })?)*
    };
}

// Labels are headings. Hints are green for a next step, yellow for what needs a look first,
// and red for mistakes and what can't be undone. The last three are for the button that Enter
// presses, in the colour of what it does.
styles! {
    Plain "" plain, Bold "1" bold, Dim "2" dim, Green "32" green, Yellow "33" yellow,
    Red "31" red, Next "1;32" next, Look "1;33" look_first, Alarm "1;31" alarm, Label "1;7" label, Button "1;7", Caution "1;7;33", Danger "1;7;31",
}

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

impl Span {
    pub fn width(&self) -> usize {
        width_of(&self.1)
    }

    /// Fills up with spaces, or shortens in the middle.
    pub fn left(self, width: usize) -> Self {
        let text = shorten(&self.1, width);
        let space = " ".repeat(width - width_of(&text));
        Self(self.0, text + &space)
    }

    /// All lists on a screen share this column. `lay_out` makes it as wide as its widest text.
    pub fn tab(self, most: usize) -> Self {
        Self(self.0, shorten(&self.1, most) + "\t")
    }

    pub fn right(self, width: usize) -> Self {
        let space = " ".repeat(width.saturating_sub(width_of(&self.1)));
        Self(self.0, space + &self.1).left(width)
    }
}

impl Screen {
    pub fn stdout() -> Self {
        let out = io::stdout();
        let is_terminal = out.is_terminal() && env::var_os("TERM").is_none_or(|t| t != "dumb");
        let has_colour = env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        let mut screen = Self::new(Box::new(out), 80, is_terminal && has_colour);
        screen.can_ask = is_terminal && io::stdin().is_terminal();
        (screen.is_terminal, screen.is_real) = (is_terminal, true);
        screen.measure();
        screen
    }

    pub fn new(out: Box<dyn Write>, columns: usize, is_fancy: bool) -> Self {
        Self {
            options: Options::default(),
            home: PathBuf::new(),
            out,
            width: columns.min(WIDEST),
            height: 24,
            is_fancy,
            is_terminal: is_fancy,
            is_real: false,
            can_ask: false,
            is_stopped: false,
            pressed: VecDeque::new(),
            drawn: Drawn::default(),
            is_broken: false,
        }
    }

    /// Windows can change their size at any time.
    fn measure(&mut self) {
        if !self.is_real || !self.is_terminal {
            return;
        }
        // Some terminals don't know their size.
        let size = rustix::termios::tcgetwinsize(io::stdout()).ok();
        if let Some(size) = size.filter(|size| size.ws_col > 0 && size.ws_row > 0) {
            self.width = usize::from(size.ws_col).min(WIDEST);
            self.height = size.ws_row.into();
        }
    }

    fn send(&mut self, text: &str) {
        let result = self.out.write_all(text.as_bytes());
        self.is_broken |= result.and_then(|()| self.out.flush()).is_err();
    }

    /// Normal output, which takes the place of the picture.
    fn write(&mut self, text: &str) {
        let mut taken = keys::taken();
        let codes = match taken.take() {
            Some(mut taken) => taken.give_back(),
            None => {
                // Nothing to protect from a signal, which must not wait for a full reader.
                drop(taken);
                self.drawn.remove()
            }
        };
        self.send(&(codes + text));
    }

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

    pub fn print(&mut self, line: impl Into<Line>) {
        self.print_all(vec![line.into()]);
    }

    pub fn print_all(&mut self, lines: Vec<Line>) {
        let lines = lines.into_iter();
        let lines = lines.flat_map(|line| self.fold(line, self.width));
        let text: String = lines
            .map(|line| self.paint(&line).trim_end().to_owned() + "\n")
            .collect();
        self.write(&text);
    }

    pub fn json(&mut self, value: &serde_json::Value) {
        self.write(&format!("{value:#}\n"));
    }

    fn paint(&self, line: &[Span]) -> String {
        let spans = line.iter().map(|Span(style, text)| {
            let mut text = printable(text);
            if self.is_fancy && matches!(style, Style::Label) {
                text = format!(" {text} ");
            }
            match style.code() {
                code if self.is_fancy && !code.is_empty() => format!("\x1b[{code}m{text}\x1b[0m"),
                _ => text,
            }
        });
        spans.collect()
    }

    pub fn inner(&self) -> usize {
        self.width.saturating_sub(4)
    }

    pub fn is_wide(&self) -> bool {
        self.width >= 90 || !self.is_terminal
    }

    /// If not, only what the question is about is shown.
    pub fn is_tall(&self) -> bool {
        self.height >= 24
    }

    /// If not, only the result stays on the screen, without what led to it.
    pub fn has_room_for_more(&self) -> bool {
        self.is_terminal && self.is_tall() && !self.options.quiet && !self.options.json
    }

    pub fn is_piped(&self) -> bool {
        !self.is_terminal
    }

    /// The most that a name takes, with `others` around it on the line.
    pub fn name(&self, others: usize) -> usize {
        match self.is_wide() {
            true => NAME,
            false => NAME.min(self.inner().saturating_sub(others)),
        }
    }

    /// Beside something that is `used` wide. Nothing if none of them fits.
    pub fn first_that_fits(&self, lines: &[Line], used: usize) -> Line {
        // A picture never uses the last column.
        let room = self.width.saturating_sub(used + 1);
        let fits = |line: &&Line| line.iter().map(Span::width).sum::<usize>() <= room;
        lines.iter().find(fits).cloned().unwrap_or_default()
    }

    /// Goes below the line if there is no room.
    pub fn beside(&self, mut line: Line, indent: usize, text: Span) -> Vec<Line> {
        if self.is_wide() {
            line.push(text);
            return vec![line];
        }
        if let Some(last) = line.last_mut() {
            last.1.truncate(last.1.trim_end().len());
        }
        vec![line, vec![plain(" ".repeat(indent)), text]]
    }

    pub fn fold(&self, mut line: Line, width: usize) -> Vec<Line> {
        // `paint` puts a space on both sides of a label.
        let labels = line.iter().filter(|span| matches!(span.0, Style::Label));
        let spaces = if self.is_fancy { 2 * labels.count() } else { 0 };
        let used = spaces + line.iter().map(Span::width).sum::<usize>();
        let Some(Span(style, text)) = line.pop_if(|_| self.is_terminal && used > width) else {
            return vec![line];
        };
        let space = text.len() - text.trim_start().len();
        let indent = used - width_of(&text) + space;
        if indent > 3 && indent + 16 > width {
            // Too little room beside the rest, so it goes below.
            let lines = wrap(&text, width.saturating_sub(3)).into_iter();
            let lines = lines.map(|text| vec![plain("   "), Span(style, text)]);
            let line = Some(line).filter(|line| line.iter().any(|span| !span.1.trim().is_empty()));
            return line.into_iter().chain(lines).collect();
        }
        let mut lines = wrap(&text, width.saturating_sub(indent)).into_iter();
        let first = lines.next().unwrap_or_default();
        line.push(Span(style, " ".repeat(space) + &first));
        let more = lines.map(|text| vec![plain(" ".repeat(indent)), Span(style, text)]);
        iter::once(line).chain(more).collect()
    }

    /// The end of a screen where there is a real next step: a few words and one command.
    pub fn hint(&self, title: Span, command: &str) -> Vec<Line> {
        match self.options.quiet {
            true => Vec::new(),
            false => self.next_step(title, command),
        }
    }

    fn next_step(&self, title: Span, command: &str) -> Vec<Line> {
        let bar = if self.is_fancy { "┃ " } else { "" };
        let bar = Span(title.0, bar.to_owned());
        let used = bar.width() + title.width() + 2 + width_of(command);
        let command = bold(command);
        // A picture never uses the last column.
        let lines = match self.is_terminal && used >= self.width {
            true => vec![vec![bar.clone(), title], vec![bar, command]],
            false => vec![vec![bar, title, plain("  "), command]],
        };
        [vec![Vec::new()], lines].concat()
    }

    pub fn advise(&mut self, title: Span, command: &str) {
        self.print_all(self.hint(title, command));
    }

    /// The end of an error, which says what to do with --quiet too.
    pub fn advise_fix(&mut self, title: &str, command: &str) {
        self.print_all(self.next_step(alarm(title), command));
    }

    /// The end of a screen where nothing is left to do.
    pub fn end(&mut self, line: impl Into<Line>) {
        if !self.options.quiet {
            self.print_all(vec![Vec::new(), line.into()]);
        }
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.print([yellow("!  "), plain(text)]);
    }

    /// Not among the output, which can be JSON.
    pub fn warn_aside(&mut self, text: &str) {
        self.remove_picture();
        let sign = match self.is_fancy && io::stderr().is_terminal() {
            true => "\x1b[33m!\x1b[0m  ",
            false => "!  ",
        };
        complain(sign, text);
    }

    /// The first ones, then how many `more` there are.
    pub fn few(&mut self, sign: &Span, texts: Vec<String>, more: &str) {
        let left = texts.len().saturating_sub(FEW);
        for text in texts.into_iter().take(FEW) {
            self.print([sign.clone(), plain(text)]);
        }
        if left > 0 {
            self.print([dim(format!("   {left} more {more}"))]);
        }
    }

    pub fn warn_unlogged(&mut self, results: &[Action]) {
        let missing = results.iter().filter_map(|action| {
            let (path, why) = (self.tidy(&action.path), action.unlogged.as_ref()?);
            Some(format!("{path}: done, but its log entry is missing. {why}"))
        });
        let missing = missing.collect();
        self.few(&yellow("!  "), missing, "without a log entry.");
    }

    /// The first line of the first part is a heading.
    pub fn show(&mut self, parts: &[Vec<Line>]) {
        self.print_all(self.lay_out(parts));
    }

    pub fn lay_out(&self, parts: &[Vec<Line>]) -> Vec<Line> {
        let start = if self.is_fancy { "  " } else { "" };
        let mut parts = parts.to_vec();
        let widest = column(&parts);
        let spans = parts.iter_mut().flatten().flatten();
        for span in spans.filter(|span| span.1.ends_with('\t')) {
            span.1.pop();
            *span = span.clone().left(widest);
        }
        let lines = parts
            .iter()
            .filter(|part| !part.is_empty())
            .flat_map(|part| {
                let lines = part
                    .iter()
                    .flat_map(|line| self.fold(line.clone(), self.inner()));
                let indent = |line: Line| [vec![plain(start)], line].concat();
                iter::once(Vec::new()).chain(lines.map(indent))
            });
        lines.collect()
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

    pub fn done(&mut self, text: impl Into<String>) {
        self.print([green("✓  "), plain(text)]);
    }

    pub fn tidy(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(inside) if inside.as_os_str().is_empty() => "~".to_owned(),
            Ok(inside) => format!("~/{}", inside.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// Without a window, paths are more useful whole.
    pub fn short(&self, path: &Path) -> String {
        let most = match self.is_wide() {
            _ if !self.is_terminal => usize::MAX,
            true => 47,
            false => self.inner().saturating_sub(16),
        };
        shorten(&self.tidy(path), most)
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

impl Drop for Screen {
    fn drop(&mut self) {
        self.remove_picture();
    }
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

/// How wide `lay_out` makes the column of `Span::tab`.
pub fn column(parts: &[Vec<Line>]) -> usize {
    let spans = parts.iter().flatten().flatten();
    let tabs = spans.filter(|span| span.1.ends_with('\t'));
    tabs.map(Span::width).max().unwrap_or(0) + 2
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

pub fn bar(part: u64, whole: u64, cells: usize) -> [Span; 2] {
    let full = (part as f64 / whole.max(1) as f64 * cells as f64).round() as usize;
    let full = full.clamp(usize::from(part > 0), cells);
    [green("━".repeat(full)), dim("─".repeat(cells - full))]
}

pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64 / 1000.0;
    let mut units = ["kB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    // Rounded up it would be a number with four digits.
    while value >= 999.5 {
        let Some(next) = units.next() else { break };
        (value, unit) = (value / 1000.0, next);
    }
    let digits = usize::from(matches!(unit, "GB" | "TB") && value < 99.95);
    format!("{value:.digits$} {unit}")
}

/// The first three, then how many more there are. `and` stands before the last.
pub fn names(all: &[String], and: &str) -> String {
    let mut texts = all.iter().take(3).cloned().collect::<Vec<_>>();
    if all.len() > 3 {
        texts.push(format!("{} more", all.len() - 3));
    }
    let last = texts.pop().unwrap_or_default();
    match texts.is_empty() {
        true => last,
        false => format!("{}{and}{last}", texts.join(", ")),
    }
}

pub fn count(number: usize, what: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {what}{end}")
}

/// Every line for stderr goes through here. The `sign` can have a colour.
pub fn complain(sign: &str, line: &str) {
    // If nobody can read it, the exit code still says it.
    let _ = writeln!(io::stderr(), "{sign}{}", printable(line));
}

/// File names can have codes in them that change what the terminal does or shows.
fn printable(text: &str) -> String {
    text.replace(is_code, "?")
}

pub fn is_code(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// At the end, for sentences.
pub fn cut(text: &str, width: usize) -> String {
    let text = printable(text);
    if width_of(&text) <= width {
        return text;
    }
    let dots = if width > 0 { "…" } else { "" };
    let start = take(text.chars(), width.saturating_sub(1));
    start.trim_end().to_owned() + dots
}

/// In the middle, as the end of a path says the most.
pub fn shorten(text: &str, width: usize) -> String {
    let text = printable(text);
    if width_of(&text) <= width {
        return text;
    }
    if let Some(path) = shorten_path(&text, width) {
        return path;
    }
    let room = width.saturating_sub(1);
    let start = take(text.chars(), room / 2);
    let end = take(text.chars().rev(), room - width_of(&start));
    let end: String = end.chars().rev().collect();
    let dots = if width > 0 { "…" } else { "" };
    format!("{start}{dots}{end}")
}

/// `None` if that isn't enough, or if it is no path.
fn shorten_path(text: &str, width: usize) -> Option<String> {
    let is_path = text.starts_with(['~', '/']);
    let parts: Vec<_> = text.split('/').collect();
    let paths = (2..parts.len()).rev().map(|kept| {
        let (start, end) = (&parts[..kept.div_ceil(2)], &parts[parts.len() - kept / 2..]);
        format!("{}/…/{}", start.join("/"), end.join("/"))
    });
    paths
        .into_iter()
        .find(|path| is_path && width_of(path) <= width)
}

/// All of a text that must not be shortened, whatever is in it.
pub fn split(text: &str, width: usize) -> Vec<String> {
    let text = printable(text);
    let (mut rest, mut lines) = (&*text, Vec::new());
    while !rest.is_empty() {
        // No character is wider than two.
        let line = take(rest.chars(), width.max(2));
        rest = &rest[line.len()..];
        lines.push(line);
    }
    lines
}

fn take(chars: impl Iterator<Item = char>, width: usize) -> String {
    let mut used = 0;
    let fits = |c: &char| {
        used += char_width(*c);
        used <= width
    };
    chars.take_while(fits).collect()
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

pub fn width_of(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Two for Chinese, Japanese, Korean and wide emoji, none for accents that go on the one before.
fn char_width(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f | 0x2e80..=0x303e | 0x3041..=0xa4cf | 0xac00..=0xd7a3 => 2,
        0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 => 2,
        0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1faff | 0x20000..=0x3fffd => 2,
        0x1f7e0..=0x1f7eb | 0x2b1b..=0x2b1c | 0x2b50 | 0x2b55 => 2,
        // Between these are signs that are narrow, such as the ✓ of purgd.
        0x2614..=0x2615 | 0x2648..=0x2653 | 0x267f | 0x2693 | 0x26a1 | 0x26aa..=0x26ab => 2,
        0x26bd..=0x26be | 0x26c4..=0x26c5 | 0x26ce | 0x26d4 | 0x26ea | 0x26f2..=0x26f3 => 2,
        0x26f5 | 0x26fa | 0x26fd | 0x2705 | 0x270a..=0x270b | 0x2728 | 0x274c | 0x274e => 2,
        0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27b0 | 0x27bf => 2,
        _ => 1,
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if width_of(line) + 1 + width_of(word) <= width => {
                line.extend([" ", word]);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

pub fn ago(time: i64) -> String {
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    match (now.as_secs() as i64 - time) / DAY {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_owned(),
        days @ 14..=59 => format!("{} weeks ago", days / 7),
        days @ 60..=729 => format!("{} months ago", days / 30),
        days => format!("{} years ago", days / 365),
    }
}
