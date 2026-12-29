use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Args;
use purgd_core::catalog::Clean;
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Choice, Engine, Failure, Found, Group, Reason, Report, quote};
use purgd_core::store::{Action, Status};
use serde_json::json;

use crate::Outcome;
use crate::explain::comparing;
use crate::keys::Key;
use crate::moves::{Moves, State};
use crate::rules::mistake;
use crate::scan::{advise_look, all_tidy, end_if_stopped, scan_in_steps, unchecked};
use crate::screen::picture::{Pick, after_question, picking, turn};
use crate::screen::{
    FEW, Line, Screen, Span, Style, bold, column, dim, green, label, plain, red, yellow,
};
use crate::steps::{self, Steps};
use crate::text::{count, cut, shorten, size};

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

/// One clean, from what was chosen to what moved.
struct Cleaning<'v> {
    found: &'v Found<'v>,
    report: &'v Report<'v>,
    choice: &'v Choice,
    /// Items that can go, with the space that each gives back.
    ready: Vec<(usize, u64)>,
    left: Vec<(usize, Reason)>,
    is_asked: bool,
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    if let Some(error) = engine.rules_error() {
        let title = "Nothing was cleaned: your rules file has a mistake.";
        return mistake(screen, error, title);
    }
    let (found, mut steps) = scan_in_steps(engine, screen)?;
    let report = found.report();
    let find = |texts: &[String]| -> Result<Vec<usize>, Failure> {
        let texts = texts.iter();
        texts.map(|text| report.find(text, &screen.home)).collect()
    };
    let choice = report.choose(&find(&args.items)?, &find(&args.review)?, !args.yes);
    let plan = check(engine, screen, &mut steps, &found, &choice)?;
    let mut cleaning = Cleaning {
        found: &found,
        report: &report,
        choice: &choice,
        ready: Vec::new(),
        left: Vec::new(),
        is_asked: !args.yes,
    };
    cleaning.sort(engine, screen, &mut steps, &plan)?;
    if cleaning.ready.is_empty() {
        return cleaning.nothing(screen);
    }
    let ready = cleaning.ready.iter();
    let is_on = ready
        .map(|(item, _)| choice.ticked.contains(item))
        .collect();
    let mut pick = Pick::new(is_on, cleaning.is_asked && screen.can_ask);
    if cleaning.is_asked && !cleaning.ask(&mut pick, screen)? {
        screen.print([dim("Nothing was moved.")]);
        return Ok(true);
    }
    cleaning.carry_out(engine, screen, &pick)
}

/// Which programs use what was chosen, and what else speaks against it.
fn check(
    engine: &Engine,
    screen: &mut Screen,
    steps: &mut Steps,
    found: &Found,
    choice: &Choice,
) -> Result<Plan, Failure> {
    let is_checked = AtomicBool::new(false);
    let checking = || match is_checked.load(Ordering::Relaxed) {
        true => vec![steps::Step::done("Checked what is in use", Vec::new())],
        false => vec![steps::Step::now("Checking what is in use", Vec::new())],
    };
    let plan = steps.run(engine, screen, &checking, || {
        let all = choice.items.iter().copied().collect();
        let plan = found.plan(&all, &choice.confirmed);
        is_checked.store(true, Ordering::Relaxed);
        Ok(plan)
    })?;
    end_if_stopped(engine)?;
    Ok(plan)
}

fn press(pick: &mut Pick, key: Key) -> Option<bool> {
    pick.press(key);
    match turn(&mut pick.button, 2, key) {
        true if pick.button == 1 => Some(false),
        true => pick.is_on.contains(&true).then_some(true),
        false => None,
    }
}

