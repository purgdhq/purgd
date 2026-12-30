//! What is on the screen: the list with its keys, one item, or the question.

use super::tree::Tick;
use super::{List, View};
use crate::card::card;
use crate::scan::beside_scan;
use crate::screen::{FEW, Line, Screen, Span, dim, label, plain, width_of_line, yellow};

impl List<'_> {
    pub(super) fn picture(&self, screen: &Screen) -> Vec<Line> {
        match &self.view {
            View::List => self.page(None, self.keys(screen), screen),
            View::Card(details) => {
                let i = self.here();
                let name = self.title_of(i, screen);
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
                        card(&name, group, self.tree.finding(i), details, screen)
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

    /// The lines that stay when the list goes.
    pub(super) fn head(&self, screen: &Screen) -> Vec<Line> {
        let mut head = self.head[..self.head.len().min(2)].to_vec();
        if let Some(line) = head.get_mut(1).filter(|_| self.is_plan) {
            let used = width_of_line(line);
            line.extend(screen.first_that_fits(&[vec![dim("  r scans again")]], used));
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
        let (rows, columns) = (self.tree.rows(), self.columns(screen));
        let going = self.tree.going_inside();
        let mut lines = self.head_with_trash(screen);
        match screen.is_tall() {
            true => lines.extend(self.head.iter().skip(2).cloned()),
            false => lines.truncate(2),
        }
        let titles = columns.titles(self.title, self.last_title(), self.sorted_by());
        lines.extend([Vec::new(), titles]);
        let mut about = self.about(self.here(), &going, screen);
        if self.has_no_tick {
            about = vec![
                yellow("!  "),
                plain("This can't be ticked. Enter says why."),
            ];
        }
        if let Some(sign) = sign {
            about.splice(..1, [sign, plain("  ")]);
        }
        let mut notes = self.notes(screen);
        if !notes.is_empty() {
            notes.insert(0, Vec::new());
        }
        let end = [vec![Vec::new(), about], notes, below].concat();
        let rest = self.rest(screen);
        let all = rows.len() + usize::from(rest.is_some());
        // The last line belongs to the last row.
        let at = if self.at + 1 == rows.len() {
            all - 1
        } else {
            self.at
        };
        let shown = screen.shown(at, all, lines.len() + end.len());
        let numbers = shown.rows.clone();
        // One more than there are items is the line of the rest.
        let rows = numbers.map(|place| match rows.get(place) {
            Some(i) => self.row(*i, place == self.at, &going, &columns, screen),
            None => rest.clone().unwrap_or_default(),
        });
        let rows = shown.with_arrows(rows.collect(), columns.edge());
        [lines, rows, end].concat()
    }

    pub(super) fn keys(&self, screen: &Screen) -> Vec<Line> {
        let step = self
            .is_ticked()
            .then(|| format!("c {} {}", self.verb(), self.ticked()));
        let mut nodes = self.tree.rows().iter().map(|i| self.tree.node(*i));
        let opens = if nodes.any(|node| node.opens) {
            " → opens,"
        } else {
            ""
        };
        let sorts = if self.tree.top().len() > 1 {
            " s sorts,"
        } else {
            ""
        };
        let keys = format!("↑↓ move,{opens} Space ticks, Enter explains,{sorts} q leaves");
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
