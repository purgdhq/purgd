//! What purgd does before its result, as one list. It only grows, so that no line ever moves.

use std::mem;

use purgd_core::engine::{Engine, Failure};

use crate::screen::{Line, Screen, Span, bar, dim, green, plain, size};

/// Wide enough for the longest name and a gap.
const NAME: usize = 27;

#[derive(Default)]
pub struct Steps(Vec<Step>);

pub struct Step {
    state: State,
    name: &'static str,
    /// The same with less and less in it. The first one that fits is shown.
    details: Vec<Line>,
}

#[derive(PartialEq)]
enum State {
    Done,
    Now,
    Later,
}

impl Step {
    pub fn done(name: &'static str, details: Vec<Line>) -> Self {
        Self {
            state: State::Done,
            name,
            details,
        }
    }

    pub fn now(name: &'static str, details: Vec<Line>) -> Self {
        Self {
            state: State::Now,
            name,
            details,
        }
    }

    pub fn later(name: &'static str) -> Self {
        Self {
            state: State::Later,
            name,
            details: Vec::new(),
        }
    }

    fn line(&self, sign: &Span, screen: &Screen) -> Line {
        let (sign, name) = match self.state {
            State::Done => (green("✓"), plain(self.name)),
            State::Now => (sign.clone(), plain(self.name)),
            State::Later => (dim("·"), dim(self.name)),
        };
        // A picture never uses the last column.
        let room = screen.width.saturating_sub(3 + NAME + 1);
        let fits = |line: &&Line| line.iter().map(Span::width).sum::<usize>() <= room;
        let detail = self.details.iter().find(fits).cloned();
        let start = vec![sign.left(3), name.left(NAME)];
        [start, detail.unwrap_or_default()].concat()
    }
}

impl Steps {
    /// Adds what `steps` returns to the list, and shows it while the work goes on.
    pub fn run<T: Send>(
        &mut self,
        engine: &Engine,
        screen: &mut Screen,
        steps: &dyn Fn() -> Vec<Step>,
        work: impl FnOnce() -> Result<T, Failure> + Send,
    ) -> Result<T, Failure> {
        let before = mem::take(&mut self.0);
        let picture = |sign: Span, screen: &Screen| {
            let new = steps();
            let all = || before.iter().chain(&new);
            let mut lines = vec![Vec::new()];
            lines.extend(all().map(|step| step.line(&sign, screen)));
            if all().any(|step| step.state != State::Done) {
                lines.extend([Vec::new(), vec![dim("   Ctrl+C stops it.")]]);
            }
            lines
        };
        let result = screen.during(&engine.stop, &picture, work);
        self.0 = before;
        self.0.extend(steps());
        result
    }
}

/// Makes the steps stay above the result. Returns whether they do: not if only the result is
/// wanted, and not in a low window, which needs its lines for the result.
pub fn keep(screen: &mut Screen) -> bool {
    let options = &screen.options;
    let is_kept = screen.is_fancy && screen.is_tall() && !options.quiet && !options.json;
    if is_kept {
        screen.keep_picture();
    }
    is_kept
}

/// How far a step is. Numbers keep their width, so that what is beside them stays in its place.
pub fn progress(percent: u64, bytes: u64, all: u64, files: Option<&str>) -> Vec<Line> {
    let percent_text = plain(format!("{percent:>2}%"));
    let sizes = format!("  {:>7} of {}", size(bytes), size(all));
    let everything = match files {
        Some(files) => format!("{sizes}, {files:>6} files"),
        None => sizes.clone(),
    };
    let with_bar = |cells| {
        let mut line = bar(percent, 100, cells).to_vec();
        line.extend([plain("  "), percent_text.clone(), dim(&everything)]);
        line
    };
    vec![
        with_bar(26),
        with_bar(10),
        vec![percent_text.clone(), dim(&everything)],
        vec![percent_text.clone(), dim(sizes)],
        vec![percent_text],
    ]
}
