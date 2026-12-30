//! What purgd writes: styles, lines, and how they fit the window.

pub mod picture;
pub mod rows;

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::{env, iter};

use purgd_core::store::Action;

use crate::Options;
use crate::keys::{self, Drawn, Key};
use crate::text::{count, printable, shorten, size, width_of, wrap};

/// Wider than this, lines get hard to follow.
const WIDEST: usize = 100;
/// The most that names and paths take with something after them.
pub const NAME: usize = 36;
/// The most that failed or was left out that is worth a line of its own.
pub const FEW: usize = 3;

#[derive(Clone)]
pub struct Span(pub Style, pub String);

pub type Line = Vec<Span>;

/// Without the spaces that `paint` puts around a label.
pub fn width_of_line(line: &[Span]) -> usize {
    line.iter().map(Span::width).sum()
}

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
// and red for mistakes and what can't be undone. The last two are for the button that Enter
// presses.
styles! {
    Plain "" plain, Bold "1" bold, Dim "2" dim, Green "32" green, Yellow "33" yellow,
    Red "31" red, Next "1;32" next, Look "1;33" look_first, Alarm "1;31" alarm, Label "1;7" label, Button "1;7", Danger "1;7;31",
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
        self.is_terminal && self.height >= 16 && !self.options.quiet && !self.options.json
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
        let fits = |line: &&Line| width_of_line(line) <= room;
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
        let used = spaces + width_of_line(&line);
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
        self.with_command(title.0, &[title], "  ", command)
    }

    /// Below the title if there is no room beside it.
    fn with_command(&self, shade: Style, title: &[Span], gap: &str, command: &str) -> Vec<Line> {
        let bar = Span(shade, if self.is_fancy { "┃ " } else { "" }.to_owned());
        let start = [std::slice::from_ref(&bar), title].concat();
        let used = width_of_line(&start) + gap.len() + width_of(command);
        let command = bold(command);
        // A picture never uses the last column.
        match self.is_terminal && used >= self.width {
            true => vec![Vec::new(), start, vec![bar, command]],
            false => vec![Vec::new(), [start, vec![plain(gap), command]].concat()],
        }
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
            self.print([dim(format!("   {} {more}", count(left, "more item")))]);
        }
    }

    pub fn warn_unlogged<'a>(&mut self, results: impl IntoIterator<Item = &'a Action>) {
        let missing = results.into_iter().filter_map(|action| {
            let (path, why) = (self.tidy(&action.path), action.unlogged.as_ref()?);
            Some(format!("{path}: done, but its log entry is missing. {why}"))
        });
        let missing = missing.collect();
        self.few(&yellow("!  "), missing, "without a log entry.");
    }

    /// The end of a screen where so much can be free again. `next` or `look_first` is its colour.
    pub fn advise_free(&mut self, shade: fn(String) -> Span, bytes: u64, command: &str) {
        let title = [plain("You can free "), shade(size(bytes)), plain(" with")];
        self.advise_with(shade, &title, command);
    }

    /// As one sentence that ends with the command.
    pub fn advise_with(&mut self, shade: fn(String) -> Span, title: &[Span], command: &str) {
        if !self.options.quiet {
            let Span(shade, _) = shade(String::new());
            self.print_all(self.with_command(shade, title, " ", command));
        }
    }

    /// The first line of the first part is a heading.
    pub fn show(&mut self, parts: &[Vec<Line>]) {
        self.print_all(self.lay_out(parts));
    }

    pub fn lay_out(&self, parts: &[Vec<Line>]) -> Vec<Line> {
        self.lay_out_at(if self.is_fancy { "  " } else { "" }, parts)
    }

    /// Headings at the very left, with what belongs to them three cells in.
    pub fn sections(&self, parts: &[Vec<Line>]) -> Vec<Line> {
        self.lay_out_at("", parts)
    }

    /// In line with a list and what is above it.
    pub fn page(&self, parts: &[Vec<Line>]) -> Vec<Line> {
        self.lay_out_at("   ", parts)
    }

    fn lay_out_at(&self, start: &str, parts: &[Vec<Line>]) -> Vec<Line> {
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

    /// "Desktop/a.txt", where the home is clear.
    pub fn in_home(&self, path: &Path) -> String {
        let path = self.tidy(path);
        path.strip_prefix("~/").map(str::to_owned).unwrap_or(path)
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
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.remove_picture();
    }
}

/// How wide `lay_out` makes the column of `Span::tab`.
fn column(parts: &[Vec<Line>]) -> usize {
    let spans = parts.iter().flatten().flatten();
    let tabs = spans.filter(|span| span.1.ends_with('\t'));
    tabs.map(Span::width).max().unwrap_or(0) + 2
}

pub fn bar(part: u64, whole: u64, cells: usize) -> [Span; 2] {
    let full = (part as f64 / whole.max(1) as f64 * cells as f64).round() as usize;
    let full = full.clamp(usize::from(part > 0), cells);
    [green("━".repeat(full)), dim("─".repeat(cells - full))]
}

/// Every line for stderr goes through here. The `sign` can have a colour.
pub fn complain(sign: &str, line: &str) {
    // If nobody can read it, the exit code still says it.
    let _ = writeln!(io::stderr(), "{sign}{}", printable(line));
}
