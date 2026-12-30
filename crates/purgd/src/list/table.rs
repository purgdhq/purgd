//! The rows of the list, and the line below it about the one that the user is on.

use std::collections::HashMap;
use std::path::Path;

use purgd_core::engine::{Group, Order, Report};

use super::List;
use super::tree::{Tick, What};
use crate::remove::about;
use crate::scan::SMALL;
use crate::screen::rows::{Columns, GAP, Place, Sorted, room_for_names};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, yellow};
use crate::text::{ago, count, size, width_of};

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
    pub(super) fn name(&self, i: usize) -> String {
        let finding = self.tree.finding(i);
        let node = self.tree.node(i);
        if let What::Part(part) = &node.what {
            return part.name.clone();
        }
        if self.tree.is_app(i) {
            return "The app itself".to_owned();
        }
        let path = finding.path.strip_prefix(&self.tree.found.folder);
        let is_whole = matches!(node.what, What::Copies(_));
        let is_in_group = finding.may_be_copy_of.is_some() && node.depth > 0;
        match path {
            _ if is_whole => finding.entry.name.clone(),
            Ok(path) if self.is_folder && !path.as_os_str().is_empty() => {
                path.display().to_string()
            }
            _ if self.is_folder || is_in_group => {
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
        let node = self.tree.node(i);
        let place = Place {
            depth: node.depth,
            opens: node.opens,
            is_open: node.is_open,
        };
        self.row_at(place, i, is_here, going, columns)
    }

    fn row_at(
        &self,
        place: Place,
        i: usize,
        is_here: bool,
        going: &HashMap<usize, u64>,
        columns: &Columns,
    ) -> Line {
        let (finding, mark) = (self.tree.finding(i), self.mark(i, self.tree.tick(i, going)));
        let age = ago(finding.newest);
        columns.row(is_here, mark, finding.freed, place, &self.name(i), age)
    }

    /// Green only ever means safe. What can't be ticked itself has no box.
    fn mark(&self, i: usize, tick: Tick) -> Span {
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
        if matches!(node.what, What::Copies(_)) {
            return screen.about_row("", "Each looks the same as another file, which stays", "");
        }
        // There the row only has a path.
        let what = match self.is_folder && self.tree.is_offered(i) {
            true => format!("{}, ", self.tree.finding(i).entry.name),
            false => String::new(),
        };
        let is_locked = match &node.what {
            What::Item(item) => self.tree.report.items[*item].is_locked,
            What::Part(_) | What::Copies(_) => false,
        };
        let why = self
            .tree
            .cannot_move(i)
            .filter(|_| is_locked || !node.opens);
        let stays = going
            .get(&i)
            .map(|goes| finding.freed.saturating_sub(*goes));
        let inside = node.inside.filter(|_| !node.is_open).map(inside);
        let other = finding.may_be_copy_of.as_deref();
        let more = match (why, stays, inside.flatten()) {
            (None, ..) if other.is_some() => {
                let is = if node.was_seen { "is" } else { "looks" };
                let other = other.map(|other| self.other(&finding.path, other, screen));
                format!(
                    " {is} the same as {}, which stays",
                    other.unwrap_or_default()
                )
            }
            (Some(why), _, _) => format!(", {why}"),
            (_, Some(1..), _) => format!(", {} stays", size(stays.unwrap_or(0))),
            (_, None, Some(inside)) => format!(", → opens its {inside}"),
            _ => String::new(),
        };
        screen.about_row(&what, &screen.tidy(&finding.path), &more)
    }

    /// The one that stays, in as few words as say which it is.
    fn other(&self, path: &Path, other: &Path, screen: &Screen) -> String {
        let (name, folder) = (other.file_name(), other.parent());
        match folder {
            Some(folder) if name == path.file_name() => {
                format!("the one in {}", screen.tidy(folder))
            }
            _ if folder == path.parent() => name.unwrap_or_default().to_string_lossy().into_owned(),
            _ => screen.tidy(other),
        }
    }

    /// Without keys: every item, each with its path. There can be thousands of copies, so they only
    /// have one line.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let (columns, going) = (self.columns(screen), self.tree.going_inside());
        let all = self.tree.top().iter();
        let all = all.flat_map(|i| {
            let members = match self.tree.node(*i).what {
                What::Copies(_) => &[],
                _ => self.tree.members(*i),
            };
            [std::slice::from_ref(i), members].concat()
        });
        let rows = all.flat_map(|i| {
            let place = Place {
                depth: self.tree.node(i).depth,
                ..Place::default()
            };
            let row = self.row_at(place, i, false, &going, &columns);
            let path = match self.tree.node(i).what {
                What::Copies(_) => {
                    let members = self.tree.members(i);
                    let first = screen.tidy(&self.tree.finding(members[0]).path);
                    format!("{first} and {} more", members.len() - 1)
                }
                _ => screen.tidy(&self.tree.finding(i).path),
            };
            screen.row_with_path(row, &path)
        });
        let titles = columns.titles(self.title, "Last changed", self.sorted_by());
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
