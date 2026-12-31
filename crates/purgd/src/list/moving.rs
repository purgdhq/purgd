//! What is ticked, as the plan has it: the question about it, and its move to the Trash.

mod moved;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use purgd_core::clean::{Plan, PlanItem, Step};
use purgd_core::engine::{Failure, Group, Holds, Leaving, Reason};
use purgd_core::store::Action;
use serde_json::json;

use super::List;
use super::table::folder_of;
use super::tree::What;
use crate::moves::{Moves, Row};
use crate::remove::about_data;
use crate::screen::{Line, Screen, Style, bold, plain};
use crate::text::{count, names, size};

/// What was ticked, once that was checked.
pub(super) struct Going {
    plan: Plan,
    /// For each thing in the plan that can go, where it is in the tree.
    nodes: Vec<usize>,
    pub(super) moves: Moves,
    pub(super) button: usize,
    /// Whether the user can leave out what needs a look.
    pub(super) has_choice: bool,
}

/// What a button of the question stands for.
#[derive(Clone, Copy)]
pub(super) enum Answer {
    /// Without what needs a look.
    Safe,
    All,
    None,
}

impl Going {
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether the button that the user is on keeps what needs a look.
    fn is_kept(&self) -> bool {
        matches!(self.answers()[self.button], Answer::Safe)
    }

    /// In the order of the buttons.
    pub(super) fn answers(&self) -> &'static [Answer] {
        match self.has_choice {
            true => &[Answer::Safe, Answer::All, Answer::None],
            false => &[Answer::All, Answer::None],
        }
    }
}

