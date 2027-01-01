//! Carries out what the user agreed to, and says what became of it.

use std::path::{Path, PathBuf};

use purgd_core::clean::PlanItem;
use purgd_core::engine::{Engine, Failure, Group, Leaving, Reason};
use purgd_core::store::{Action, Status, What as Kind};
use serde_json::json;

use super::{Going, List, as_json};
use crate::duplicates;
use crate::list::End;
use crate::list::stay::Next;
use crate::moves::Row;
use crate::rounds::{Round, Rounds, Tried, Verb};
use crate::screen::{FEW, Line, Screen, Span, bold, dim, green, next, plain, red, width_of_line};
use crate::text::{count, names, size};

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
    /// Why the rest wasn't tried, if it isn't the user who stopped it.
    refusal: Option<Failure>,
}

/// The end of each thing that was tried, and why the rest wasn't.
type Done = (Vec<Action>, Option<Failure>);

pub(in crate::list) fn say_more_is_free(bytes: u64, screen: &mut Screen) {
    let text = "Some of the moved files share space with other files, so more than";
    if !screen.options.quiet {
        screen.print([dim(format!("{text} {} may be freed.", size(bytes)))]);
    }
}

pub(in crate::list) fn advise_trash(screen: &mut Screen) {
    let title = plain("To free the space, empty the Trash with");
    screen.advise_with(next, &[title], "purgd trash");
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
        self.refused.is_empty()
            && self.refusal.is_none()
            && results.all(|action| action.result == Status::Done)
    }
}

