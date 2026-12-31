//! The rows of the list, and the line below it about the one that the user is on.

use std::collections::HashMap;
use std::path::Path;

use purgd_core::engine::{Group, Holds, Order};

use super::List;
use super::tree::{Tick, What};
use crate::duplicates::COMMAND;
use crate::explain::used_by;
use crate::remove::about;
use crate::screen::rows::{AGE, Columns, Place, Row, Sorted, widest_command};
use crate::screen::{Line, Screen, Span, bold, dim, green, plain, yellow};
use crate::text::{ago, names, size, width_of};

pub(super) const LAST_CHANGED: &str = "Last changed";

/// What the last column says.
enum Last {
    /// When it was last changed.
    Age,
    Text(String),
    Folder(String),
}

fn is_wanted_command(text: &str, screen: &Screen) -> bool {
    is_command(text) && (screen.is_piped() || width_of(text) <= widest_command(screen))
}

fn is_command(text: &str) -> bool {
    text.starts_with("purgd ")
}

impl List<'_> {
    /// Of a row, where the one around it can say what it is.
    fn row_name(&self, i: usize) -> String {
        match self.tree.held_by(i) {
            Some(Holds::Kind) if !self.is_folder => self.tree.finding(i).name_in_group().to_owned(),
            _ => self.name(i),
        }
    }

    /// Alone. In one folder, items are called by where they are.
    pub(super) fn name(&self, i: usize) -> String {
        let finding = self.tree.finding(i);
        if let What::Part(part) = &self.tree.nodes[i].what {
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
            _ if self.is_folder
                && let Some(name) = finding.path.file_name() =>
            {
                name.to_string_lossy().into_owned()
            }
            _ => finding.entry.name.clone(),
        }
    }

    /// Also for what is in a closed row, so that nothing moves to the side.
    pub(super) fn columns(&self, screen: &Screen) -> Columns {
        let (top, tree) = (self.tree.nodes.top(), &self.tree);
        let inside = top.iter().flat_map(|i| tree.members(*i));
        let width = |i: &usize| width_of(&self.row_name(*i)) + 2 * tree.nodes[*i].depth;
        let widest = top.iter().chain(inside).map(width).max();
        self.columns_for(widest.unwrap_or(0), screen)
    }

    fn columns_for(&self, widest: usize, screen: &Screen) -> Columns {
        let last = self.last_width(screen);
        match self.last_title {
            LAST_CHANGED if self.has_command(screen) => {
                Columns::with_commands(widest, last, screen)
            }
            LAST_CHANGED | "" => Columns::new(widest, last, screen),
            // Only that tells two with the same name apart.
            _ => Columns::with_both(widest, last, screen),
        }
    }

    /// Whether one of its commands has room. One that is too long doesn't hide the others.
    fn has_command(&self, screen: &Screen) -> bool {
        let mut last = self.all_last(screen);
        last.any(|last| matches!(last, Last::Text(text) if is_wanted_command(&text, screen)))
    }

    /// The last column of all rows that are open or can be opened next.
    fn all_last(&self, screen: &Screen) -> impl Iterator<Item = Last> {
        let top = self.tree.nodes.top().iter();
        let all = top.flat_map(|i| [std::slice::from_ref(i), self.tree.members(*i)].concat());
        all.map(|i| self.last(i, true, screen))
    }

    fn last_width(&self, screen: &Screen) -> usize {
        // The card has all names of programs, and the others in this column are more important.
        let most = match screen.is_piped() {
            true => usize::MAX,
            false => COMMAND.len(),
        };
        let widths = self.all_last(screen).map(|last| match last {
            Last::Age => 0,
            Last::Text(text) if is_wanted_command(&text, screen) => width_of(&text),
            Last::Text(text) if is_command(&text) => 0,
            Last::Text(text) => width_of(&text).min(most),
            Last::Folder(text) => width_of(&text),
        });
        let least = if self.last_title.is_empty() { 0 } else { AGE };
        widths.max().unwrap_or(0).max(least)
    }

    /// In the last column.
    fn last(&self, i: usize, is_open: bool, screen: &Screen) -> Last {
        let text = match (&self.tree.nodes[i].what, self.tree.holds(i)) {
            _ if self.last_title.is_empty() => "",
            (What::Shared(shared), _) => &shared.when,
            (_, Some(Holds::Duplicates)) => COMMAND,
            (_, Some(Holds::InUse)) if is_open => "Used by",
            (What::Kept(kept), _) => &kept.command,
            (_, Some(Holds::Apps | Holds::InUse)) => "",
            _ if self.tree.finding(i).needs_password() => "password",
            _ if self.tree.finding(i).system().is_some() => "",
            (_, Some(Holds::Copies)) => &format!("{} copies", self.tree.members(i).len()),
            _ if self.tree.is_in_use(i) => return Last::Text(used_by(self.tree.finding(i))),
            // With a question, that says it.
            _ if !screen.can_ask && self.tree.is_running_app(i) => {
                &format!("In use by {}", used_by(self.tree.finding(i)))
            }
            _ if self.tree.held_by(i) == Some(Holds::Copies) => {
                let kept = if self.tree.is_last_copy(i) {
                    ", kept"
                } else {
                    ""
                };
                return Last::Folder(folder_of(&self.tree.finding(i).path, screen) + kept);
            }
            _ => return Last::Age,
        };
        Last::Text(text.to_owned())
    }

    /// The same as it is shown. A part of a command is none, and the card has it too.
    fn last_text(&self, i: usize, is_open: bool, columns: &Columns, screen: &Screen) -> String {
        match self.last(i, is_open, screen) {
            Last::Age => ago(self.tree.finding(i).newest),
            Last::Text(text) if is_command(&text) && !columns.has_room(&text) => String::new(),
            Last::Text(text) => text,
            Last::Folder(text) => columns.end_of(&text),
        }
    }

    pub(super) fn row(
        &self,
        i: usize,
        going: &HashMap<usize, u64>,
        columns: &Columns,
        screen: &Screen,
    ) -> Row {
        let node = &self.tree.nodes[i];
        let place = Place {
            depth: node.depth,
            opens: node.opens,
            is_open: node.is_open,
        };
        Row {
            mark: self.mark(i, self.tree.tick(i, going), screen),
            bytes: self.tree.finding(i).freed,
            place,
            name: self.row_name(i),
            last: self.last_text(i, node.is_open, columns, screen),
            is_kept: self.tree.is_kept(i),
        }
    }

    /// Green only ever means safe. What can't be ticked itself has no box.
    fn mark(&self, i: usize, tick: Tick, screen: &Screen) -> Span {
        if !self.has_boxes || self.tree.is_in_use(i) {
            return plain("");
        }
        let group = self.tree.group(i);
        let on = match group {
            Group::Safe => green,
            Group::Review | Group::System => yellow,
            _ => bold,
        };
        match tick {
            Tick::All => on("[✓]"),
            Tick::Some => on("[-]"),
            Tick::None if self.tree.needs_look_inside(i) => yellow("[!]"),
            Tick::None if self.tree.to_tick(i).is_empty() => plain(""),
            Tick::None if matches!(group, Group::Review | Group::System) => yellow("[!]"),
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
            Order::Oldest if self.last_title == LAST_CHANGED => Sorted::Time("oldest first"),
            Order::Oldest => Sorted::Unseen("oldest first"),
        }
    }

    /// Where it is, and what else there is to know.
    pub(super) fn about(&self, i: usize, going: &HashMap<usize, u64>, screen: &Screen) -> Line {
        let (finding, node) = (self.tree.finding(i), &self.tree.nodes[i]);
        if let Some(app) = finding
            .app
            .as_ref()
            .filter(|app| self.tree.group(i) == Group::App && (app.is_gone || !app.is_file()))
        {
            return screen.about_row("", &about(app), "");
        }
        let text = match (&node.what, self.tree.holds(i)) {
            _ if self.tree.is_in_use(i) => "Quit the program, then press r to scan again",
            (_, Some(Holds::Duplicates)) => "Choose them with purgd clean duplicates",
            (_, Some(Holds::Copies)) => {
                &format!("{} files that look the same", self.tree.members(i).len())
            }
            (_, Some(Holds::Kind | Holds::Apps)) => &self.names_inside(i, screen),
            (What::Kept(_), _) if !finding.path.as_os_str().is_empty() => "",
            (What::Shared(_) | What::Kept(_), _) | (_, Some(_)) => &*finding.entry.what,
            _ => "",
        };
        if !text.is_empty() {
            return screen.about_row("", text, "");
        }
        // There the row only has a path.
        let what = match self.is_folder && self.tree.is_offered(i) {
            true => format!("{}, ", finding.plain_name()),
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
            let is = match self.tree.was_seen(i) {
                false => "Looks the same as ",
                true => "The same file as ",
            };
            return screen.about_row(is, &screen.tidy(other), "");
        }
        let stays = going
            .get(&i)
            .map(|goes| finding.freed.saturating_sub(*goes));
        let more = match (why, stays) {
            (Some(why), _) => format!(", {why}"),
            (_, Some(stays @ 1..)) => format!(", {} stays", size(stays)),
            _ if self.tree.held_by(i) == Some(Holds::Copies) => {
                format!(", last changed {}", ago(finding.newest))
            }
            _ => String::new(),
        };
        screen.about_row(&what, &screen.tidy(&finding.path), &more)
    }

    /// What is in a group, the largest first, as many as fit.
    fn names_inside(&self, i: usize, screen: &Screen) -> String {
        let items = self.tree.members(i).iter();
        let items = items.filter(|i| !matches!(self.tree.nodes[**i].what, What::Shared(_)));
        let all: Vec<_> = items.map(|i| self.row_name(*i)).collect();
        let few = (2..=all.len().min(10))
            .rev()
            .map(|most| names(&all, most, " and "));
        let mut few = few.filter(|text| width_of(text) + 4 <= screen.width);
        few.next().unwrap_or_else(|| names(&all, 1, " and "))
    }

    /// Without keys: every file with all its copies.
    pub fn all_rows(&mut self, screen: &Screen) -> Vec<Line> {
        self.tree.nodes.open_all();
        let (columns, going) = (self.columns(screen), HashMap::new());
        let titles = columns.titles(self.title, self.last_title, self.sorted_by());
        let rows = self.tree.nodes.rows().iter();
        let rows = rows.map(|i| columns.row(false, self.row(*i, &going, &columns, screen)));
        [titles].into_iter().chain(rows).collect()
    }

    /// Without keys: every item, each with its path.
    pub fn lines(&self, screen: &Screen) -> Vec<Line> {
        let going = self.tree.going_inside();
        let all = self.tree.nodes.top().iter();
        let all = all.flat_map(|i| [std::slice::from_ref(i), self.tree.members(*i)].concat());
        let all: Vec<_> = all.collect();
        let width = |i: &usize| width_of(&self.row_name(*i)) + 2 * self.tree.nodes[*i].depth;
        let widest = all.iter().map(width).max();
        let columns = self.columns_for(widest.unwrap_or(0), screen);
        let rows = all.into_iter().flat_map(|i| {
            let row = Row {
                place: Place {
                    depth: self.tree.nodes[i].depth,
                    ..Place::default()
                },
                last: self.last_text(i, true, &columns, screen),
                ..self.row(i, &going, &columns, screen)
            };
            let (row, finding) = (columns.row(false, row), self.tree.finding(i));
            let place = match (
                &self.tree.nodes[i].what,
                finding.path.as_os_str().is_empty(),
            ) {
                (What::Kept(_), true) => finding.entry.what.clone(),
                (_, true) => return vec![row],
                _ => screen.tidy(&finding.path),
            };
            screen.row_with_path(row, &place)
        });
        let titles = columns.titles(self.title, self.last_title, self.sorted_by());
        [titles].into_iter().chain(rows).collect()
    }
}

/// "Downloads".
pub(super) fn folder_of(path: &Path, screen: &Screen) -> String {
    screen.in_home(path.parent().unwrap_or(path))
}