impl List<'_> {
    /// Also says what of it can't go.
    pub(super) fn going(&self, plan: Plan, screen: &Screen) -> (Going, Vec<(PathBuf, Reason)>) {
        let nodes: HashMap<&Path, usize> = self
            .tree
            .ticked()
            .map(|i| (&*self.tree.finding(i).path, i))
            .collect();
        let refused = plan.items.iter();
        let refused = refused.filter_map(|item| Some((item.path.clone(), reason(&item.step)?)));
        let refused = refused.collect();
        let nodes: Vec<_> = plan.ready().map(|item| nodes[&*item.path]).collect();
        let row_of = |i: &usize| self.tree.goes_as(*i);
        let mut sizes: HashMap<usize, u64> = HashMap::new();
        for (item, i) in plan.ready().zip(&nodes) {
            *sizes.entry(row_of(i)).or_default() += item.bytes;
        }
        let mut rows: Vec<_> = sizes.into_iter().collect();
        rows.sort_by(|(one, a), (other, b)| {
            let path = |i: &usize| &self.tree.finding(*i).path;
            let rank = |i: &usize| match self.tree.group(*i) {
                Group::Unknown => 3,
                Group::Review => 2,
                _ if self.tree.is_app(*i) => 0,
                _ => 1,
            };
            (rank(one), b, path(one)).cmp(&(rank(other), a, path(other)))
        });
        let unknown = rows.iter().filter(|(i, _)| self.is_unknown(*i)).count();
        let places: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(at, (i, _))| (*i, at))
            .collect();
        let order = nodes.iter().map(|i| places[&row_of(i)]).collect();
        let has = |group| nodes.iter().any(|i| self.tree.group(*i) == group);
        let going = Going {
            moves: Moves::new(self.names(rows, screen), order, unknown),
            has_choice: self.is_for_all && has(Group::App) && has(Group::Review),
            plan,
            nodes,
            button: 0,
        };
        (going, refused)
    }

    fn is_unknown(&self, i: usize) -> bool {
        self.tree.group(i) == Group::Unknown
    }

    /// Two with the same name would not say which, so these are called by their paths.
    fn names(&self, rows: Vec<(usize, u64)>, screen: &Screen) -> Vec<Row> {
        let names: Vec<_> = rows
            .iter()
            .map(|(i, _)| self.path_name(*i, screen))
            .collect();
        let mut number = HashMap::new();
        for name in &names {
            *number.entry(&**name).or_insert(0) += 1;
        }
        let rows = rows.into_iter().zip(&names).map(|((i, bytes), name)| {
            let name = match number[&**name] {
                1 if !self.is_unknown(i) => name.clone(),
                _ => screen.tidy(&self.tree.finding(i).path),
            };
            Row {
                bytes,
                name,
                note: self.kept_in(i, screen).unwrap_or_default(),
                needs_look: matches!(self.tree.group(i), Group::Review | Group::Unknown),
            }
        });
        rows.collect()
    }

    /// Of a duplicate, where one of it stays.
    fn kept_in(&self, i: usize, screen: &Screen) -> Option<String> {
        let mut other = self.tree.finding(i).may_be_duplicate_of.as_deref()?;
        if let Some(same) = self.tree.nodes[i].outer
            && self.tree.holds(same) == Some(Holds::Copies)
        {
            let mut copies = self.tree.members(same).iter();
            let kept = copies.find(|copy| !self.tree.nodes[**copy].is_on)?;
            other = &self.tree.finding(*kept).path;
        }
        Some(format!("kept in {}", folder_of(other, screen)))
    }

    /// "Games/Witcher 3".
    fn path_name(&self, i: usize, screen: &Screen) -> String {
        if let Some(app) = self.app_of(i) {
            // All that goes with it has to be in the question.
            let others = app.others.iter();
            return others.fold(app.app.name.clone(), |text, other| {
                format!("{text}, {other}")
            });
        }
        let finding = self.tree.finding(i);
        if finding.may_be_duplicate_of.is_some() {
            return screen.in_home(&finding.path);
        }
        let is_part = matches!(self.tree.nodes[i].what, What::Part(_));
        match self.tree.nodes[i].outer.filter(|_| is_part) {
            Some(outer) => {
                format!("{}/{}", self.path_name(outer, screen), self.name(i))
            }
            None => self.name(i),
        }
    }

    /// The space that is free again if only those things move that this says yes to.
    fn bytes(&self, going: &Going, moves: impl Fn(usize) -> bool) -> u64 {
        let (mut whole, mut parts) = (Vec::new(), 0);
        let units = going.plan.ready().zip(&going.nodes).enumerate();
        for (_, (PlanItem { bytes, .. }, i)) in units.filter(|(number, _)| moves(*number)) {
            match self.tree.nodes[*i].what {
                What::Item(item) => whole.push((item, *bytes)),
                _ => parts += bytes,
            }
        }
        self.tree.found.bytes(&whole) + parts
    }

    /// If this row is an app itself.
    fn app_of(&self, i: usize) -> Option<&Leaving> {
        let app = self.tree.finding(i).app.as_deref();
        app.filter(|_| self.tree.is_app(i))
    }

    /// What happens to what is ticked.
    pub(super) fn verb(&self) -> &'static str {
        match self.tree.ticked().any(|i| self.tree.is_app(i)) {
            true => "removes",
            false => "cleans",
        }
    }

    /// "18 items, 14.8 GB", before anything is checked.
    pub(super) fn ticked(&self) -> String {
        let (mut whole, mut parts, mut rows) = (Vec::new(), 0, HashSet::new());
        for i in self.tree.ticked() {
            match self.tree.nodes[i].what {
                What::Item(item) => whole.push((item, self.tree.finding(i).freed)),
                _ => parts += self.tree.finding(i).freed,
            }
            rows.insert(self.tree.goes_as(i));
        }
        let bytes = self.tree.found.bytes(&whole) + parts;
        format!("{}, {}", count(rows.len(), "item"), size(bytes))
    }

    /// Only what goes, all of it.
    pub(super) fn question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let (head, below) = (self.head(screen), self.below_question(going, screen));
        let rows = going
            .moves
            .asked(going.is_kept(), head.len() + 2 + below.len(), screen);
        let gap = vec![Vec::new()];
        [head, gap.clone(), rows, gap, below].concat()
    }

    /// As tall for every button, so that nothing jumps when the user turns to another one.
    fn below_question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let apps = match going.has_choice {
            true => {
                let apps = self.tree.found.apps.iter();
                apps.map(|leaver| leaver.app.app.name.clone()).collect()
            }
            false => self.apps_in(going),
        };
        let (yes, keep) = match apps.len() {
            0 => ("Move to Trash", ""),
            1 => ("Remove", "Keep its data"),
            _ => ("Remove", "Keep their data"),
        };
        let buttons = going.answers().iter().map(|answer| match answer {
            Answer::Safe => (Style::Danger, keep),
            Answer::All if going.has_choice => (Style::Danger, "Remove everything"),
            Answer::All => (Style::Danger, yes),
            Answer::None => (Style::Button, "Cancel"),
        });
        let buttons: Vec<_> = buttons.collect();
        let lines = |is_kept, gap| {
            let (question, more) = self.asks(going, &apps, is_kept);
            let more = more + &"\n".repeat(gap);
            let keys = "Enter confirms, Esc edits the list";
            screen.question(&question, &more, &buttons, going.button, keys)
        };
        let is_kept = going.is_kept();
        let mut below = lines(is_kept, 0);
        let missing = match going.has_choice {
            true => lines(!is_kept, 0).len().saturating_sub(below.len()),
            false => 0,
        };
        if missing > 0 {
            below = lines(is_kept, missing + 1);
        }
        [self.notes(screen), below].concat()
    }

    /// The question and what is below it, about all of it or without what is kept.
    fn asks(&self, going: &Going, apps: &[String], is_kept: bool) -> (Line, String) {
        let goes = |i: usize| !is_kept || self.tree.group(i) != Group::Review;
        let bytes = size(self.bytes(going, |number| goes(going.nodes[number])));
        if apps.is_empty() {
            let what = format!("{}, {bytes}", count(going.moves.len(), "item"));
            let question = vec![plain("Move "), bold(what), plain(" to the Trash?")];
            return (question, String::new());
        }
        let (app, whose, them) = match apps.len() {
            1 => ("app", "its", "it"),
            _ => ("apps", "their", "them"),
        };
        let all = names(apps, apps.len(), " and ");
        let (what, end) = match going.has_choice {
            true if is_kept => (all, format!(", and keep {whose} data?")),
            true => (all + " and everything", "?".to_owned()),
            false => (all, "?".to_owned()),
        };
        let question = vec![
            plain("Remove "),
            bold(format!("{what}, {bytes}")),
            plain(end),
        ];
        let gone = going.nodes.iter().filter_map(|i| self.app_of(*i));
        let data = gone.filter_map(|app| match apps.len() {
            1 => about_data(app, "Its"),
            _ => about_data(app, &format!("{}'s", app.app.name)),
        });
        let mut more: String = data.collect();
        let mut files = going.nodes.iter().filter(|i| self.app_of(**i).is_none());
        if files.any(|i| goes(*i)) {
            let whose = if apps.len() == 1 { "Its" } else { "Their" };
            more += &format!("{whose} files go to the Trash. ");
        }
        more += &format!("The {app} can't be restored, but you can install {them} again.");
        (question, more)
    }

    /// The names of the apps that go.
    fn apps_in(&self, going: &Going) -> Vec<String> {
        let apps = going.nodes.iter().filter_map(|i| self.app_of(*i));
        apps.map(|app| app.app.name.clone()).collect()
    }
}

/// Why it can't go.
pub fn reason(step: &Step) -> Option<Reason> {
    match step {
        Step::Ready => None,
        Step::Run(command) => {
            let text = format!("Run this yourself: {command}");
            Some(Failure::new(text, "").into())
        }
        Step::Refused(reason) => Some(reason.clone()),
    }
}

pub fn as_json(bytes: u64, moved: &[&Action], left: &[(PathBuf, Reason)]) -> serde_json::Value {
    let left = left.iter().map(
        |(path, reason)| json!({ "path": path.to_string_lossy(), "reason": reason.to_string() }),
    );
    let left: Vec<_> = left.collect();
    json!({ "moved_bytes": bytes, "moved": moved, "left": left })
}
