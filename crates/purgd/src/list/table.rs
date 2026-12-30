//! The rows of the list, and the line below it about the one that the user is on.

use std::collections::HashMap;
use std::mem;

use purgd_core::engine::{Group, Order, Report};

use super::List;
use super::tree::{Tick, What};
use crate::duplicates::COMMAND;
use crate::explain::used_by;
use crate::remove::about;
use crate::scan::SMALL;
use crate::screen::rows::{AGE, Columns, GAP, Place, Sorted, room_for_names};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, yellow};
use crate::text::{ago, count, size, width_of};

pub(super) const LAST_CHANGED: &str = "Last changed";

/// All that has no row, in one line at the end.
pub(super) struct Rest {
    bytes: u64,
    /// What it is, in the words that fit.
    names: [&'static str; 2],
}

impl Rest {
    /// `None` if nobody knows, or if it isn't worth a line.
    pub(super) fn of(report: &Report) -> Option<Self> {
        let bytes = report.no_row_bytes().filter(|bytes| *bytes >= SMALL)?;
        let is_small = report.no_row.as_ref()?.stays.is_empty();
        let names = match (report.is_everything(), is_small) {
            (true, _) => [
                "The system, apps and small things: purgd explain",
                "The rest: purgd explain",
            ],
            // In one folder everything else has a row.
            (false, true) => ["Small things"; 2],
            (false, false) => [
                "Small things, and files used in several places",
                "Small and shared files",
            ],
        };
        Some(Self { bytes, names })
    }
}

impl List<'_> {
    /// Of a row. In one folder, items are called by where they are.
    pub(super) fn name(&self, i: usize, screen: &Screen) -> String {
        let finding = self.tree.finding(i);
        if let What::Part(part) = &self.tree.node(i).what {
            return part.name.clone();
        }
        if self.tree.is_app(i) {
            return "The app itself".to_owned();
        }
        let same = self.tree.outer(i).filter(|outer| self.tree.is_same(*outer));
        if let Some(same) = same {
            return self.place_of_copy(i, same, screen);
        }
        let path = finding.path.strip_prefix(&self.tree.found.folder);
        match path {
            Ok(path) if self.is_folder && !path.as_os_str().is_empty() => {
                path.display().to_string()
            }
            _ if self.is_folder
                && let Some(name) = finding.path.file_name() =>
            {
                name.to_string_lossy().into_owned()
            }
            _ if finding.may_be_duplicate_of.is_some() => screen.in_home(&finding.path),
            _ => finding.entry.name.clone(),
        }
    }

    /// Where the name alone has to say what it is. A duplicate is called exact once every byte was
    /// compared.
    pub(super) fn title_of(&self, i: usize, screen: &Screen) -> String {
        let finding = self.tree.finding(i);
        match finding.may_be_duplicate_of {
            Some(_) if self.tree.node(i).was_seen => finding.exact_name().to_owned(),
            Some(_) => finding.entry.name.clone(),
            None => self.name(i, screen),
        }
    }

    /// Its folder, and its name if that isn't the one of the file.
    fn place_of_copy(&self, i: usize, same: usize, screen: &Screen) -> String {
        let path = &self.tree.finding(i).path;
        let best = &self.tree.finding(self.tree.members(same)[0]).path;
        let folder = screen.in_home(path.parent().unwrap_or(path));
        let name = path.file_name().unwrap_or_default();
        match Some(name) == best.file_name() {
            true => folder,
            false => format!("{folder}, as {}", name.to_string_lossy()),
        }
    }

    /// Also for what is in a closed row, so that nothing moves to the side.
    pub(super) fn columns(&self, screen: &Screen) -> Columns {
        let (top, tree) = (self.tree.top(), &self.tree);
        let groups = top
            .iter()
            .filter(|i| tree.is_same(**i) || tree.is_all_in_use(**i));
        let inside = groups.flat_map(|i| tree.members(*i));
        let width = |i: &usize| width_of(&self.name(*i, screen)) + 2 * tree.node(*i).depth;
        let widest = top.iter().chain(inside).map(width).max();
        Columns::new(widest.unwrap_or(0), self.last_width(screen), screen)
    }

    fn last_width(&self, screen: &Screen) -> usize {
        let top = self.tree.top().iter();
        let widths = top.map(|i| match self.tree.is_duplicates(*i) {
            true => COMMAND.len(),
            false if self.tree.is_all_in_use(*i) => {
                let items = self.tree.members(*i).iter();
                let programs = items.map(|i| width_of(&used_by(self.tree.finding(*i))));
                let widest = programs.max().unwrap_or(0);
                // The card has all names, and the others in this column are more important.
                let most = if screen.is_piped() {
                    widest
                } else {
                    COMMAND.len()
                };
                widest.min(most)
            }
            false => AGE,
        });
        widths.max().unwrap_or(0).max(AGE)
    }

    /// In the last column.
    fn last(&self, i: usize, is_open: bool, columns: &Columns) -> String {
        if self.tree.is_duplicates(i) {
            // A part of it is no command. The line below the list has it too.
            let command = columns.has_room(COMMAND).then_some(COMMAND);
            command.unwrap_or_default().to_owned()
        } else if self.tree.is_all_in_use(i) {
            if is_open { "Used by" } else { "" }.to_owned()
        } else if self.tree.is_in_use(i) {
            used_by(self.tree.finding(i))
        } else if self.tree.is_last_copy(i) {
            "kept".to_owned()
        } else if self.tree.is_same(i) {
            String::new()
        } else {
            ago(self.tree.finding(i).newest)
        }
    }

