//! What is on the screen: the list with its keys, one item, or the question.

use super::tree::Tick;
use super::{List, View};
use crate::card::{card, fact, sentence};
use crate::scan::beside_scan;
use crate::screen::table::Table;
use crate::screen::{FEW, Line, Screen, Span, label, plain, width_of_line, yellow};

impl List<'_> {
    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        match &self.view {
            View::List => self.page(None, self.keys(screen), screen),
            View::Card(details) => {
                let i = self.here();
                let name = self.name(i);
                let going = self.tree.going_inside();
                let keys = match self.tree.tick(i, &going) {
                    _ if details.is_err() => "Esc goes back, q leaves",
                    Tick::All => "Space unticks it, Esc goes back, q leaves",
                    _ if !self.tree.to_tick(i).is_empty() => {
                        "Space ticks it, Esc goes back, q leaves"
                    }
                    _ => "Esc goes back, q leaves",
                };
                let parts = match details {
                    Ok(details) => {
                        let group = self.tree.group(i);
                        let mut parts =
                            card(&name, group, self.tree.finding(i), details, true, screen);
                        let stayed = self.why_stayed(i).map(sentence);
                        parts[1].extend(stayed.map(|why| fact("Why it stayed", why)));
                        parts
                    }
                    Err(why) => {
                        let why = format!("{} {}", why.error, why.next);
                        vec![
                            vec![vec![label(name)]],
                            vec![vec![yellow("!  "), plain(why)]],
                        ]
                    }
                };
                let card = screen.page(&parts);
                let gap = vec![Vec::new()];
                [self.head(screen), card, gap, screen.about_keys(keys)].concat()
            }
            View::Question(plan) => self.question(plan, screen),
        }
    }

    /// The lines that stay when the list goes. Often none.
    pub(super) fn start(&self) -> &[Line] {
        &self.head[..self.head.len().min(2)]
    }

    /// The same, while keys work.
    pub(super) fn head(&self, screen: &Screen) -> Vec<Line> {
        let mut head = self.start().to_vec();
        if let Some(line) = head.get_mut(1).filter(|_| self.is_plan) {
            let used = width_of_line(line);
            line.extend(screen.first_that_fits(&[vec![plain(" r scans again")]], used));
        }
        head
    }

    /// The first lines, with the Trash beside the scan or below it.
    fn head_with_trash(&self, screen: &Screen) -> Vec<Line> {
        let mut head = self.head(screen);
        if let Some(trash) = &self.trash
            && let Some(scan) = head.pop()
        {
            head.extend(beside_scan(scan, trash, screen));
        }
        head
    }

    /// The list, with what is `below` it. A `sign` shows that something happens to the row that the
    /// user is on.
    pub(super) fn page(&self, sign: Option<Span>, below: Vec<Line>, screen: &Screen) -> Vec<Line> {
        let (columns, going) = (self.columns(screen), self.tree.going_inside());
        let mut lines = self.head_with_trash(screen);
        match screen.is_tall() {
            true => lines.extend(self.head.iter().skip(2).cloned()),
            false => lines.truncate(2),
        }
        let titles = columns.titles(self.title, self.last_title, self.sorted_by());
        lines.extend(self.rounds.above(screen));
        lines.push(titles);
        let mut notes = self.notes(screen);
        if !notes.is_empty() {
            notes.insert(0, Vec::new());
        }
        let table = Table {
            head: lines,
            about: self.about(self.here(), &going, screen),
            notice: self.notice.map(str::to_owned),
            below: [notes, below].concat(),
            columns: &columns,
        };
        let row = |i| self.row(i, &going, &columns, screen);
        table.lines(&self.tree.nodes, &row, sign, screen)
    }

    pub(super) fn keys(&self, screen: &Screen) -> Vec<Line> {
        let step = self
            .is_ticked()
            .then(|| format!("c {} {}", self.verb(), self.ticked()));
        let keys = self.tree.nodes.about_keys("Enter explains");
        screen.below_list(&keys, step)
    }

    /// What stays although it was ticked, or can't be opened, with an empty line after it.
    pub(super) fn notes(&self, screen: &Screen) -> Vec<Line> {
        let notes = self.refused.iter().take(FEW).map(|(path, why)| {
            let text = format!("{} stays. {why}", screen.tidy(path));
            vec![yellow("!  "), plain(text)]
        });
        let width = screen.width.saturating_sub(1);
        let mut lines: Vec<_> = notes.flat_map(|line| screen.fold(line, width)).collect();
        if !lines.is_empty() {
            lines.push(Vec::new());
        }
        lines
    }
}