impl Cleaning<'_> {
    /// Into what is ready and what is left. Copies are only ready once every byte was compared.
    fn sort(
        &mut self,
        engine: &Engine,
        screen: &mut Screen,
        steps: &mut Steps,
        plan: &Plan,
    ) -> Result<(), Failure> {
        let (found, report) = (self.found, self.report);
        let items = self.choice.items.iter().copied();
        let mut reasons: Vec<_> = items
            .map(|item| (item, self.reason(plan, item, screen)))
            .collect();
        let copies = reasons.iter_mut().filter(|(item, reason)| {
            reason.is_ok() && report.items[*item].finding.may_be_copy_of.is_some()
        });
        let copies: Vec<_> = copies.collect();
        let sizes = copies
            .iter()
            .map(|(item, _)| report.items[*item].finding.freed);
        let bytes = (!copies.is_empty()).then(|| sizes.sum());
        comparing(engine, screen, steps, bytes, |progress| {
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
        end_if_stopped(engine)?;
        for (item, reason) in reasons {
            match reason {
                Ok(bytes) => self.ready.push((item, bytes)),
                Err(reason) => self.left.push((item, reason)),
            }
        }
        Ok(())
    }

    /// Returns whether the answer was yes. Fails if nobody is there to answer.
    fn ask(&mut self, pick: &mut Pick, screen: &mut Screen) -> Result<bool, Failure> {
        if self.choice.is_all {
            let others = self.report.in_group(Group::Review).into_iter();
            let others = others.filter(|item| !self.choice.confirmed.contains(item));
            let others = others.map(|item| (item, self.look_first(item, screen)));
            self.left.extend(others.collect::<Vec<_>>());
        }
        if screen.options.json || !screen.can_ask {
            if !screen.options.json {
                screen.print_all(self.plan(pick, None, screen, Vec::new()));
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        let picture = |pick: &Pick, screen: &Screen| self.picture(pick, screen);
        Ok(screen.ask(pick, &picture, &press) == Some(true))
    }

    fn carry_out(&self, engine: &Engine, screen: &mut Screen, pick: &Pick) -> Outcome {
        let picked = pick.ticked(&self.ready).map(|(item, _)| *item).collect();
        // Without the others, some of these can be impossible.
        let plan = self.found.plan(&picked, &self.choice.confirmed);
        let moves = self.moves(&plan, pick, screen);
        let has_list = screen.has_room_for_more();
        let picture = |sign: Span, screen: &Screen| {
            let note = ", each checked again first";
            let progress = moves.progress(sign, "Moving to the Trash", note, screen);
            match has_list {
                true => self.moving(pick, &moves, screen, progress),
                false => vec![progress],
            }
        };
        let results = screen.during(&engine.stop, &picture, || {
            engine.clean(&plan, &mut |action| {
                if let Some(row) = self.row(&action.path) {
                    moves.set(row, action);
                }
            })
        })?;
        let list = has_list.then_some((pick, &moves));
        self.finish(&plan, &results, list, screen)
    }

    fn path(&self, item: usize, screen: &Screen) -> String {
        screen.tidy(&self.report.items[item].finding.path)
    }

    /// Where it is among the `ready` ones.
    fn row(&self, path: &Path) -> Option<usize> {
        let mut ready = self.ready.iter();
        ready.position(|(item, _)| self.report.items[*item].finding.path == path)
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
            Some(_) if self.choice.is_all && screen.is_wide() => {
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
        let left_out = match pick.at.is_none() || screen.is_tall() {
            true => self.left_out(screen),
            false => Vec::new(),
        };
        let states = moves.map(Moves::states);
        let rows = self.rows(pick, states.as_deref(), &left_out, screen);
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

    /// One for each of the `ready` ones, in the same column as what is `left_out`.
    fn rows(
        &self,
        pick: &Pick,
        states: Option<&[State]>,
        left_out: &[Line],
        screen: &Screen,
    ) -> Vec<Line> {
        let (mut starts, mut notes) = (Vec::new(), Vec::new());
        for (i, (item, bytes)) in self.ready.iter().enumerate() {
            let state = states.map(|states| &states[i]);
            let mark = match state {
                Some(state) => state.sign(),
                None if pick.is_on[i] => State::Waiting.sign(),
                None => State::NotChosen.sign(),
            };
            let is_dim = matches!(state, Some(State::Done | State::NotChosen));
            let shade = |span: Span| if is_dim { dim(span.1) } else { span };
            let here = match state {
                Some(_) => plain("  "),
                None => pick.here(i),
            };
            let finding = self.report.items[*item].finding;
            let name = shade(plain(finding.exact_name())).tab(screen.name(18));
            let bytes = shade(bold(size(*bytes))).right(9);
            starts.push(vec![here, mark, bytes, plain("  "), name]);
            notes.push(match state {
                Some(State::Failed(why)) => Err(why.to_string()),
                _ => Ok(screen.short(&finding.path)),
            });
        }
        // One line each, so that a row keeps its height whatever is in it.
        let used = match screen.is_wide() {
            true => 16 + column(&[starts.clone(), left_out.to_vec()]),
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
        rows.collect()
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
        let question = match self.is_asked {
            true => self.question(pick, screen),
            false => vec![Vec::new(); 2],
        };
        let height = question.len();
        let lines = self.plan(pick, Some(moves), screen, question);
        after_question(lines, height, vec![Vec::new(), last])
    }

    fn moves(&self, plan: &Plan, pick: &Pick, screen: &Screen) -> Moves {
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
        let order = plan.ready().filter_map(|planned| self.row(&planned.path));
        Moves::new(states.collect(), order.collect())
    }

    fn picture(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        self.plan(pick, None, screen, self.question(pick, screen))
    }

    fn question(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        let on: Vec<_> = pick.ticked(&self.ready).copied().collect();
        let bytes = size(self.found.bytes(&on));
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
        let is_tidy = self.choice.is_all && self.left.is_empty();
        if screen.options.json {
            self.json(0, &[], &self.left, screen);
            return Ok(self.choice.is_all);
        }
        if is_tidy && self.report.review.items > 0 {
            screen.print([bold("Nothing was moved.")]);
            advise_look(self.report, screen);
            return Ok(true);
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
        Ok(self.choice.is_all)
    }

    fn json(&self, bytes: u64, moved: &[&Action], left: &[(usize, Reason)], screen: &mut Screen) {
        let left = left.iter().map(|(item, reason)| {
            let path = self.report.items[*item].finding.path.to_string_lossy();
            json!({ "path": path, "reason": reason.to_string() })
        });
        let left: Vec<_> = left.collect();
        screen.json(&json!({ "moved_bytes": bytes, "moved": moved, "left": left }));
    }

    /// What was ticked and didn't move, and why.
    fn failed(&self, plan: &Plan, results: &[Action], screen: &Screen) -> Vec<(usize, Reason)> {
        let item = |path: &Path| Some(self.ready[self.row(path)?].0);
        // A choice can make others impossible, such as a folder with something in it that stays.
        let planned = plan.items.iter().filter_map(|planned| item(&planned.path));
        let refused = planned.filter_map(|i| Some((i, self.reason(plan, i, screen).err()?)));
        let failed = results.iter().filter_map(|action| match &action.result {
            Status::Failed(why) => Some((item(&action.path)?, why.clone().into())),
            _ => None,
        });
        refused.chain(failed).collect()
    }

    /// With a `list`, it stays above the result, and says itself what happened to each item.
    fn finish(
        &self,
        plan: &Plan,
        results: &[Action],
        list: Option<(&Pick, &Moves)>,
        screen: &mut Screen,
    ) -> Outcome {
        let done = results
            .iter()
            .filter(|action| action.result == Status::Done);
        let done: Vec<_> = done.collect();
        let moved = done.iter().filter_map(|action| self.row(&action.path));
        let moved: Vec<_> = moved.map(|row| self.ready[row]).collect();
        let bytes = self.found.bytes(&moved);
        let failed = self.failed(plan, results, screen);
        // What a clean without names leaves out is normal.
        let is_fine = failed.is_empty() && (self.choice.is_all || self.left.is_empty());
        // The question already said what isn't included.
        let mut left = match self.is_asked {
            true => Vec::new(),
            false => self.left.clone(),
        };
        left.extend(failed);
        let not_tried = plan.ready().skip(results.len());
        if screen.options.json {
            let rows = not_tried.filter_map(|item| self.row(&item.path));
            let stopped = || Failure::new("Stopped.", "").into();
            left.extend(rows.map(|row| (self.ready[row].0, stopped())));
            self.json(bytes, &done, &left, screen);
            return Ok(is_fine);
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
                let hidden = moves.out_of_view().into_iter();
                left = hidden.map(|(i, why)| (self.ready[i].0, why)).collect();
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
        if not_tried.count() > 0 {
            screen.warn("Stopped. The rest stays where it was.");
        }
        screen.warn_unlogged(results);
        if plan.may_free_more && !screen.options.quiet {
            let text = "Some of this shares space with other files; more may be freed.";
            screen.print([dim(text)]);
        }
        Ok(is_fine)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::tests::{Demo, Output, without_codes};

    /// Making files that share space needs root and another filesystem.
    #[test]
    fn what_was_moved_is_as_large_as_the_plan_said() {
        let demo = Demo::new();
        let output = Output::default();
        let mut screen = Screen::new(Box::new(output.clone()), 100, false);
        let (found, _) = scan_in_steps(&demo.engine, &mut screen).unwrap();
        let report = found.report();
        let items = ["npm", "pip"].map(|name| report.find(name, &screen.home).unwrap());
        let [npm, pip] = items.map(|item| (item, report.items[item].finding.freed));
        let choice = report.choose(&[], &[], true);
        let cleaning = Cleaning {
            found: &found,
            report: &report,
            ready: vec![(npm.0, npm.1 - 1_000_000), pip],
            left: Vec::new(),
            choice: &choice,
            is_asked: true,
        };
        let pick = Pick::new(vec![true; 2], true);
        let shown = cleaning.picture(&pick, &screen);
        screen.print_all(shown);
        let plan = found.plan(&items.into(), &HashSet::new());
        let results = demo.engine.clean(&plan, &mut |_| {}).unwrap();
        cleaning.finish(&plan, &results, None, &mut screen).unwrap();
        // 3 MB and 2 MB, less the million that is shared.
        let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
        assert!(text.contains("Move 2 items, 4 MB, to the Trash?"), "{text}");
        assert!(text.contains("Moved 4 MB, 2 items, to the Trash"), "{text}");

        screen.options.json = true;
        cleaning.finish(&plan, &results, None, &mut screen).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.0.take()).unwrap();
        assert_eq!(json["moved_bytes"], npm.1 + pip.1 - 1_000_000);
    }

    /// Whatever happens to an item, its row stays as high as it was.
    #[test]
    fn each_state_has_its_own_sign_and_no_row_moves() {
        let demo = Demo::new();
        let mut screen = Screen::new(Box::new(Output::default()), 100, true);
        let (found, _) = scan_in_steps(&demo.engine, &mut screen).unwrap();
        let report = found.report();
        let ready = ["npm", "pip", "yarn", "thumbnails"];
        let ready = ready.map(|name| {
            let item = report.find(name, &screen.home).unwrap();
            (item, report.items[item].finding.freed)
        });
        let choice = report.choose(&[], &[], true);
        let cleaning = Cleaning {
            found: &found,
            report: &report,
            ready: ready.into(),
            left: Vec::new(),
            choice: &choice,
            is_asked: true,
        };
        let mut pick = Pick::new(vec![true; 4], true);
        pick.is_on[3] = false;
        let why = "In use by a program with a name that is long. Close it, then run it again.";
        let states = vec![
            State::Waiting,
            State::Done,
            State::Failed(Failure::new(why, "").into()),
            State::NotChosen,
        ];
        let moves = Moves::new(states, vec![2, 1, 0]);
        let text = |line: &Line| line.iter().map(|span| &*span.1).collect::<String>();
        for columns in [40, 60, 80, 100] {
            screen = Screen::new(Box::new(Output::default()), columns, true);
            let before = cleaning.picture(&pick, &screen);
            let after = cleaning.moving(&pick, &moves, &screen, vec![plain("last")]);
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
        let long = Cleaning {
            ready: ready.repeat(5),
            left: Vec::new(),
            ..cleaning
        };
        let mut picks = Pick::new(vec![true; 20], true);
        picks.at = Some(9);
        for columns in [40, 60, 80, 100] {
            screen = Screen::new(Box::new(Output::default()), columns, true);
            let long_moves = Moves::new(vec![State::Waiting; 20], vec![9]);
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
    }
}
