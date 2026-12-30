//! The rows of the list, and the line below it about the one that the user is on.

use std::collections::HashMap;

use purgd_core::engine::Group;

use super::List;
use super::tree::{Tick, What};
use crate::scan::SMALL;
use crate::screen::rows::{Columns, GAP, Place};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, red, yellow};
use crate::text::{count, size, width_of};

impl List<'_> {
    /// Of a row. In one folder, items are called by where they are.
    pub(super) fn name(&self, i: usize) -> String {
        let finding = self.tree.finding(i);
        let node = self.tree.node(i);
        if let What::Part(part) = &node.what {
            return part.name.clone();
        }
        let path = finding.path.strip_prefix(&self.tree.found.folder);
        match path {
            Ok(path) if self.is_folder && !path.as_os_str().is_empty() => {
                path.display().to_string()
            }
            _ if self.is_folder => {
                let name = finding.path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            // Every byte was compared.
            _ if node.was_seen => finding.exact_name().to_owned(),
            _ => finding.entry.name.clone(),
        }
    }

    pub(super) fn columns(&self, screen: &Screen) -> Columns {
        let items = self.tree.top().iter();
        let widest = items.map(|i| width_of(&self.name(*i))).max();
        Columns::new(widest.unwrap_or(0), screen)
    }

    pub(super) fn row(
        &self,
        i: usize,
        is_here: bool,
        going: &HashMap<usize, u64>,
        columns: &Columns,
    ) -> Line {
        let (finding, node) = (self.tree.finding(i), self.tree.node(i));
        let mark = self.mark(i, is_here, self.tree.tick(i, going));
        let place = Place {
            depth: node.depth,
            is_open: node.is_open,
        };
        let (bytes, time) = (finding.freed, Some(finding.newest));
        columns.row(is_here, mark, bytes, place, &self.name(i), time)
    }

    /// Green only ever means safe, and red that it can't be ticked. What purgd doesn't know has no
    /// box until the user is there.
    fn mark(&self, i: usize, is_here: bool, tick: Tick) -> Span {
        let group = self.tree.item(i).group;
        let on = match group {
            Group::Safe => green,
            Group::Review => yellow,
            _ => bold,
        };
        match tick {
            Tick::All => on("[✓]"),
            Tick::Some => on("[-]"),
            Tick::None if !self.tree.can_tick(i) => red(" ● "),
            Tick::None if group == Group::Review => yellow("[!]"),
            Tick::None if is_here || self.tree.is_offered(i) => dim("[ ]"),
            Tick::None => plain(""),
        }
    }

    /// What all the others add up to that are too small for a row.
    pub(super) fn rest(&self, screen: &Screen) -> Option<Line> {
        let rest = self.rest.filter(|rest| rest.bytes >= SMALL)?;
        let bytes = size(rest.bytes);
        let bytes = match screen.is_piped() {
            true => plain(bytes),
            false => dim(bytes),
        };
        Some(vec![
            plain(" ".repeat(6)),
            bytes.right(8),
            plain(GAP),
            dim(format!("{} smaller", rest.items)),
        ])
    }

    /// Where it is, and what else there is to know.
    pub(super) fn about(&self, i: usize, going: &HashMap<usize, u64>, screen: &Screen) -> Line {
        let (finding, node) = (self.tree.finding(i), self.tree.node(i));
        // There the row only has a path.
        let what = match self.is_folder && self.tree.is_offered(i) {
            true => format!("{}, ", self.tree.item(i).finding.entry.name),
            false => String::new(),
        };
        let is_locked = match &node.what {
            What::Item(item) => self.tree.report.items[*item].is_locked,
            What::Part(_) => false,
        };
        let why = self
            .tree
            .cannot_move(i)
            .filter(|_| is_locked || !node.opens);
        let stays = going
            .get(&i)
            .map(|goes| finding.freed.saturating_sub(*goes));
        let inside = node.inside.filter(|_| !node.is_open).map(inside);
        let more = match (why, stays, inside.flatten()) {
            (Some(why), _, _) => format!(", {why}"),
            (_, Some(1..), _) => format!(", {} stays", size(stays.unwrap_or(0))),
            (_, None, Some(inside)) => format!(", → opens its {inside}"),
            _ => String::new(),
        };
        screen.about_row(&what, &screen.tidy(&finding.path), &more)
    }

    /// Without keys: every item, each with its path.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let (columns, none) = (self.columns(screen), HashMap::new());
        let rows = self.tree.top().iter().flat_map(|i| {
            let row = self.row(*i, false, &none, &columns);
            screen.row_with_path(row, &screen.tidy(&self.tree.finding(*i).path))
        });
        let titles = columns.titles("Last changed", Some(self.order));
        [titles]
            .into_iter()
            .chain(rows)
            .chain(self.rest(screen))
            .collect()
    }
}

/// "5 folders and 2 files". `None` if there is nothing to open.
fn inside((folders, files): (usize, usize)) -> Option<String> {
    let folders = (folders > 0).then(|| count(folders, "folder"));
    let files = (files > 0).then(|| count(files, "file"));
    match (folders, files) {
        (Some(folders), Some(files)) => Some(format!("{folders} and {files}")),
        (folders, files) => folders.or(files),
    }
}
