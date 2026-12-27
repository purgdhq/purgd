//! Drawing in the terminal, or plain text without colours or moving signs.

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::ops::Range;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use std::{env, iter, mem, thread};

use purgd_core::store::Action;

use crate::Options;
use crate::keys::{Key, Keys};

/// Time between two pictures of a moving sign.
const TICK: Duration = Duration::from_millis(85);
/// Wider than this, lines get hard to follow.
const WIDEST: usize = 100;
/// The most that names and paths take with something after them.
pub const NAME: usize = 36;
/// Narrower than this, all is plain text.
const NARROWEST: usize = 60;
const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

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
    /// Draws colours and moving signs.
    pub is_fancy: bool,
    /// Somebody can answer questions here.
    pub can_ask: bool,
    /// Keys that a test presses.
    pub pressed: VecDeque<Key>,
    /// How many lines are drawn that the next picture replaces.
    live: usize,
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

// Labels are headings. Hints are green for a next step, yellow for what needs a look
// first, and red for mistakes and what can't be undone. The last three are for the button that Enter presses, in the
// colour of what it does.
styles! {
    Plain "" plain, Bold "1" bold, Dim "2" dim, Green "32" green, Yellow "33" yellow,
    Red "31" red, Next "1;32" next, Look "1;33" look_first, Alarm "1;31" alarm, Label "1;7" label, Button "1;7", Caution "1;7;33", Danger "1;7;31",
}

