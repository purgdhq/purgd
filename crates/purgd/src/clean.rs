use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Args;
use purgd_core::catalog::Clean;
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Failure, Found, Group, Reason, Report};
use purgd_core::store::{Action, Status};
use serde_json::json;

use crate::Outcome;
use crate::explain::comparing;
use crate::keys::Key;
use crate::rules::mistake;
use crate::scan::{all_tidy, go_on, look, of, unchecked};
use crate::screen::{
    FEW, Line, Pick, Screen, Span, Style, around, bold, column, count, cut, dim, green, label,
    picking, plain, quote, red, shorten, size, turn, yellow,
};
use crate::steps;

#[derive(Args)]
pub struct CleanArgs {
    /// Names or paths from `purgd scan --all`. Without any, all Safe items
    items: Vec<String>,
    /// Move Safe items without asking
    #[arg(long, conflicts_with = "review")]
    yes: bool,
    /// Also offer this item, which needs a look first
    #[arg(long, value_name = "ITEM")]
    review: Vec<String>,
}

struct View<'v> {
    found: &'v Found<'v>,
    report: &'v Report<'v>,
    /// Items that can go, with the space that each gives back.
    ready: Vec<(usize, u64)>,
    left: Vec<(usize, Reason)>,
    is_all: bool,
}

/// What happens to the items of the plan after a yes.
struct Moves {
    is_asked: bool,
    /// One for each of `View::ready`.
    states: Mutex<Vec<State>>,
    /// The places of what moves in `View::ready`, in the order in which it moves.
    order: Vec<usize>,
    /// The rows on the screen. They only change to show the next item.
    shown: Cell<Range<usize>>,
}

#[derive(Clone)]
enum State {
    NotChosen,
    Waiting,
    Moved,
    Failed(Reason),
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    if let Some(error) = engine.rules_error() {
        let title = "Nothing was cleaned: your rules file has a mistake.";
        return mistake(screen, error, title, "purgd clean");
    }
    let (found, mut steps) = look(engine, screen)?;
    let report = found.report();
    let find = |texts: &[String]| -> Result<Vec<usize>, Failure> {
        let texts = texts.iter();
        texts.map(|text| report.find(text, &screen.home)).collect()
    };
    let (mut chosen, looked_at) = (find(&args.items)?, find(&args.review)?);
    chosen.extend(&looked_at);
    let is_all = chosen.is_empty();
    let mut confirmed: HashSet<_> = looked_at.into_iter().collect();
    let review = of(&report, Group::Review);
    if !args.yes {
        confirmed.extend(review.iter().filter(|i| report.items[**i].reviewed));
    }
    if is_all {
        chosen = of(&report, Group::Safe);
        chosen.extend(review.iter().filter(|i| confirmed.contains(i)));
    }
    let mut seen = HashSet::new();
    chosen.retain(|item| seen.insert(*item));
    // They also move in this order.
    chosen.sort_by_key(|i| {
        let item = &report.items[*i];
        (item.group != Group::Safe, Reverse(item.finding.freed), *i)
    });

