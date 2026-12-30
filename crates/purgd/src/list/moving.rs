//! What is ticked, as the plan has it: the question about it, and its move to the Trash.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use purgd_core::clean::{Plan, PlanItem, Step};
use purgd_core::engine::{Engine, Failure, Group, Leaving, Reason};
use purgd_core::store::{Action, Status, What as Kind};
use serde_json::json;

use super::List;
use super::tree::What;
use crate::Outcome;
use crate::moves::{Moves, Row};
use crate::remove::about_data;
use crate::screen::{FEW, Line, NAME, Screen, Span, Style, bold, dim, green, next, plain, red};
use crate::text::{count, names, size, width_of};

/// What was ticked, once that was checked.
pub(super) struct Going {
    plan: Plan,
    /// For each thing in the plan that can go, where it is in the tree.
    nodes: Vec<usize>,
    pub(super) moves: Moves,
    pub(super) button: usize,
}

impl Going {
    pub(super) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// What became of it.
struct Gone<'l> {
    going: &'l Going,
    /// Shorter than what was planned if it was stopped.
    results: Vec<Action>,
    /// What didn't go although it was tried or named.
    refused: Vec<(PathBuf, Reason)>,
    failed: Vec<(PathBuf, Reason)>,
    /// The apps that were removed.
    apps: Vec<&'l Leaving>,
    /// Free again, also from the apps.
    bytes: u64,
}

