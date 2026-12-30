//! What stands out below the rest: the next step, warnings, and that something is done.

use std::io::{self, IsTerminal};

use purgd_core::store::Action;

use super::{FEW, Line, Screen, Span, Style};
use super::{alarm, bold, complain, dim, green, plain, width_of_line, yellow};
use crate::text::{count, size, width_of};

impl Screen {
    /// The end of a screen where there is a real next step: a few words and one command.
    fn hint(&self, title: Span, command: &str) -> Vec<Line> {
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

    pub fn done(&mut self, text: impl Into<String>) {
        self.print([green("✓  "), plain(text)]);
    }
}