    let is_checked = AtomicBool::new(false);
    let checking = || match is_checked.load(Ordering::Relaxed) {
        true => vec![steps::Step::done("Checked what is in use", Vec::new())],
        false => vec![steps::Step::now("Checking what is in use", Vec::new())],
    };
    let plan = steps.run(engine, screen, &checking, || {
        let plan = found.plan(&seen, &confirmed);
        is_checked.store(true, Ordering::Relaxed);
        Ok(plan)
    })?;
    go_on(engine)?;
    let mut view = View {
        found: &found,
        report: &report,
        ready: Vec::new(),
        left: Vec::new(),
        is_all,
    };
    let reasons = chosen.into_iter();
    let mut reasons: Vec<_> = reasons
        .map(|item| (item, view.reason(&plan, item, screen)))
        .collect();
    let copies = reasons.iter_mut().filter(|(item, reason)| {
        reason.is_ok() && report.items[*item].finding.may_be_copy_of.is_some()
    });
    let copies: Vec<_> = copies.collect();
    let sizes = copies
        .iter()
        .map(|(item, _)| report.items[*item].finding.freed);
    let bytes = (!copies.is_empty()).then(|| sizes.sum());
    comparing(engine, screen, &mut steps, bytes, |progress| {
        let mut before = 0;
        for (item, reason) in copies {
            let item = &report.items[*item];
            if let Err(why) = found.compare(item, &|bytes| progress(before + bytes)) {
                *reason = Err(why.into());
            }
            before += item.finding.freed;
        }
        Ok(())
    })?;
    go_on(engine)?;
    for (item, reason) in reasons {
        match reason {
            Ok(bytes) => view.ready.push((item, bytes)),
            Err(reason) => view.left.push((item, reason)),
        }
    }
    if view.ready.is_empty() {
        return view.nothing(screen);
    }
    let ready = view.ready.iter();
    let is_on = ready.map(|(item, _)| !is_all || report.items[*item].group == Group::Safe);
    let mut pick = Pick::new(is_on.collect(), !args.yes && screen.can_ask);
    let is_asked = !args.yes;
    if !args.yes {
        if is_all {
            let others = review.iter().filter(|i| !confirmed.contains(i));
            let others = others.map(|item| (*item, view.look_first(*item, screen)));
            view.left.extend(others.collect::<Vec<_>>());
        }
        if screen.options.json || !screen.can_ask {
            if !screen.options.json {
                screen.print_all(view.plan(&pick, None, screen, Vec::new()));
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        let picture = |pick: &Pick, screen: &Screen| view.picture(pick, screen);
        if screen.ask(&mut pick, &picture, &press) != Some(true) {
            screen.print([dim("Nothing was moved.")]);
            return Ok(true);
        }
    }
    let picked = pick.ticked(&view.ready).map(|(item, _)| *item).collect();
    let plan = found.plan(&picked, &confirmed);
    let moves = view.moves(&plan, &pick, is_asked, screen);
    let has_list = screen.has_room_for_more();
    let picture = |sign: Span, screen: &Screen| {
        let progress = moves.progress(sign, screen);
        match has_list {
            true => view.moving(&pick, &moves, screen, progress),
            false => vec![progress],
        }
    };
    let places = view.ready.iter().enumerate();
    let places = places.map(|(i, (item, _))| (&*report.items[*item].finding.path, i));
    let places: HashMap<_, _> = places.collect();
    let results = screen.during(&engine.stop, &picture, || {
        engine.clean(&plan, &mut |action| {
            if let Some(i) = places.get(&*action.path) {
                moves.states.lock().unwrap()[*i] = match &action.result {
                    Status::Failed(why) => State::Failed(why.clone().into()),
                    _ => State::Moved,
                };
            }
        })
    })?;
    let list = has_list.then_some((&pick, &moves));
    view.finish(&plan, &results, is_asked, list, screen)
}

fn press(pick: &mut Pick, key: Key) -> Option<bool> {
    pick.press(key);
    match turn(&mut pick.button, 2, key) {
        true if pick.button == 1 => Some(false),
        true => pick.is_on.contains(&true).then_some(true),
        false => None,
    }
}

impl Moves {
    fn progress(&self, sign: Span, screen: &Screen) -> Line {
        let states = self.states.lock().unwrap();
        let waiting = self.order.iter();
        let waiting = waiting.filter(|i| matches!(states[**i], State::Waiting));
        let all = self.order.len();
        let done = all - waiting.count();
        // One mark for each, as long as that fits.
        let cells = all.min(20);
        let full = done * cells / all.max(1);
        let marks = [green("▪".repeat(full)), dim("▫".repeat(cells - full))];
        let text = format!("{done} of {all}");
        let long = dim(format!("  {text}, each checked again first"));
        let details = [
            [&marks[..], &[long]].concat(),
            [&marks[..], &[dim(format!("  {text}"))]].concat(),
            vec![dim(text)],
        ];
        let start = vec![sign, plain("  Moving to the Trash  ")];
        [start, screen.first_that_fits(&details, 24)].concat()
    }

    /// Moves the rows on the screen no further than needed for the next item.
    fn follow(&self, room: usize, at: usize, length: usize) -> (usize, String) {
        let states = self.states.lock().unwrap();
        let mut order = self.order.iter();
        let next = order.find(|i| matches!(states[**i], State::Waiting));
        let shown = self.shown.take();
        let first = match shown.is_empty() {
            true => around(at, length, room),
            false => shown.start.min(length - room),
        };
        let first = match next {
            Some(next) => first.clamp((next + 1).saturating_sub(room), *next),
            None => first,
        };
        self.shown.set(first..first + room);
        (first, format!("{} more not shown", length - room))
    }

    /// What failed, but isn't in a row on the screen.
    fn out_of_view(&self, view: &View) -> Vec<(usize, Reason)> {
        let (states, shown) = (self.states.lock().unwrap(), self.shown.take());
        // Empty if all of them fit.
        let is_hidden = |i: &usize| !shown.is_empty() && !shown.contains(i);
        let failed = states.iter().enumerate().filter(|(i, _)| is_hidden(i));
        let failed = failed.filter_map(|(i, state)| match state {
            State::Failed(why) => Some((view.ready[i].0, why.clone())),
            _ => None,
        });
        failed.collect()
    }
}

impl View<'_> {
    fn path(&self, item: usize, screen: &Screen) -> String {
        screen.tidy(&self.report.items[item].finding.path)
    }

    fn look_first(&self, item: usize, screen: &Screen) -> Reason {
        if self.report.items[item].finding.clean != Some(Clean::Trash) {
            return Failure::new("purgd never cleans all of it.", "").into();
        }
        let short = self.report.short(item, &screen.home);
        let text = format!("Needs a look first: purgd explain {}", quote(&short));
        Failure::new(text, "").into()
    }

    /// `Ok` is the space that it gives back, `Err` why it has to stay.
    fn reason(&self, plan: &Plan, item: usize, screen: &Screen) -> Result<u64, Reason> {
        let path = &self.report.items[item].finding.path;
        let Some(planned) = plan.items.iter().find(|planned| planned.path == *path) else {
            return Err(Failure::new("It no longer exists.", "").into());
        };
        match &planned.step {
            Step::Ready => Ok(planned.bytes),
            Step::Run(command) => {
                let text = format!("Run this yourself: {command}");
                Err(Failure::new(text, "").into())
            }
            Step::Refused(Reason::NeedsLook) => Err(self.look_first(item, screen)),
            Step::Refused(reason) => Err(reason.clone()),
        }
    }

    /// The space that some of the `ready` ones give back together.
    fn bytes(&self, ready: &[&(usize, u64)]) -> u64 {
        let items = ready.iter().map(|(item, _)| *item).collect();
        // Files can share space with others without having the same number.
        let less = ready.iter();
        let less = less.map(|(item, bytes)| self.report.items[*item].finding.freed - bytes);
        self.found.bytes(&items).saturating_sub(less.sum())
    }

    fn kinds(&self) -> String {
        let ready = self.ready.iter();
        let is_safe = |item: usize| self.report.items[item].group == Group::Safe;
        let safe = ready.filter(|(item, _)| is_safe(*item)).count();
        match (safe, self.ready.len() - safe) {
            (_, 0) => "Safe items".to_owned(),
            (0, others) => format!("{} you looked at", count(others, "item")),
            (_, others) => format!("Safe items and {others} you looked at"),
        }
    }

    fn head(&self, pick: &Pick, screen: &Screen, keys: &str) -> Vec<Line> {
        let hint = match pick.at {
            None => String::new(),
            Some(_) if self.is_all && screen.is_wide() => {
                let (on, all) = (pick.ticked(&self.ready).count(), self.ready.len());
                format!("  {}, {on} of {all} ticked.{keys}", self.kinds())
            }
            Some(_) => format!(" {keys}"),
        };
        screen.lay_out(&[vec![vec![label("Plan"), dim(hint)]]])
    }

    /// While somebody picks or items move, only as many rows as fit, with the `question` below.
    fn plan(
        &self,
        pick: &Pick,
        moves: Option<&Moves>,
        screen: &Screen,
        question: Vec<Line>,
    ) -> Vec<Line> {
        let mut head = self.head(pick, screen, " Space toggles, Enter confirms.");
        if moves.is_some() {
            let height = head.len();
            head = self.head(pick, screen, "");
            head.resize(height, Vec::new());
        }
        let states = moves.map(|moves| moves.states.lock().unwrap().clone());
        let (mut starts, mut notes) = (Vec::new(), Vec::new());
        for (i, (item, bytes)) in self.ready.iter().enumerate() {
            let state = states.as_ref().map(|states| &states[i]);
            // Each sign is another one, not only another colour.
            let mark = match state {
                Some(State::Moved) => green(" ✓ "),
                Some(State::Failed(_)) => red(" ✕ "),
                Some(State::NotChosen) => dim("[ ]"),
                None if !pick.is_on[i] => dim("[ ]"),
                Some(State::Waiting) | None => green("[✓]"),
            };
            let is_dim = matches!(state, Some(State::Moved | State::NotChosen));
            let shade = |span: Span| if is_dim { dim(span.1) } else { span };
            let here = match state {
                Some(_) => plain("  "),
                None => pick.here(i),
            };
            let finding = self.report.items[*item].finding;
            let name = shade(plain(finding.exact_name())).tab(screen.name(18));
            starts.push(vec![
                here,
                mark,
                shade(bold(size(*bytes))).right(9),
                plain("  "),
                name,
            ]);
            notes.push(match state {
                Some(State::Failed(why)) => Err(why.to_string()),
                _ => Ok(screen.short(&finding.path)),
            });
        }
        let left_out = match pick.at.is_none() || screen.is_tall() {
            true => self.left_out(screen),
            false => Vec::new(),
        };
        // One line each, so that a row keeps its height whatever is in it.
        let used = match screen.is_wide() {
            true => 16 + column(&[starts.clone(), left_out.clone()]),
            false => 16,
        };
        let room = match screen.is_piped() {
            true => usize::MAX,
            false => screen.inner().saturating_sub(used),
        };
        let rows = starts.into_iter().zip(notes).flat_map(|(start, note)| {
            let note = match note {
                Ok(path) => dim(shorten(&path, room)),
                Err(why) => plain(cut(&why, room)),
            };
            screen.beside(start, 16, note)
        });
        let rows: Vec<_> = rows.collect();
        let (start, length) = (head.len() + 1, self.ready.len());
        let list = start..start + rows.len();
        let mut lines = [head, screen.lay_out(&[rows, left_out])].concat();
        lines.extend(question);
        let at = pick.at.unwrap_or(0);
        match moves {
            Some(moves) => {
                screen.scroll(lines, list, length, &|room| moves.follow(room, at, length))
            }
            None if pick.at.is_some() => screen.scroll(lines, list, length, &picking(at, length)),
            None => lines,
        }
    }

    fn left_out(&self, screen: &Screen) -> Vec<Line> {
        let mut lines = vec![vec![dim("Not included")]];
        for (item, reason) in self.left.iter().take(FEW) {
            let bytes = dim(size(self.report.items[*item].finding.freed));
            let path = plain(self.path(*item, screen)).tab(screen.name(18));
            let line = vec![yellow("  !  "), bytes.right(9), plain("  "), path];
            lines.extend(screen.beside(line, 16, dim(reason.to_string())));
        }
        if self.left.len() > FEW {
            let more = self.left.len() - FEW;
            let more = format!("{more} more. To see them all: purgd scan --all");
            lines.push(vec![plain(" ".repeat(16)), dim(more)]);
        }
        lines.extend(unchecked(self.report));
        if lines.len() == 1 {
            return Vec::new();
        }
        lines
    }

    /// With `last` where the question was.
    fn moving(&self, pick: &Pick, moves: &Moves, screen: &Screen, last: Line) -> Vec<Line> {
        // As high as before, so that the same rows fit.
        let question = match moves.is_asked {
            true => self.question(pick, screen),
            false => vec![Vec::new(); 2],
        };
        let height = question.len();
        let mut lines = self.plan(pick, Some(moves), screen, question);
        lines.truncate(lines.len() - height);
        lines.extend([Vec::new(), last]);
        lines
    }

    fn moves(&self, plan: &Plan, pick: &Pick, is_asked: bool, screen: &Screen) -> Moves {
        let ready = self.ready.iter().zip(&pick.is_on);
        let states = ready.map(|((item, _), is_on)| match is_on {
            false => State::NotChosen,
            // A choice can make others impossible, such as a folder with something in it that
            // stays.
            true => match self.reason(plan, *item, screen) {
                Ok(_) => State::Waiting,
                Err(why) => State::Failed(why),
            },
        });
        let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
        let order = ready.filter_map(|planned| {
            let mut ready = self.ready.iter();
            ready.position(|(item, _)| self.report.items[*item].finding.path == planned.path)
        });
        Moves {
            is_asked,
            states: Mutex::new(states.collect()),
            order: order.collect(),
            shown: Cell::default(),
        }
    }

    fn picture(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        self.plan(pick, None, screen, self.question(pick, screen))
    }

    fn question(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        let on: Vec<_> = pick.ticked(&self.ready).collect();
        let bytes = size(self.bytes(&on));
        let what = bold(format!("{}, {bytes},", count(on.len(), "item")));
        let (question, style) = match on.is_empty() {
            true => (vec![plain("Tick something first.")], Style::Dim),
            false => {
                let question = vec![plain("Move "), what, plain(" to the Trash?")];
                (question, Style::Danger)
            }
        };
        let buttons = [(style, "Move to Trash"), (Style::Button, "Cancel")];
        let mut lines = vec![Vec::new()];
        lines.extend(screen.with_buttons(&question, &buttons, pick.button));
        lines
    }

    fn nothing(&self, screen: &mut Screen) -> Outcome {
        let is_tidy = self.is_all && self.left.is_empty();
        if screen.options.json {
            self.json(0, &[], &self.left, screen);
            return Ok(is_tidy);
        }
        if is_tidy {
            if !screen.options.quiet {
                screen.print(all_tidy());
            }
            return Ok(true);
        }
        let mut parts = Vec::new();
        for (item, reason) in self.left.iter().take(FEW) {
            let (title, next) = match reason {
                Reason::InUse(programs) => {
                    let names = programs.join(", ");
                    let (verb, them) = match programs.len() {
                        1 => ("is", "it"),
                        _ => ("are", "them"),
                    };
                    let next = format!("Close {them}, then run the same command again.");
                    (format!("Not moved: {names} {verb} using it."), next)
                }
                _ => (
                    "Not moved: it stays where it is.".to_owned(),
                    reason.to_string(),
                ),
            };
            let bytes = size(self.report.items[*item].finding.freed);
            let place = format!("   {}, {bytes}", self.path(*item, screen));
            let title = vec![yellow("!  "), bold(title)];
            parts.push(vec![
                title,
                vec![dim(place)],
                vec![plain("   "), plain(next)],
            ]);
        }
        if self.left.len() > FEW {
            let more = self.left.len() - FEW;
            parts.push(vec![vec![dim(format!("{more} more were not moved."))]]);
        }
        screen.print_all(parts.join(&Vec::new()));
        Ok(false)
    }

    fn json(&self, bytes: u64, moved: &[&Action], left: &[(usize, Reason)], screen: &mut Screen) {
        let left = left.iter().map(|(item, reason)| {
            let path = self.report.items[*item].finding.path.to_string_lossy();
            json!({ "path": path, "reason": reason.to_string() })
        });
        let left: Vec<_> = left.collect();
        screen.json(&json!({ "moved_bytes": bytes, "moved": moved, "left": left }));
    }

    /// With a `list`, it stays above the result, and says itself what happened to each item.
    fn finish(
        &self,
        plan: &Plan,
        results: &[Action],
        is_asked: bool,
        list: Option<(&Pick, &Moves)>,
        screen: &mut Screen,
    ) -> Outcome {
        let items = self.report.items.iter();
        let at = |path: &Path| items.clone().position(|item| item.finding.path == path);
        let (done, failed): (Vec<_>, Vec<_>) =
            results.iter().partition(|a| a.result == Status::Done);
        let moved: HashSet<_> = done.iter().filter_map(|action| at(&action.path)).collect();
        // The question already said what isn't included.
        let mut left = match is_asked {
            true => Vec::new(),
            false => self.left.clone(),
        };
        // A choice can make others impossible, such as a folder with something in it that stays.
        let planned = plan.items.iter().filter_map(|item| at(&item.path));
        left.extend(planned.filter_map(|i| Some((i, self.reason(plan, i, screen).err()?))));
        left.extend(
            failed
                .into_iter()
                .filter_map(|action| match &action.result {
                    Status::Failed(why) => Some((at(&action.path)?, why.clone().into())),
                    _ => None,
                }),
        );
        let ready = self.ready.iter();
        let ready: Vec<_> = ready.filter(|(item, _)| moved.contains(item)).collect();
        let bytes = self.bytes(&ready);
        if screen.options.json {
            self.json(bytes, &done, &left, screen);
            return Ok(!moved.is_empty());
        }
        let result = match moved.is_empty() {
            true => vec![bold("Nothing was moved.")],
            false => {
                let items = count(moved.len(), "item");
                let text = format!("Moved {}, {items}, to the Trash", size(bytes));
                vec![green("✓  "), bold(text)]
            }
        };
        let sign = match list {
            Some((pick, moves)) => {
                screen.record(&self.moving(pick, moves, screen, result));
                left = moves.out_of_view(self);
                red("✕  ")
            }
            None => {
                screen.print(result);
                yellow("!  ")
            }
        };
        let notes = left.iter();
        let notes = notes.map(|(i, why)| format!("{} left as is. {why}", self.path(*i, screen)));
        let notes = notes.collect();
        screen.few(&sign, notes, "left as is.");
        let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
        if ready.count() > results.len() {
            screen.warn("Stopped. The rest stays where it was.");
        }
        screen.warn_unlogged(results);
        if plan.may_free_more && !screen.options.quiet {
            let text = "Some of this shares space with other files; more may be freed.";
            screen.print([dim(text)]);
        }
        Ok(!moved.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Demo, Output, without_codes};

    /// Making files that share space needs root and another filesystem.
    #[test]
    fn what_was_moved_is_as_large_as_the_plan_said() {
        let demo = Demo::new();
        let output = Output::default();
        let mut screen = Screen::new(Box::new(output.clone()), 100, false);
        let (found, _) = look(&demo.engine, &mut screen).unwrap();
        let report = found.report();
        let items = ["npm", "pip"].map(|name| report.find(name, &screen.home).unwrap());
        let [npm, pip] = items.map(|item| (item, report.items[item].finding.freed));
        let view = View {
            found: &found,
            report: &report,
            ready: vec![(npm.0, npm.1 - 1_000_000), pip],
            left: Vec::new(),
            is_all: true,
        };
        let pick = Pick::new(vec![true; 2], true);
        let shown = view.picture(&pick, &screen);
        screen.print_all(shown);
        let plan = found.plan(&items.into(), &HashSet::new());
        let results = demo.engine.clean(&plan, &mut |_| {}).unwrap();
        view.finish(&plan, &results, true, None, &mut screen)
            .unwrap();
        // 3 MB and 2 MB, less the million that is shared.
        let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
        assert!(text.contains("Move 2 items, 4 MB, to the Trash?"), "{text}");
        assert!(text.contains("Moved 4 MB, 2 items, to the Trash"), "{text}");

        screen.options.json = true;
        view.finish(&plan, &results, true, None, &mut screen)
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.0.take()).unwrap();
        assert_eq!(json["moved_bytes"], npm.1 + pip.1 - 1_000_000);
    }

    /// Whatever happens to an item, its row stays as high as it was.
    #[test]
    fn each_state_has_its_own_sign_and_no_row_moves() {
        let demo = Demo::new();
        let mut screen = Screen::new(Box::new(Output::default()), 100, true);
        let (found, _) = look(&demo.engine, &mut screen).unwrap();
        let report = found.report();
        let ready = ["npm", "pip", "yarn", "thumbnails"];
        let ready = ready.map(|name| {
            let item = report.find(name, &screen.home).unwrap();
            (item, report.items[item].finding.freed)
        });
        let view = View {
            found: &found,
            report: &report,
            ready: ready.into(),
            left: Vec::new(),
            is_all: true,
        };
        let mut pick = Pick::new(vec![true; 4], true);
        pick.is_on[3] = false;
        let why = "In use by a program with a name that is long. Close it, then run it again.";
        let states = vec![
            State::Waiting,
            State::Moved,
            State::Failed(Failure::new(why, "").into()),
            State::NotChosen,
        ];
        let moves = Moves {
            is_asked: true,
            states: Mutex::new(states),
            order: vec![2, 1, 0],
            shown: Cell::default(),
        };
        let text = |line: &Line| line.iter().map(|span| &*span.1).collect::<String>();
        for columns in [40, 60, 80, 100] {
            screen = Screen::new(Box::new(Output::default()), columns, true);
            let before = view.picture(&pick, &screen);
            let after = view.moving(&pick, &moves, &screen, vec![plain("last")]);
            let place = |lines: &[Line], text_of: &str| {
                lines.iter().position(|line| text(line).contains(text_of))
            };
            for name in ["npm", "pip cache", "Yarn", "Thumb", "Not included"] {
                assert_eq!(
                    place(&before, name),
                    place(&after, name),
                    "{name} at {columns}"
                );
            }
            assert_eq!(
                place(&before, "?  Move"),
                place(&after, "last"),
                "{columns}"
            );
            let row = |name| &after[place(&after, name).unwrap()];
            let rows = ["npm", "pip cache", "Yarn", "Thumb"].map(row);
            let signs = rows.map(|row| text(row)[4..].chars().take(3).collect::<String>());
            assert_eq!(signs, ["[✓]", " ✓ ", " ✕ ", "[ ]"]);
            let is_dim = rows.map(|row| {
                let words = row
                    .iter()
                    .filter(|span| span.1.contains(char::is_alphabetic));
                words.clone().all(|span| matches!(span.0, Style::Dim))
            });
            assert_eq!(is_dim, [false, true, false, true]);
            let all: Vec<_> = after.iter().map(text).collect();
            let all = all.join("\n");
            assert!(
                all.contains("In use by") && !all.contains("run it again"),
                "{all}"
            );
        }
        // In a list that is too long, the same rows stay when the question goes.
        let long = View {
            ready: ready.repeat(5),
            left: Vec::new(),
            ..view
        };
        let mut picks = Pick::new(vec![true; 20], true);
        picks.at = Some(9);
        for columns in [40, 60, 80, 100] {
            screen = Screen::new(Box::new(Output::default()), columns, true);
            let long_moves = Moves {
                is_asked: true,
                states: Mutex::new(vec![State::Waiting; 20]),
                order: vec![9],
                shown: Cell::default(),
            };
            let before = long.picture(&picks, &screen);
            let after = long.moving(&picks, &long_moves, &screen, Vec::new());
            let rows = |lines: &[Line]| {
                let names = lines
                    .iter()
                    .map(|line| text(line).chars().skip(4).collect());
                names.collect::<Vec<String>>()
            };
            let (before, after) = (rows(&before), rows(&after));
            let end = before.iter().position(|line| line.contains("↑↓")).unwrap();
            assert!(after[end].contains("more not shown"), "{after:#?}");
            assert_eq!(before[3..end], after[3..end], "{columns}");
        }
        // Two of the four fit. The next one is always there, and the others stay if they can.
        let follow = || moves.follow(2, 3, 4);
        assert_eq!(follow(), (0, "2 more not shown".to_owned()));
        moves.shown.set(1..3);
        *moves.states.lock().unwrap() = vec![State::Waiting; 4];
        assert_eq!(follow().0, 1);
        moves.states.lock().unwrap()[2] = State::Moved;
        assert_eq!(follow().0, 1);
        moves.states.lock().unwrap()[1] = State::Moved;
        assert_eq!(follow().0, 0);
        assert_eq!(moves.shown.take(), 0..2);
        let progress = |columns| {
            let screen = Screen::new(Box::new(Output::default()), columns, true);
            let line = moves.progress(green("⠋"), &screen);
            line.iter().map(|span| &*span.1).collect::<String>()
        };
        assert_eq!(progress(34), "⠋  Moving to the Trash  2 of 3");
        assert_eq!(progress(40), "⠋  Moving to the Trash  ▪▪▫  2 of 3");
        assert!(progress(100).ends_with("▪▪▫  2 of 3, each checked again first"));
    }
}
