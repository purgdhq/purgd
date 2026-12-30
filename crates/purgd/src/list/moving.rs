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
        let (plan, moves) = (&going.plan, &going.moves);
        let others = |screen: &Screen| {
            let below = self.below_question(going, screen);
            self.head[..2].len() + 2 + below.len()
        };
        let gap = || vec![Vec::new()];
        let with_rows = |below: Vec<Line>, screen: &Screen| {
            if !has_list {
                return below;
            }
            let rows = moves.moving(others(screen), screen);
            [self.head[..2].to_vec(), gap(), rows, gap(), below].concat()
        };
        let mut results = Vec::new();
        for item in plan.ready().filter(|item| item.is_app()) {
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
                let text = text.iter().cloned();
                with_rows(
                    text.flat_map(|line| screen.fold(line, width)).collect(),
                    screen,
                )
            };
            let action = screen.lend(&engine.stop, &picture, |start| engine.remove(item, start))?;
            moves.set(results.len(), &action.result);
            results.push(action);
        }
        let apps = results.len();
        if apps < plan.ready().count() {
            let picture = |sign: Span, screen: &Screen| {
                with_rows(
                    vec![moves.progress(sign, "Moving to the Trash", screen)],
                    screen,
                )
            };
            let moved = screen.during(&engine.stop, &picture, || {
                let mut number = apps;
                engine.clean(plan, &mut |action| {
                    moves.set(number, &action.result);
                    number += 1;
                })
            })?;
            results.extend(moved);
        }
        let is_done = |number: usize| {
            let result = results.get(number).map(|action| &action.result);
            matches!(result, Some(Status::Done))
        };
        let (bytes, items) = (self.bytes(going, is_done), moves.moved(is_done));
        let refused = self.left.iter().chain(&self.refused).cloned();
        let failed = results.iter().filter_map(|action| match &action.result {
            Status::Failed(why) => Some((action.path.clone(), why.clone().into())),
            _ => None,
        });
        let is_whole = self.left.is_empty()
            && self.refused.is_empty()
            && results.iter().all(|action| action.result == Status::Done);
        let not_tried = plan.ready().skip(results.len());
        if screen.options.json {
            let stopped = || Reason::from(Failure::new("Stopped.", ""));
            let not_tried = not_tried.map(|item| (item.path.clone(), stopped()));
            let left: Vec<_> = refused.chain(failed).chain(not_tried).collect();
            let done = results
                .iter()
                .filter(|action| action.result == Status::Done);
            let (removed, moved): (Vec<_>, Vec<_>) =
                done.partition(|action| action.what == Kind::Remove);
            let removed_bytes = removed.iter().map(|action| action.bytes).sum();
            let mut all = as_json(bytes.saturating_sub(removed_bytes), &moved, &left);
            if !self.apps_in(going).is_empty() {
                all["removed_bytes"] = json!(removed_bytes);
                all["removed"] = json!(removed);
            }
            screen.json(&all);
            return Ok(is_whole);
        }
        let removed = going
            .nodes
            .iter()
            .enumerate()
            .filter(|(number, _)| is_done(*number));
        let removed: Vec<_> = removed.filter_map(|(_, i)| self.app_of(*i)).collect();
        let result = match items {
            0 if !self.apps_in(going).is_empty() => {
                let apps = names(&self.apps_in(going), FEW, " and ");
                vec![bold(format!("{apps} stayed."))]
            }
            _ if !removed.is_empty() => {
                let apps: Vec<_> = removed.iter().map(|app| app.app.name.clone()).collect();
                let text = format!("Removed {}, {}", names(&apps, FEW, " and "), size(bytes));
                vec![green("✓  "), bold(text)]
            }
            0 => vec![bold("Nothing was moved.")],
            _ => {
                let text = format!(
                    "Moved {}, {} to the Trash",
                    size(bytes),
                    count(items, "item")
                );
                vec![green("✓  "), bold(text)]
            }
        };
        if has_list {
            let refused = refused.map(|(path, why)| (self.row_of_path(&path, screen), why));
            let rows = moves.ended(refused.collect(), others(screen), screen);
            let rows = if rows.is_empty() {
                rows
            } else {
                [rows, gap()].concat()
            };
            screen.record(&[self.head[..2].to_vec(), gap(), rows, vec![result]].concat());
        } else {
            screen.print(result);
            let failed = refused.chain(failed);
            let failed = failed.map(|(path, why)| {
                let mut ticked = self.tree.ticked();
                let app =
                    ticked.find(|i| self.tree.is_app(*i) && self.tree.finding(*i).path == path);
                let name = app.map_or_else(|| screen.tidy(&path), |i| self.path_name(i, screen));
                format!("{name} left as is. {why}")
            });
            screen.few(&red("✕  "), failed.collect(), "left as is.");
        }
        match not_tried.count() {
            0 => {}
            1 => screen.warn("Stopped. 1 item stays where it was."),
            left => screen.warn(format!(
                "Stopped. {} stay where they were.",
                count(left, "item")
            )),
        }
        screen.warn_unlogged(&results);
        if items > 0 && plan.may_free_more && !screen.options.quiet {
            let text = "Some of the moved files share space with other files, so more than";
            screen.print([dim(format!("{text} {} may be freed.", size(bytes)))]);
        }
        if !removed.is_empty() {
            self.say_what_stayed(&removed, going, &is_done, screen);
            let is_quiet = screen.options.quiet;
            for action in results.iter().filter(|_| !is_quiet) {
                if let (Some(copy), Some(app)) = (action.copy, &action.app) {
                    let text = format!("   snap kept a copy of the data of {}. ", app.name);
                    let command = format!("sudo snap restore {copy}");
                    screen.print([plain(text + "To get it back: "), bold(command)]);
                }
            }
            if results
                .iter()
                .any(|a| a.what == Kind::Clean && a.result == Status::Done)
            {
                let title = plain("Bring the files back with");
                screen.advise_with(next, &[title], "purgd trash");
            }
            return Ok(is_whole);
        }
        let mut nodes = going.nodes.iter().enumerate();
        // They are often large, and the user moved them for the space.
        if nodes.any(|(number, i)| is_done(number) && self.tree.group(*i) == Group::Unknown) {
            let title = plain("To free the space, empty the Trash with");
            screen.advise_with(next, &[title], "purgd trash");
        }
        Ok(is_whole)
    }

    /// Of the apps that are gone now, what is still in the home.
    fn say_what_stayed(
        &self,
        removed: &[&Leaving],
        going: &Going,
        is_done: &dyn Fn(usize) -> bool,
        screen: &mut Screen,
    ) {
        let gone = going.nodes.iter().enumerate();
        let gone = gone.filter(|(number, _)| is_done(*number));
        let gone: u64 = gone.map(|(_, i)| self.tree.finding(*i).freed).sum();
        let is_removed = |app: &Leaving| removed.iter().any(|other| std::ptr::eq(*other, app));
        let leavers = self.tree.found.apps.iter();
        let leavers = leavers.filter(|leaver| is_removed(&leaver.app));
        let items = leavers.flat_map(|leaver| &leaver.items);
        let all: u64 = items
            .map(|item| self.tree.report.items[*item].finding.freed)
            .sum();
        let left = all.saturating_sub(gone);
        if left > 0 && !screen.options.quiet {
            let whose = if removed.len() == 1 { "Its" } else { "Their" };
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
