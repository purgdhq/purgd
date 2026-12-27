use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::Args;
use purgd_core::catalog::Clean;
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Failure, Found, Group, Report};
use purgd_core::store::Action;
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::rules::mistake;
use crate::scan::{all_tidy, go_on, look, of, took, unchecked};
use crate::screen::{
    Line, NAME, Pick, Screen, Style, bold, count, dim, green, label, next, plain, quote, size,
    turn, yellow,
};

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
    left: Vec<(usize, String)>,
    is_all: bool,
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    if let Some(error) = engine.rules_error() {
        let title = "Nothing was cleaned: your rules file has a mistake.";
        return mistake(screen, error, title, "purgd clean");
    }
    let found = look(engine, screen)?;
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

    let plan = screen.working(&engine.stop, "Checking programs", || {
        found.plan(&seen, &confirmed)
    });
    go_on(engine)?;
    let mut view = View {
        found: &found,
        report: &report,
        ready: Vec::new(),
        left: Vec::new(),
        is_all,
    };
    for item in chosen {
        match view.reason(&plan, item, screen) {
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
    if !args.yes {
        if is_all {
            let others = review.iter().filter(|i| !confirmed.contains(i));
            let others = others.map(|item| (*item, view.look_first(*item, screen)));
            view.left.extend(others.collect::<Vec<_>>());
        }
        if screen.options.json || !screen.can_ask {
            if !screen.options.json {
                screen.print_all(view.plan(&pick, screen));
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        screen.print([]);
        screen.done(format!("Scanned {}", took(&report)));
        screen.done("Checked what each item is and who uses it");
        let picture = |pick: &Pick, screen: &Screen| view.picture(pick, screen);
        let answer = screen.ask(&mut pick, &picture, &press);
        screen.draw(&[]);
        // What was chosen stays, without the question.
        pick.at = None;
        screen.print_all(view.plan(&pick, screen));
        screen.print([]);
        if answer != Some(true) {
            screen.print([dim("Nothing was moved.")]);
            return Ok(true);
        }
        view.left.clear();
    }
    let picked = pick.ticked(&view.ready).map(|(item, _)| *item).collect();
    let plan = found.plan(&picked, &confirmed);
    let results = move_all(&plan, engine, screen)?;
    view.finish(&plan, &results, screen, args.yes)
}

fn press(pick: &mut Pick, key: Key) -> Option<bool> {
    pick.press(key);
    match turn(&mut pick.button, 2, key) {
        true if pick.button == 1 => Some(false),
        true => pick.is_on.contains(&true).then_some(true),
        false => None,
    }
}

fn move_all(plan: &Plan, engine: &Engine, screen: &mut Screen) -> Result<Vec<Action>, Failure> {
    let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
    let (all, done) = (ready.count(), AtomicUsize::new(0));
    let picture = |spinner: &str| {
        let done = done.load(Ordering::Relaxed);
        // One mark for each, as long as that fits.
        let cells = all.min(20);
        let full = done * cells / all.max(1);
        let text = format!("  {done} of {all}, each checked again first");
        let start = [green(spinner), plain(" Moving to the Trash  ")];
        let marks = [green("▪".repeat(full)), dim("▫".repeat(cells - full))];
        vec![[&start[..], &marks[..], &[dim(text)]].concat()]
    };
    screen.during(&engine.stop, &picture, || {
        engine.clean(plan, &mut |_| {
            done.fetch_add(1, Ordering::Relaxed);
        })
    })
}

impl View<'_> {
    fn path(&self, item: usize, screen: &Screen) -> String {
        screen.tidy(&self.report.items[item].finding.path)
    }

    fn look_first(&self, item: usize, screen: &Screen) -> String {
        if self.report.items[item].finding.clean != Some(Clean::Trash) {
            return "purgd never cleans all of it.".to_owned();
        }
        let short = self.report.short(item, &screen.home);
        format!("Needs a look first: purgd explain {}", quote(&short))
    }

    /// `Ok` is the space that it gives back, `Err` why it has to stay.
    fn reason(&self, plan: &Plan, item: usize, screen: &Screen) -> Result<u64, String> {
        let path = &self.report.items[item].finding.path;
        let Some(planned) = plan.items.iter().find(|planned| planned.path == *path) else {
            return Err("It no longer exists.".to_owned());
        };
        match &planned.step {
            Step::Ready => Ok(planned.bytes),
            Step::Run(command) => Err(format!("Run this yourself: {command}")),
            Step::Refused(reason) if reason.starts_with("Look at it first") => {
                Err(self.look_first(item, screen))
            }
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

    /// While somebody picks, only as many rows as fit.
    fn plan(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        let hint = match (pick.at, self.is_all) {
            (None, _) => "",
            (_, true) if screen.is_wide() => {
                "  Safe items, all ticked. Space toggles, Enter confirms."
            }
            _ => "  Space toggles, Enter confirms.",
        };
        let mut rows = Vec::new();
        for (i, (item, bytes)) in self.ready.iter().enumerate() {
            let mark = match pick.is_on[i] {
                true => green("[✓]"),
                false => dim("[ ]"),
            };
            let finding = self.report.items[*item].finding;
            let name = plain(&finding.entry.name).tab(NAME);
            let line = vec![
                pick.here(i),
                mark,
                bold(size(*bytes)).right(9),
                plain("  "),
                name,
            ];
            rows.extend(screen.beside(line, 16, dim(screen.short(&finding.path))));
        }
        // Rows are left out after the layout, so that nothing jumps while scrolling.
        let (tall, end) = (rows.len() / self.ready.len(), 3 + rows.len());
        let head = vec![vec![label("Plan"), dim(hint)]];
        let mut lines = screen.lay_out(&[head, rows, self.left_out(screen)]);
        let rest = lines.split_off(end);
        let window = screen.window(pick, rest.len() + 6, tall);
        lines.truncate(3 + window.end * tall);
        lines.drain(3..3 + window.start * tall);
        if window.len() < self.ready.len() {
            let text = format!("{} of {}, ↑↓ for more", window.len(), self.ready.len());
            lines.push(vec![plain(" ".repeat(18)), dim(text)]);
        }
        lines.extend(rest);
        lines
    }

    fn left_out(&self, screen: &Screen) -> Vec<Line> {
        let mut lines = vec![vec![dim("Not included")]];
        for (item, reason) in self.left.iter().take(3) {
            let bytes = dim(size(self.report.items[*item].finding.freed));
            let path = plain(self.path(*item, screen)).tab(NAME);
            let line = vec![yellow("  !  "), bytes.right(9), plain("  "), path];
            lines.extend(screen.beside(line, 16, dim(reason)));
        }
        if self.left.len() > 3 {
            let more = self.left.len() - 3;
            let more = format!("{more} more. To see them all: purgd scan --all");
            lines.push(vec![plain(" ".repeat(16)), dim(more)]);
        }
        lines.extend(unchecked(self.report));
        if lines.len() == 1 {
            return Vec::new();
        }
        lines
    }

    fn picture(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        let on: Vec<_> = pick.ticked(&self.ready).collect();
        let bytes = size(self.bytes(&on));
        let what = bold(format!("{}, {bytes}", count(on.len(), "item")));
        let question = [plain("Move "), what, plain(", to the Trash?")];
        let buttons = [(Style::Danger, "Move to Trash"), (Style::Button, "Cancel")];
        let mut lines = self.plan(pick, screen);
        lines.push(Vec::new());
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
            all_tidy(screen);
            return Ok(true);
        }
        let mut parts = Vec::new();
        for (item, reason) in &self.left {
            let used = reason.strip_prefix("In use by ");
            let (title, next) = match used.and_then(|text| text.split_once(". ")) {
                Some((names, next)) => {
                    let verb = if names.contains(", ") { "are" } else { "is" };
                    let next = next.replace("run again", "run the same command again");
                    (format!("Not moved: {names} {verb} using it."), next)
                }
                None => (
                    "Not moved: it stays where it is.".to_owned(),
                    reason.clone(),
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
        screen.show(&parts);
        screen.suggest_scan("Want to clean something else?");
        Ok(false)
    }

    fn json(&self, bytes: u64, moved: &[&Action], left: &[(usize, String)], screen: &mut Screen) {
        let left = left.iter().map(|(item, reason)| {
            let path = self.report.items[*item].finding.path.to_string_lossy();
            json!({ "path": path, "reason": reason })
        });
        let left: Vec<_> = left.collect();
        screen.json(&json!({ "moved_bytes": bytes, "moved": moved, "left": left }));
    }

    fn finish(
        &self,
        plan: &Plan,
        results: &[Action],
        screen: &mut Screen,
        is_quick: bool,
    ) -> Outcome {
        let items = self.report.items.iter();
        let at = |path: &Path| items.clone().position(|item| item.finding.path == path);
        let (done, failed): (Vec<_>, Vec<_>) = results.iter().partition(|a| a.result == "done");
        let moved: HashSet<_> = done.iter().filter_map(|action| at(&action.path)).collect();
        let mut left = self.left.clone();
        // A choice can make others impossible, such as a folder with something in it that stays.
        let planned = plan.items.iter().filter_map(|item| at(&item.path));
        left.extend(planned.filter_map(|i| Some((i, self.reason(plan, i, screen).err()?))));
        let failed = failed.into_iter();
        left.extend(failed.filter_map(|action| Some((at(&action.path)?, action.result.clone()))));
        let ready = self.ready.iter();
        let ready: Vec<_> = ready.filter(|(item, _)| moved.contains(item)).collect();
        let bytes = self.bytes(&ready);
        if screen.options.json {
            self.json(bytes, &done, &left, screen);
            return Ok(!moved.is_empty());
        }
        let is_quiet = screen.options.quiet;
        if is_quick && !is_quiet {
            screen.print([]);
            let picked = count(self.ready.len() + self.left.len(), "item");
            let picked = picked + ". Needs a look is never included";
            let checked = format!("{} ready, {} left out", moved.len(), left.len());
            for (name, rest) in [
                ("Scanned", took(self.report)),
                ("Picked Safe items only", picked),
                ("Checked each one again", checked),
                ("Moved to the Trash", count(moved.len(), "item")),
            ] {
                screen.print([green("✓  "), plain(name).left(30), dim(rest)]);
            }
            screen.print([]);
        }
        if moved.is_empty() {
            screen.print([bold("Nothing was moved.")]);
        } else {
            let text = format!("Moved {} to the Trash", size(bytes));
            screen.print([green("✓ "), bold(text)]);
        }
        let notes = left.iter();
        let notes = notes.map(|(i, why)| format!("{} left as is. {why}", self.path(*i, screen)));
        let mut notes: Vec<_> = notes.collect();
        let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
        if ready.count() > results.len() {
            notes.push("Stopped. The rest stays where it was.".to_owned());
        }
        notes.into_iter().for_each(|note| screen.warn(note));
        screen.warn_unlogged(results);
        if plan.may_free_more && !is_quiet {
            let text = "Some of this shares space with other files; more may be freed.";
            screen.print([dim(text)]);
        }
        if !moved.is_empty() {
            let title = next("Changed your mind?");
            screen.advise(title, "purgd trash", "Bring anything back.");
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
        let found = look(&demo.engine, &mut screen).unwrap();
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
        view.finish(&plan, &results, &mut screen, false).unwrap();
        // 3 MB and 2 MB, less the million that is shared.
        let text = without_codes(&String::from_utf8(output.0.take()).unwrap());
        assert!(text.contains("Move 2 items, 4 MB, to the Trash?"), "{text}");
        assert!(text.contains("Moved 4 MB to the Trash"), "{text}");

        screen.options.json = true;
        view.finish(&plan, &results, &mut screen, false).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output.0.take()).unwrap();
        assert_eq!(json["moved_bytes"], npm.1 + pip.1 - 1_000_000);
    }
}
