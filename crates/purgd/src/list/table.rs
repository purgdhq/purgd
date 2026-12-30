//! The rows of the list, and the line below it about the one that the user is on.

use std::collections::HashMap;

use purgd_core::engine::{Group, Order, Report};

use super::List;
use super::tree::{Tick, What};
use crate::remove::about;
use crate::scan::SMALL;
use crate::screen::rows::{AGE, Columns, GAP, PLACE, Place, SAME_IN, Sorted, room_for_names};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, yellow};
use crate::text::{ago, count, size, width_of};

const LAST_CHANGED: &str = "Last changed";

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
        let path = finding.path.strip_prefix(&self.tree.found.folder);
        match path {
            Ok(path) if self.is_folder && !path.as_os_str().is_empty() => {
                path.display().to_string()
            }
            _ if self.is_folder && !self.is_all_copies(i) => {
                let name = finding.path.file_name().unwrap_or_default();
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

    fn is_all_copies(&self, i: usize) -> bool {
        matches!(self.tree.node(i).what, What::Copies(_))
    }

    /// Of a duplicate: where the other one is, and its name if that is different.
    fn place_of_other(&self, i: usize, screen: &Screen) -> Option<String> {
        let finding = self.tree.finding(i);
        let other = finding.may_be_duplicate_of.as_deref()?;
        let folder = screen.in_home(other.parent().unwrap_or(other));
        let name = other.file_name().unwrap_or_default();
        Some(match Some(name) == finding.path.file_name() {
            true => folder,
            false => format!("{folder}, as {}", name.to_string_lossy()),
        })
    }

    pub(super) fn last_title(&self) -> &'static str {
        match self.tree.finding(self.here()).may_be_duplicate_of {
            Some(_) => SAME_IN,
            None => LAST_CHANGED,
        }
    }

    /// Also for the duplicates that are not open yet, so that nothing moves to the side.
    pub(super) fn columns(&self, screen: &Screen) -> Columns {
        let copies = self.tree.top().iter().filter(|i| self.is_all_copies(**i));
        let copies = copies.flat_map(|i| self.tree.members(*i));
        let (mut widest, mut last) = (0, AGE);
        for i in self.tree.top().iter().chain(copies) {
            let depth = self.tree.node(*i).depth;
            widest = widest.max(width_of(&self.name(*i, screen)) + 2 * depth);
            if let Some(place) = self.place_of_other(*i, screen) {
                last = last.max(PLACE).max(width_of(&place));
            }
        }
        Columns::new(widest, last, screen)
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
        let last = match self.place_of_other(i, screen) {
            Some(place) => place,
            None if self.is_all_copies(i) || self.last_title() == SAME_IN => String::new(),
            None => ago(finding.newest),
        };
        let name = self.name(i, screen);
        columns.row(is_here, mark, finding.freed, place, &name, last)
    }

    /// Green only ever means safe. What can't be ticked itself has no box.
    fn mark(&self, i: usize, tick: Tick, screen: &Screen) -> Span {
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
        if self.is_all_copies(i) {
            return screen.about_row("", "Each looks the same as another file of yours", "");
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
        if let (None, Some(other)) = (why, &finding.may_be_duplicate_of) {
            let is = match (node.depth, node.was_seen) {
                (0, false) => "Possible duplicate, looks the same as ",
                (0, true) => "Exact duplicate, is the same as ",
                (_, false) => "Looks the same as ",
                (_, true) => "Is the same as ",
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

    /// Without keys: every item, each with its path. There can be thousands of copies, so they only
    /// have one line.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let going = self.tree.going_inside();
        let widest = self.tree.top().iter();
        let widest = widest.map(|i| width_of(&self.title_of(*i, screen))).max();
        let columns = Columns::new(widest.unwrap_or(0), AGE, screen);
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
            let finding = self.tree.finding(i);
            let mark = self.mark(i, self.tree.tick(i, &going), screen);
            let (name, age) = (self.title_of(i, screen), ago(finding.newest));
            let row = columns.row(false, mark, finding.freed, place, &name, age);
            let path = match self.tree.node(i).what {
                What::Copies(_) => {
                    let members = self.tree.members(i);
                    let first = screen.tidy(&self.tree.finding(members[0]).path);
                    format!("{first} and {} more", members.len() - 1)
                }
                _ => screen.tidy(&finding.path),
            };
            screen.row_with_path(row, &path)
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
