//! A list with keys on the screen: as many rows as there is room for, and what is around them.

use super::rows::{Columns, Row};
use super::{Line, Screen, Span, plain, yellow};
use crate::outline::Outline;

pub struct Table<'t> {
    /// Above the list, down to its titles.
    pub head: Vec<Line>,
    pub columns: &'t Columns,
    /// Below the list, about the row that the user is on.
    pub about: Line,
    /// Why a key did nothing, in place of that.
    pub notice: Option<String>,
    /// What has no row, after the last one.
    pub rest: Option<Line>,
    /// The keys, and what else is below.
    pub below: Vec<Line>,
}

impl Table<'_> {
    /// A `sign` shows that something happens to the row that the user is on.
    pub fn lines<T>(
        self,
        outline: &Outline<T>,
        row: &dyn Fn(usize) -> Row,
        sign: Option<Span>,
        screen: &Screen,
    ) -> Vec<Line> {
        let mut about = match self.notice {
            Some(notice) => vec![yellow("!  "), plain(notice)],
            None => self.about,
        };
        if let Some(sign) = sign {
            about.splice(..1, [sign, plain("  ")]);
        }
        let end = [vec![Vec::new(), about], self.below].concat();
        let (rows, at) = (outline.rows(), outline.at());
        let all = rows.len() + usize::from(self.rest.is_some());
        // The line of the rest belongs to the last row.
        let last = if at + 1 == rows.len() { all - 1 } else { at };
        let shown = screen.shown(last, all, self.head.len() + end.len());
        let lines = shown.rows.clone().map(|place| match rows.get(place) {
            Some(i) => self.columns.row(place == at, row(*i)),
            None => self.rest.clone().unwrap_or_default(),
        });
        let lines = shown.with_arrows(lines.collect(), self.columns.edge());
        [self.head, lines, end].concat()
    }
}