impl Gone<'_> {
    fn is_done(&self, number: usize) -> bool {
        let result = self.results.get(number).map(|action| &action.result);
        matches!(result, Some(Status::Done))
    }

    fn not_tried(&self) -> impl Iterator<Item = &PlanItem> {
        self.going.plan.ready().skip(self.results.len())
    }

    /// Whether all of it went.
    fn is_whole(&self) -> bool {
        let mut results = self.results.iter();
        self.refused.is_empty() && results.all(|action| action.result == Status::Done)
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
            let is_app = |i: &usize| !self.tree.is_app(*i);
            (is_app(one), b, path(one)).cmp(&(is_app(other), a, path(other)))
        });
        let places: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(at, (i, _))| (*i, at))
            .collect();
        let order = nodes.iter().map(|i| places[&row_of(i)]).collect();
        let going = Going {
            moves: Moves::new(self.names(rows, screen), order),
            plan,
            nodes,
            button: 0,
        };
        (going, refused)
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
        let has_app = rows.iter().any(|(i, _)| self.tree.is_app(*i));
        let widest = names.iter().map(|name| width_of(name)).max().unwrap_or(0);
        let rows = rows.into_iter().zip(&names).map(|((i, bytes), name)| {
            let name = match number[&**name] {
                1 => name.clone(),
                _ => screen.tidy(&self.tree.finding(i).path),
            };
            let note = match self.app_of(i) {
                Some(app) => format!("removed with {}", app.app.tool.name()),
                None if has_app => "to the Trash".to_owned(),
                None => String::new(),
            };
            let space = widest.saturating_sub(width_of(&name)).min(NAME);
            let note = match note.is_empty() {
                true => note,
                false => " ".repeat(space) + &note,
            };
            Row { bytes, name, note }
        });
        rows.collect()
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
        let is_part = matches!(self.tree.node(i).what, What::Part(_));
        match self.tree.outer(i).filter(|_| is_part) {
            Some(outer) => {
                format!("{}/{}", self.path_name(outer, screen), self.name(i, screen))
            }
            None => self.name(i, screen),
        }
    }

    /// The space that is free again if only those things move that this says yes to.
    fn bytes(&self, going: &Going, moves: impl Fn(usize) -> bool) -> u64 {
        let (mut whole, mut parts) = (Vec::new(), 0);
        let units = going.plan.ready().zip(&going.nodes).enumerate();
        for (_, (PlanItem { bytes, .. }, i)) in units.filter(|(number, _)| moves(*number)) {
            match self.tree.node(*i).what {
                What::Item(item) => whole.push((item, *bytes)),
                What::Part(_) => parts += bytes,
                What::Copies(_) => {}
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
            match self.tree.node(i).what {
                What::Item(item) => whole.push((item, self.tree.finding(i).freed)),
                What::Part(_) => parts += self.tree.finding(i).freed,
                What::Copies(_) => {}
            }
            rows.insert(self.tree.goes_as(i));
        }
        let bytes = self.tree.found.bytes(&whole) + parts;
        format!("{}, {}", count(rows.len(), "item"), size(bytes))
    }

    /// Only what goes, all of it.
    pub(super) fn question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let (head, below) = (self.head(screen), self.below_question(going, screen));
        let rows = going.moves.asked(head.len() + 2 + below.len(), screen);
        let gap = vec![Vec::new()];
        [head, gap.clone(), rows, gap, below].concat()
    }

    fn below_question(&self, going: &Going, screen: &Screen) -> Vec<Line> {
        let bytes = size(self.bytes(going, |_| true));
        let apps = self.apps_in(going);
        let (question, more, yes) = match &apps[..] {
            [] => {
                let what = format!("{}, {bytes}", count(going.moves.len(), "item"));
                let question = [plain("Move "), bold(what), plain(" to the Trash?")];
                (question, String::new(), "Move to Trash")
            }
            apps => {
                let what = format!("{}, {bytes}", names(apps, apps.len(), " and "));
                let more = match apps.len() {
                    1 => "The app can't be restored from the Trash. You can install it again.",
                    _ => "The apps can't be restored from the Trash. You can install them again.",
                };
                let gone = going.nodes.iter().filter_map(|i| self.app_of(*i));
                let data = gone.filter_map(|app| match apps.len() {
                    1 => about_data(app, "Its"),
                    _ => about_data(app, &format!("{}'s", app.app.name)),
                });
                let more = data.collect::<String>() + more;
                ([plain("Remove "), bold(what), plain("?")], more, "Remove")
            }
        };
        let buttons = [(Style::Danger, yes), (Style::Button, "Cancel")];
        let width = screen.width.saturating_sub(1);
        let mut lines = Vec::new();
        if let Some(note) = &self.note {
            lines.extend(screen.fold(note.clone(), width));
            lines.push(Vec::new());
        }
        lines.extend(self.notes(screen));
        let keys = "Enter confirms, Esc edits the list";
        lines.extend(screen.question(&question, &more, &buttons, going.button, keys));
        lines
    }

    /// The names of the apps that go.
    fn apps_in(&self, going: &Going) -> Vec<String> {
        let apps = going.nodes.iter().filter_map(|i| self.app_of(*i));
        apps.map(|app| app.app.name.clone()).collect()
    }

    /// Moves what was planned. Returns whether all of it moved.
    pub(super) fn clean(&self, going: &Going, engine: &Engine, screen: &mut Screen) -> Outcome {
        let has_list = screen.has_room_for_more();
        let mut results = self.remove_apps(going, has_list, engine, screen)?;
        if results.len() < going.plan.ready().count() {
            results.extend(self.move_files(going, has_list, results.len(), engine, screen)?);
        }
        let gone = self.gone(going, results);
        if screen.options.json {
            screen.json(&self.gone_as_json(&gone));
            return Ok(gone.is_whole());
        }
        self.say_result(&gone, has_list, screen);
        self.say_what_is_left(&gone, screen);
        Ok(gone.is_whole())
    }

    /// The lines around the rows while it runs.
    fn around(&self, going: &Going, screen: &Screen) -> usize {
        self.head[..2].len() + 2 + self.below_question(going, screen).len()
    }

    /// The picture while it runs. Without a list, it is only what is below the rows.
    fn with_rows(
        &self,
        going: &Going,
        has_list: bool,
        below: Vec<Line>,
        screen: &Screen,
    ) -> Vec<Line> {
        if !has_list {
            return below;
        }
        let rows = going.moves.moving(self.around(going, screen), screen);
        let gap = vec![Vec::new()];
        [self.head[..2].to_vec(), gap.clone(), rows, gap, below].concat()
    }

    /// One after the other, as each can ask for the password.
    fn remove_apps(
        &self,
        going: &Going,
        has_list: bool,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Vec<Action>, Failure> {
        let mut results = Vec::new();
        for item in going.plan.ready().filter(|item| item.is_app()) {
            if screen.is_stopped {
                break;
            }
            let app = item.app.iter().map(|app| &app.app);
            let texts = app.map(|app| {
                let text = format!("{} removes {}.", app.tool.name(), app.name);
                let more = " If your system asks for your password, purgd never sees it.";
                vec![dim("·  "), bold(text), dim(more)]
            });
            let text: Vec<Line> = texts.collect();
            let picture = |screen: &Screen| {
                let width = screen.width.saturating_sub(1);
                let lines = text.iter().cloned();
                let lines = lines.flat_map(|line| screen.fold(line, width)).collect();
                self.with_rows(going, has_list, lines, screen)
            };
            let action = screen.lend(&engine.stop, &picture, |start| engine.remove(item, start))?;
            going.moves.set(results.len(), &action.result);
            results.push(action);
        }
        Ok(results)
    }

    /// What is after the `apps` in the plan.
    fn move_files(
        &self,
        going: &Going,
        has_list: bool,
        apps: usize,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Vec<Action>, Failure> {
        let moves = &going.moves;
        let picture = |sign: Span, screen: &Screen| {
            let progress = moves.progress(sign, "Moving to the Trash", screen);
            self.with_rows(going, has_list, vec![progress], screen)
        };
        screen.during(&engine.stop, &picture, || {
            let mut number = apps;
            engine.clean(&going.plan, &mut |action| {
                moves.set(number, &action.result);
                number += 1;
            })
        })
    }

    fn gone<'l>(&'l self, going: &'l Going, results: Vec<Action>) -> Gone<'l> {
        let failed = results.iter().filter_map(|action| match &action.result {
            Status::Failed(why) => Some((action.path.clone(), why.clone().into())),
            _ => None,
        });
        let mut gone = Gone {
            going,
            refused: self.left.iter().chain(&self.refused).cloned().collect(),
            failed: failed.collect(),
            results,
            apps: Vec::new(),
            bytes: 0,
        };
        gone.bytes = self.bytes(going, |number| gone.is_done(number));
        let done = going.nodes.iter().enumerate();
        let done = done.filter(|(number, _)| gone.is_done(*number));
        gone.apps = done.filter_map(|(_, i)| self.app_of(*i)).collect();
        gone
    }

    fn gone_as_json(&self, gone: &Gone) -> serde_json::Value {
        let stopped = || Reason::from(Failure::new("Stopped.", ""));
        let not_tried = gone.not_tried().map(|item| (item.path.clone(), stopped()));
        let left = gone.refused.iter().chain(&gone.failed).cloned();
        let left: Vec<_> = left.chain(not_tried).collect();
        let done = gone.results.iter();
        let done = done.filter(|action| action.result == Status::Done);
        let (removed, moved): (Vec<_>, Vec<_>) =
            done.partition(|action| action.what == Kind::Remove);
        let removed_bytes = removed.iter().map(|action| action.bytes).sum();
        let mut all = as_json(gone.bytes.saturating_sub(removed_bytes), &moved, &left);
        if !self.apps_in(gone.going).is_empty() {
            all["removed_bytes"] = json!(removed_bytes);
            all["removed"] = json!(removed);
        }
        all
    }

    /// "Moved 14.8 GB, 18 items to the Trash".
    fn result(&self, gone: &Gone) -> Line {
        let bytes = size(gone.bytes);
        let items = gone.going.moves.moved(|number| gone.is_done(number));
        let apps = self.apps_in(gone.going);
        let text = match items {
            0 if !apps.is_empty() => {
                return vec![bold(format!("{} stayed.", names(&apps, FEW, " and ")))];
            }
            _ if !gone.apps.is_empty() => {
                let apps: Vec<_> = gone.apps.iter().map(|app| app.app.name.clone()).collect();
                format!("Removed {}, {bytes}", names(&apps, FEW, " and "))
            }
            0 => return vec![bold("Nothing was moved.")],
            _ => format!("Moved {bytes}, {} to the Trash", count(items, "item")),
        };
        vec![green("✓  "), bold(text)]
    }

    /// What went, and why the rest didn't.
    fn say_result(&self, gone: &Gone, has_list: bool, screen: &mut Screen) {
        let result = self.result(gone);
        let refused = gone.refused.iter().cloned();
        if has_list {
            let refused = refused.map(|(path, why)| (self.row_of_path(&path, screen), why));
            let around = self.around(gone.going, screen);
            let mut rows = gone.going.moves.ended(refused.collect(), around, screen);
            if !rows.is_empty() {
                rows.push(Vec::new());
            }
            let head = [self.head[..2].to_vec(), vec![Vec::new()]].concat();
            screen.record(&[head, rows, vec![result]].concat());
        } else {
            screen.print(result);
            let stayed = refused.chain(gone.failed.iter().cloned());
            let stayed = stayed.map(|(path, why)| {
                let mut ticked = self.tree.ticked();
                let app =
                    ticked.find(|i| self.tree.is_app(*i) && self.tree.finding(*i).path == path);
                let name = app.map_or_else(|| screen.tidy(&path), |i| self.path_name(i, screen));
                format!("{name} left as is. {why}")
            });
            screen.few(&red("✕  "), stayed.collect(), "left as is.");
        }
        match gone.not_tried().count() {
            0 => {}
            1 => screen.warn("Stopped. 1 item stays where it was."),
            left => screen.warn(format!(
                "Stopped. {} stay where they were.",
                count(left, "item")
            )),
        }
        screen.warn_unlogged(&gone.results);
    }

    /// What is still there, and what the user can do about it.
    fn say_what_is_left(&self, gone: &Gone, screen: &mut Screen) {
        let is_quiet = screen.options.quiet;
        let mut done = (0..gone.results.len()).filter(|number| gone.is_done(*number));
        if done.clone().next().is_some() && gone.going.plan.may_free_more && !is_quiet {
            let text = "Some of the moved files share space with other files, so more than";
            let bytes = size(gone.bytes);
            screen.print([dim(format!("{text} {bytes} may be freed."))]);
        }
        if gone.apps.is_empty() {
            // They are often large, and the user moved them for the space.
            if done.any(|number| self.tree.group(gone.going.nodes[number]) == Group::Unknown) {
                let title = plain("To free the space, empty the Trash with");
                screen.advise_with(next, &[title], "purgd trash");
            }
            return;
        }
        self.say_what_stayed(gone, screen);
        for action in gone.results.iter().filter(|_| !is_quiet) {
            if let (Some(copy), Some(app)) = (action.copy, &action.app) {
                let text = format!("   snap kept a copy of the data of {}. ", app.name);
                let command = format!("sudo snap restore {copy}");
                screen.print([plain(text + "To get it back: "), bold(command)]);
            }
        }
        if done.any(|number| gone.results[number].what == Kind::Clean) {
            let title = plain("Bring the files back with");
            screen.advise_with(next, &[title], "purgd trash");
        }
    }

    /// Of the apps that are gone now, what is still in the home.
    fn say_what_stayed(&self, gone: &Gone, screen: &mut Screen) {
        let nodes = gone.going.nodes.iter().enumerate();
        let nodes = nodes.filter(|(number, _)| gone.is_done(*number));
        let moved: u64 = nodes.map(|(_, i)| self.tree.finding(*i).freed).sum();
        let is_removed = |app: &Leaving| gone.apps.iter().any(|other| std::ptr::eq(*other, app));
        let leavers = self.tree.found.apps.iter();
        let leavers = leavers.filter(|leaver| is_removed(&leaver.app));
        let items = leavers.flat_map(|leaver| &leaver.items);
        let all: u64 = items
            .map(|item| self.tree.report.items[*item].finding.freed)
            .sum();
        let left = all.saturating_sub(moved);
        if left > 0 && !screen.options.quiet {
            let whose = if gone.apps.len() == 1 { "Its" } else { "Their" };
            let text = format!("   {whose} other files stayed, {}.", size(left));
            screen.print([plain(text)]);
        }
    }

    /// For what was named or ticked and didn't go.
    fn row_of_path(&self, path: &Path, screen: &Screen) -> Row {
        let mut ticked = self.tree.ticked();
        if let Some(i) = ticked.find(|i| self.tree.finding(*i).path == path) {
            let name = self.path_name(i, screen);
            let bytes = self.tree.finding(i).freed;
            let note = String::new();
            return Row { bytes, name, note };
        }
        let mut items = self.tree.report.items.iter();
        let item = items.find(|item| item.finding.path == path);
        Row {
            bytes: item.map_or(0, |item| item.finding.freed),
            name: item.map_or_else(|| screen.tidy(path), |item| item.finding.entry.name.clone()),
            note: String::new(),
        }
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