/// A list where the user ticks entries, with buttons.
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

    /// The column that all lists on a screen share. `lay_out` makes it as wide as the
    /// widest text in it.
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
        if is_terminal {
            screen.measure();
        }
        screen
    }

    pub fn new(out: Box<dyn Write>, columns: usize, is_fancy: bool) -> Self {
        Self {
            options: Options::default(),
            home: PathBuf::new(),
            out,
            width: columns.min(WIDEST),
            height: 24,
            is_fancy: is_fancy && columns >= NARROWEST,
            can_ask: false,
            pressed: VecDeque::new(),
            live: 0,
            is_broken: false,
        }
    }

    /// Windows can change their size while a question is open.
    fn measure(&mut self) {
        // Some terminals don't know their size.
        let size = rustix::termios::tcgetwinsize(io::stdout()).ok();
        if let Some(size) = size.filter(|size| size.ws_col > 0 && size.ws_row > 0) {
            self.width = usize::from(size.ws_col).min(WIDEST);
            self.height = size.ws_row.into();
            self.is_fancy &= self.width >= NARROWEST;
        }
    }

    fn write(&mut self, text: &str) {
        let result = self.out.write_all(text.as_bytes());
        self.is_broken |= result.and_then(|()| self.out.flush()).is_err();
    }

    pub fn print(&mut self, line: impl Into<Line>) {
        for line in self.fold(line.into(), self.width) {
            let text = self.paint(&line);
            self.write(&(text.trim_end().to_owned() + "\n"));
        }
    }

    pub fn print_all(&mut self, lines: Vec<Line>) {
        lines.into_iter().for_each(|line| self.print(line));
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

    /// How much fits next to each other in a part.
    pub fn inner(&self) -> usize {
        self.width - 4
    }

    /// Whether there is room for paths beside names, and for bars.
    pub fn is_wide(&self) -> bool {
        self.width >= 90 || !self.is_fancy
    }

    /// Adds a text to a line, or below it if there is no room.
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

    /// Breaks the last text of a line that is too long, and goes on below its start.
    pub fn fold(&self, mut line: Line, width: usize) -> Vec<Line> {
        let used: usize = line.iter().map(Span::width).sum();
        let Some(Span(style, text)) = line.pop_if(|_| self.is_fancy && used > width) else {
            return vec![line];
        };
        let space = text.len() - text.trim_start().len();
        let indent = used - width_of(&text) + space;
        let mut lines = wrap(&text, width.saturating_sub(indent)).into_iter();
        let first = lines.next().unwrap_or_default();
        line.push(Span(style, " ".repeat(space) + &first));
        let more = lines.map(|text| vec![plain(" ".repeat(indent)), Span(style, text)]);
        iter::once(line).chain(more).collect()
    }

    /// The end of a screen: what to do next, with one command. The bar has the colour of
    /// the title.
    pub fn hint(&self, title: Span, command: &str, text: &str) -> Vec<Line> {
        if self.options.quiet {
            return Vec::new();
        }
        let bar = if self.is_fancy { "┃ " } else { "" };
        let text = match text.split_once(". ") {
            Some((first, _)) if !self.is_wide() => format!("   {first}."),
            _ => format!("   {text}"),
        };
        let bar = Span(title.0, bar.to_owned());
        let command = vec![bar.clone(), bold(command), dim(text)];
        vec![Vec::new(), vec![bar, title], command]
    }

    pub fn advise(&mut self, title: Span, command: &str, text: &str) {
        self.print_all(self.hint(title, command, text));
    }

    /// The hint where nothing else is left to do.
    pub fn suggest_scan(&mut self, title: &str) {
        self.advise(next(title), "purgd scan", "See what can go.");
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.print([yellow("!  "), plain(text)]);
    }

    /// Says which of these were done, but are not in the log.
    pub fn warn_unlogged(&mut self, results: &[Action]) {
        for action in results {
            if let Some(why) = &action.unlogged {
                let path = self.tidy(&action.path);
                self.warn(format!("{path}: done, but its log entry is missing. {why}"));
            }
        }
    }

    /// Shows parts with an empty line before each. The first line of the first part is
    /// a heading.
    pub fn show(&mut self, parts: &[Vec<Line>]) {
        self.print_all(self.lay_out(parts));
    }

    pub fn lay_out(&self, parts: &[Vec<Line>]) -> Vec<Line> {
        let start = if self.is_fancy { "  " } else { "" };
        let mut parts = parts.to_vec();
        let spans = parts.iter_mut().flatten().flatten();
        let mut tabs: Vec<_> = spans.filter(|span| span.1.ends_with('\t')).collect();
        let widest = tabs.iter().map(|span| span.width()).max().unwrap_or(0) + 2;
        for span in &mut tabs {
            span.1.pop();
            **span = span.clone().left(widest);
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

    /// Shows a picture that changes with each key, until `press` returns something.
    /// `None` if the user wants out. The picture stays until the next one is drawn.
    pub fn ask<S, T>(
        &mut self,
        state: &mut S,
        picture: &dyn Fn(&S, &Self) -> Vec<Line>,
        press: &dyn Fn(&mut S, Key) -> Option<T>,
    ) -> Option<T> {
        let keys = Keys::open();
        loop {
            if self.pressed.is_empty() && keys.is_some() {
                self.measure();
            }
            self.draw(&picture(state, self));
            let key = match (self.pressed.pop_front(), &keys) {
                (None, Some(keys)) => keys.next(None),
                (key, _) => key.or(Some(Key::Interrupt)),
            };
            if let Some(Key::Escape | Key::Interrupt | Key::Char('q')) = key {
                return None;
            }
            if let Some(answer) = key.and_then(|key| press(state, key)) {
                return Some(answer);
            }
        }
    }

    /// Asks with buttons, and takes the question away. Returns the one that was pressed.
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
        let answer = self.ask(&mut at, &picture, &press);
        self.draw(&[]);
        self.print([]);
        answer
    }

    /// A question, and its buttons with the one that Enter presses marked.
    pub fn with_buttons(
        &self,
        question: &[Span],
        buttons: &[(Style, &str)],
        at: usize,
    ) -> Vec<Line> {
        let buttons = buttons.iter().enumerate().flat_map(|(i, (style, text))| {
            let button = match i == at {
                true => Span(*style, format!("[ {text} ]")),
                false => plain(format!("  {text}  ")),
            };
            [plain("  "), button]
        });
        let line = [&[bold("◉ ")], question].concat();
        match self.is_wide() {
            true => vec![line.into_iter().chain(buttons).collect()],
            false => vec![line, buttons.collect()],
        }
    }

    /// Which part of a list to show, if each entry has `tall` lines and what is around
    /// the list `others`.
    pub fn window(&self, pick: &Pick, others: usize, tall: usize) -> Range<usize> {
        let length = pick.is_on.len();
        let Some(at) = pick.at else {
            return 0..length;
        };
        let room = self.height.saturating_sub(others + 1) / tall;
        let room = room.max(1).min(length);
        let start = at.saturating_sub(room / 2).min(length - room);
        start..start + room
    }

    pub fn done(&mut self, text: impl Into<String>) {
        self.print([green("✓ "), plain(text)]);
    }

    /// A path as people write it.
    pub fn tidy(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(inside) if inside.as_os_str().is_empty() => "~".to_owned(),
            Ok(inside) => format!("~/{}", inside.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// A path that goes next to something else. Without a window, paths are more useful
    /// whole.
    pub fn short(&self, path: &Path) -> String {
        let most = match self.is_wide() {
            true if !self.is_fancy => usize::MAX,
            true => 47,
            false => self.inner() - 16,
        };
        shorten(&self.tidy(path), most)
    }

    pub fn working<T: Send>(
        &mut self,
        stop: &AtomicBool,
        name: &str,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        let picture = |spinner: &str| vec![vec![green(spinner), plain(format!(" {name}"))]];
        self.during(stop, &picture, work)
    }

    /// Shows a moving picture while something is done. Ctrl+C sets `stop`.
    pub fn during<T: Send>(
        &mut self,
        stop: &AtomicBool,
        picture: &dyn Fn(&str) -> Vec<Line>,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        if !self.is_fancy {
            return work();
        }
        let keys = Keys::open();
        thread::scope(|scope| {
            let worker = scope.spawn(work);
            for spinner in SPINNER.iter().cycle() {
                if worker.is_finished() {
                    break;
                }
                self.draw(&picture(spinner));
                match &keys {
                    Some(keys) if keys.next(Some(TICK)) == Some(Key::Interrupt) => {
                        stop.store(true, Ordering::Relaxed);
                    }
                    Some(_) => {}
                    None => thread::sleep(TICK),
                }
            }
            self.draw(&[]);
            worker.join().unwrap_or_else(|panic| resume_unwind(panic))
        })
    }

    /// Replaces the last picture, in one go so that it doesn't flicker.
    pub fn draw(&mut self, lines: &[Line]) {
        // What is above the window can't be replaced.
        let lines = &lines[lines.len().saturating_sub(self.height - 1)..];
        let up = "\x1b[A".repeat(mem::replace(&mut self.live, lines.len()));
        let lines = lines
            .iter()
            .map(|line| self.paint(&clip(line, self.width - 1)) + "\n");
        let text = format!("{up}\r\x1b[J{}", lines.collect::<String>());
        self.write(&text);
    }
}

/// Moves between buttons. Returns whether one was pressed.
pub fn turn(at: &mut usize, buttons: usize, key: Key) -> bool {
    match key {
        Key::Left => *at = at.saturating_sub(1),
        Key::Right => *at = (*at + 1).min(buttons - 1),
        Key::Char('\t') => *at = (*at + 1) % buttons,
        _ => {}
    }
    key == Key::Enter
}

/// A bar where `part` of `whole` is filled.
pub fn bar(part: u64, whole: u64, cells: usize) -> [Span; 2] {
    let full = (part as f64 / whole.max(1) as f64 * cells as f64).round() as usize;
    let full = full.clamp(usize::from(part > 0), cells);
    [green("━".repeat(full)), dim("━".repeat(cells - full))]
}

/// `6.8 GB`, `412 GB` or `255 MB`.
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

/// `1 item`, `12 items`.
pub fn count(number: usize, what: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {what}{end}")
}

/// File names can have codes in them that change what the terminal does or shows.
fn printable(text: &str) -> String {
    let is_hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.replace(is_hidden, "?")
}

/// Takes `…` for what is left out in the middle, as the end of a path says the most.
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

/// Leaves out whole folders in the middle. `None` if that isn't enough, or if it is no path.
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

/// How many columns terminals give a character: two for Chinese, Japanese, Korean and
/// emoji, none for accents that go on the one before.
fn char_width(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f | 0x2e80..=0x303e | 0x3041..=0xa4cf | 0xac00..=0xd7a3 => 2,
        0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 => 2,
        0x1f300..=0x1f64f | 0x1f680..=0x1f6ff | 0x1f900..=0x1faff | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

/// Breaks a text into lines at spaces.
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

/// How long ago, as people say it.
pub fn ago(time: i64) -> String {
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    match (now.as_secs() as i64 - time) / (24 * 60 * 60) {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        days @ 2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_owned(),
        days @ 14..=59 => format!("{} weeks ago", days / 7),
        days @ 60..=729 => format!("{} months ago", days / 30),
        days => format!("{} years ago", days / 365),
    }
}

/// For a command that people can paste.
pub fn quote(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "-_./:~+@,".contains(c);
    match text.chars().all(is_plain) {
        true => text.to_owned(),
        false => format!("'{}'", text.replace('\'', "'\\''")),
    }
}