impl List<'_> {
    /// Moves what was planned.
    pub(in crate::list) fn clean(
        &mut self,
        going: &Going,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<End, Failure> {
        let done = self.act(going, engine, screen)?;
        if !self.stays || screen.is_stopped {
            self.rounds.tell(screen);
            self.rounds = Rounds::default();
            return Ok(End::Cleaned(self.say(going, done, screen)));
        }
        let gone = self.gone(going, done);
        let last = going
            .moves
            .progress(green("✓"), "Moving to the Trash", screen);
        let (is_whole, round) = (gone.is_whole(), self.round(&gone, screen));
        let next = Next {
            picture: self.with_rows(going, screen.has_room_for_more(), vec![last], screen),
            spot: self.spot(),
            actions: gone.results,
        };
        self.next = Some((next, round));
        Ok(End::Cleaned(is_whole))
    }

    pub(in crate::list) fn act(
        &self,
        going: &Going,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Result<Done, Failure> {
        let has_list = screen.has_room_for_more();
        let mut results = self.remove_apps(going, has_list, engine, screen)?;
        let mut files = going.plan.ready().filter(|item| !item.is_app());
        if files.any(|item| item.system().is_none()) {
            results.extend(self.move_files(going, has_list, results.len(), engine, screen)?);
        }
        let refusal = self.clean_system(going, has_list, &mut results, engine, screen);
        Ok((results, refusal))
    }

    /// The end of a clean without a list after it. Returns whether all of it moved.
    pub(in crate::list) fn say(&self, going: &Going, done: Done, screen: &mut Screen) -> bool {
        let gone = self.gone(going, done);
        if screen.options.json {
            screen.json(&self.gone_as_json(&gone));
            return gone.is_whole();
        }
        self.say_result(&gone, screen.has_room_for_more(), screen);
        self.say_what_is_left(&gone, screen);
        gone.is_whole()
    }

    /// The same for the line above the list.
    fn round(&self, gone: &Gone, screen: &Screen) -> Round {
        let numbers = (0..gone.results.len()).filter(|number| gone.is_done(*number));
        let mut rows = Vec::new();
        for number in numbers.clone() {
            let row = self.tree.goes_as(gone.going.nodes[number]);
            if !rows.contains(&row) {
                rows.push(row);
            }
        }
        let done = rows.into_iter().map(|i| Tried {
            path: self.tree.finding(i).path.clone(),
            name: match self.tree.group(i) {
                Group::Unknown => screen.tidy(&self.tree.finding(i).path),
                _ => self.path_name(i, screen),
            },
        });
        let refusal = gone.refusal.iter();
        let not_tried = refusal.flat_map(|why| {
            let left = gone.not_tried();
            left.map(|item| {
                (
                    item.path.clone(),
                    Failure::new(why.error.clone(), "").into(),
                )
            })
        });
        let stayed = gone.refused.iter().chain(&gone.failed).cloned();
        let stayed = stayed.chain(not_tried).map(|(path, why)| {
            let name = self.row_of_path(&path, screen).name;
            (Tried { path, name }, why.to_string())
        });
        let unlogged = gone.results.iter().filter(|one| one.unlogged.is_some());
        Round {
            verb: match self.goes_for_good(gone.going) {
                true => Verb::Cleaned,
                false => Verb::Moved,
            },
            done: done.collect(),
            bytes: gone.bytes,
            stayed: stayed.collect(),
            unlogged: unlogged.cloned().collect(),
            hints_trash: self.hints_trash(gone),
            may_free_more: gone.going.plan.may_free_more && numbers.count() > 0,
        }
    }

    /// What is Safe is often made again, but the rest is moved for the space.
    fn hints_trash(&self, gone: &Gone) -> bool {
        let mut done = (0..gone.results.len()).filter(|number| gone.is_done(*number));
        let has_apps = !self.tree.found.apps.is_empty();
        done.any(|number| has_apps || self.tree.group(gone.going.nodes[number]) == Group::Unknown)
    }

    /// The lines around the rows while it runs.
    fn around(&self, going: &Going, screen: &Screen) -> usize {
        self.start().len() + 2 + self.below_question(going, screen).len()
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
        [self.start().to_vec(), gap.clone(), rows, gap, below].concat()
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
            let texts = app.map(|app| format!("{} removes {}.", app.tool.name(), app.name));
            let text = texts.collect::<String>();
            let picture = |screen: &Screen| self.lent(going, has_list, &text, screen);
            let action = screen.lend(&engine.stop, &picture, |start| engine.remove(item, start))?;
            going.moves.set(results.len(), &action.result);
            results.push(action);
        }
        Ok(results)
    }

    /// While another program does this, which can ask for the password.
    fn lent(&self, going: &Going, has_list: bool, text: &str, screen: &Screen) -> Vec<Line> {
        let start = vec![dim("·  "), bold(text)];
        let more = dim(" purgd never sees your password.");
        let line = [start.clone(), vec![more.clone()]].concat();
        let lines = match width_of_line(&line) < screen.width {
            true => vec![line],
            false => {
                let start = screen.fold(start, screen.width.saturating_sub(1));
                [start, vec![vec![plain("  "), more]]].concat()
            }
        };
        self.with_rows(going, has_list, lines, screen)
    }

    /// What is last in the plan. Returns why it ended early: after a no to one password, purgd
    /// doesn't ask for the others.
    fn clean_system(
        &self,
        going: &Going,
        has_list: bool,
        results: &mut Vec<Action>,
        engine: &Engine,
        screen: &mut Screen,
    ) -> Option<Failure> {
        for items in going.plan.of_system() {
            if screen.is_stopped {
                break;
            }
            let all: Vec<_> = items.iter().map(|item| item.entry.name.clone()).collect();
            let (tool, all) = (engine.tool_for(items[0]), names(&all, FEW));
            let text = format!("{tool} deletes {all} for good.");
            let picture = |screen: &Screen| self.lent(going, has_list, &text, screen);
            let cleaned = screen.lend(&engine.stop, &picture, |start| {
                engine.clean_system(&items, start)
            });
            for action in cleaned.actions {
                match action.result {
                    Status::Done => going.moves.set_freed(results.len(), action.bytes),
                    _ => going.moves.set(results.len(), &action.result),
                }
                results.push(action);
            }
            if cleaned.refusal.is_some() {
                return cleaned.refusal.filter(|_| !screen.is_stopped);
            }
        }
        None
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

    fn gone<'l>(&'l self, going: &'l Going, (results, refusal): Done) -> Gone<'l> {
        let failed = results.iter().filter_map(|action| match &action.result {
            Status::Failed(why) => Some((action.path.clone(), why.clone().into())),
            _ => None,
        });
        let mut gone = Gone {
            going,
            refused: [self.left.clone(), self.refused()].concat(),
            failed: failed.collect(),
            results,
            apps: Vec::new(),
            bytes: 0,
            refusal,
        };
        // Of what went for good it was measured.
        let is_measured = |number: usize| {
            let action = gone.results.get(number);
            action.is_some_and(|action| action.what == Kind::Delete)
        };
        let measured = gone
            .results
            .iter()
            .filter(|action| action.what == Kind::Delete);
        gone.bytes = measured.map(|action| action.bytes).sum::<u64>()
            + self.bytes(going, |number| gone.is_done(number) && !is_measured(number));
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
                return vec![bold(format!("{} stayed.", names(&apps, FEW)))];
            }
            _ if !gone.apps.is_empty() => {
                let apps: Vec<_> = gone.apps.iter().map(|app| app.app.name.clone()).collect();
                format!("Removed {}, {bytes}", names(&apps, FEW))
            }
            0 if self.goes_for_good(gone.going) => return vec![bold("Nothing was cleaned.")],
            0 => return vec![bold("Nothing was moved.")],
            _ if self.goes_for_good(gone.going) => {
                format!("Cleaned {}, {bytes}", count(items, "item"))
            }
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
            let head = [self.start().to_vec(), vec![Vec::new()]].concat();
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
        let left = gone.not_tried().count();
        if let Some(why) = &gone.refusal {
            let stays = if left == 1 { "stays" } else { "stay" };
            let why = why.error.trim_end_matches('.');
            let text = format!("{why}, so {} {stays}.", count(left, "item"));
            screen.warn(text);
            return screen.warn_unlogged(&gone.results);
        }
        match left {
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
        if done.clone().next().is_some() && gone.going.plan.may_free_more {
            say_more_is_free(gone.bytes, screen);
        }
        let duplicates = match self.hints_duplicates && done.clone().next().is_some() {
            true => duplicates::left(self.tree.report),
            false => 0,
        };
        if duplicates > 0 {
            return duplicates::advise("You also have", duplicates, screen);
        }
        let gone_apps = done.clone().filter_map(|number| {
            let finding = self.tree.finding(gone.going.nodes[number]);
            let app = finding.app.as_deref();
            app.filter(|app| finding.path == Path::new(&app.app.package))
        });
        for link in gone_apps.flat_map(|app| &app.links).filter(|_| !is_quiet) {
            let link = screen.tidy(link);
            screen.print([dim(format!("The link {link} leads nowhere now."))]);
        }
        if gone.apps.is_empty() {
            if self.hints_trash(gone) {
                advise_trash(screen);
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
            let text = format!("   {whose} other files stayed, {}. ", size(left));
            screen.print([plain(text + "To delete them: "), bold("purgd remove")]);
        }
    }

    /// For what was named or ticked and didn't go.
    fn row_of_path(&self, path: &Path, screen: &Screen) -> Row {
        let mut ticked = self.tree.ticked();
        let mut items = self.tree.report.items.iter();
        let (bytes, name) = if let Some(i) = ticked.find(|i| self.tree.finding(*i).path == path) {
            (self.tree.finding(i).freed, self.path_name(i, screen))
        } else if let Some(item) = items.find(|item| item.finding.path == path) {
            (item.finding.freed, item.finding.entry.name.clone())
        } else {
            (0, screen.tidy(path))
        };
        Row {
            bytes,
            name,
            note: String::new(),
            needs_look: false,
        }
    }
}