    pub(super) fn row(
        &self,
        i: usize,
        is_here: bool,
        going: &HashMap<usize, u64>,
        columns: &Columns,
        screen: &Screen,
    ) -> Line {
        let node = self.tree.node(i);
        let place = Place {
            depth: node.depth,
            opens: node.opens,
            is_open: node.is_open,
        };
        let (finding, mark) = (
            self.tree.finding(i),
            self.mark(i, self.tree.tick(i, going), screen),
        );
        let (name, last) = (self.name(i, screen), self.last(i, node.is_open, columns));
        let mut row = columns.row(is_here, mark, finding.freed, place, &name, last);
        if self.tree.is_last_copy(i) {
            let spans = row[1..].iter_mut();
            spans.for_each(|span| *span = dim(mem::take(&mut span.1)));
        }
        row
    }

    /// Green only ever means safe. What can't be ticked itself has no box.
    fn mark(&self, i: usize, tick: Tick, screen: &Screen) -> Span {
        if !self.has_boxes || self.tree.is_in_use(i) {
            return plain("");
        }
        let group = self.tree.group(i);
        let on = match group {
            Group::Safe => green,
            Group::Review => yellow,
            _ => bold,
        };
        match tick {
            Tick::All => on("[✓]"),
            Tick::Some => on("[-]"),
            Tick::None if self.tree.needs_look_inside(i) => yellow("[!]"),
            Tick::None if !self.tree.can_tick(i) => plain(""),
            Tick::None if group == Group::Review => yellow("[!]"),
            // Without colours it would look like what needs a look.
            Tick::None if group == Group::Unknown && !screen.is_fancy => plain("[?]"),
            Tick::None if group == Group::Unknown => dim("[!]"),
            Tick::None if group == Group::Safe => dim("[ ]"),
            Tick::None => plain("[ ]"),
        }
    }

    pub(super) fn sorted_by(&self) -> Sorted {
        match self.order {
            Order::Largest => Sorted::Size,
            Order::Safest => Sorted::Safety,
            Order::Oldest => Sorted::Time("oldest first"),
        }
    }

    pub(super) fn rest(&self, screen: &Screen) -> Option<Line> {
        let Rest { bytes, names } = self.rest.as_ref()?;
        let bytes = size(*bytes);
        let [long, short] = names;
        let has_room = screen.is_piped() || width_of(long) <= room_for_names(screen);
        let name = if has_room { long } else { short };
        let bytes = match screen.is_piped() {
            true => plain(bytes),
            false => dim(bytes),
        };
        Some(vec![
            plain(" ".repeat(6)),
            bytes.right(8),
            plain(GAP),
            dim(*name),
        ])
    }

    /// Where it is, and what else there is to know.
    pub(super) fn about(&self, i: usize, going: &HashMap<usize, u64>, screen: &Screen) -> Line {
        let (finding, node) = (self.tree.finding(i), self.tree.node(i));
        if let Some(app) = finding
            .app
            .as_ref()
            .filter(|app| self.tree.group(i) == Group::App && !app.is_file())
        {
            return screen.about_row("", &about(app), "");
        }
        if self.tree.is_in_use(i) {
            return screen.about_row("", "Quit the program, then press r to scan again", "");
        } else if self.tree.is_duplicates(i) {
            return screen.about_row("", "Choose them with purgd clean duplicates", "");
        } else if self.tree.is_same(i) {
            return screen.about_row("", "They look the same, and one always stays", "");
        }
        // There the row only has a path.
        let what = match self.is_folder && self.tree.is_offered(i) {
            true => format!("{}, ", self.tree.finding(i).entry.name),
            false => String::new(),
        };
        let is_locked = match &node.what {
            What::Item(item) => self.tree.report.items[*item].is_locked,
            _ => false,
        };
        let why = self
            .tree
            .cannot_move(i)
            .filter(|_| is_locked || !node.opens);
        let other = finding.may_be_duplicate_of.as_ref();
        if let (None, Some(other)) = (why, other.filter(|_| node.depth == 0)) {
            let is = match node.was_seen {
                false => "Possible duplicate, looks the same as ",
                true => "Exact duplicate, is the same as ",
            };
            return screen.about_row(is, &screen.tidy(other), "");
        }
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

    /// Without keys: every file with all its copies.
    pub fn all_rows(&mut self, screen: &Screen) -> Vec<Line> {
        self.tree.open_all();
        let (columns, going) = (self.columns(screen), HashMap::new());
        let titles = columns.titles(self.title, LAST_CHANGED, self.sorted_by());
        let rows = self.tree.rows().iter();
        let rows = rows.map(|i| self.row(*i, false, &going, &columns, screen));
        [titles].into_iter().chain(rows).collect()
    }

    /// Without keys: every item, each with its path.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let going = self.tree.going_inside();
        let all = self.tree.top().iter();
        let all = all.flat_map(|i| [std::slice::from_ref(i), self.tree.members(*i)].concat());
        let all: Vec<_> = all.collect();
        let width = |i: &usize| width_of(&self.title_of(*i, screen)) + 2 * self.tree.node(*i).depth;
        let widest = all.iter().map(width).max();
        let columns = Columns::new(widest.unwrap_or(0), self.last_width(screen), screen);
        let rows = all.into_iter().flat_map(|i| {
            let place = Place {
                depth: self.tree.node(i).depth,
                ..Place::default()
            };
            let finding = self.tree.finding(i);
            let mark = self.mark(i, self.tree.tick(i, &going), screen);
            let (name, last) = (self.title_of(i, screen), self.last(i, true, &columns));
            let row = columns.row(false, mark, finding.freed, place, &name, last);
            match finding.path.as_os_str().is_empty() {
                true => vec![row],
                false => screen.row_with_path(row, &screen.tidy(&finding.path)),
            }
        });
        let titles = columns.titles(self.title, LAST_CHANGED, self.sorted_by());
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
