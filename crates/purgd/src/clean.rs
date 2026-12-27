//! `purgd clean`: shows the plan, asks, then moves to the Trash.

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
use crate::scan::{go_on, look, of, took, unchecked};
use crate::screen::{
    Line, Pick, Screen, Style, bold, count, dim, green, label, plain, quote, size, turn, yellow,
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
    /// Items that stay, and why.
    left: Vec<(usize, String)>,
    is_all: bool,
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    if let Some(error) = engine.rules_error() {
        let title = "Nothing was cleaned: your rules file has a mistake.";
        return mistake(screen, error, title, "purgd clean");
    }
    let found = look(engine, screen, false)?;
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
                screen.show(&view.plan(&pick, screen));
                screen.print([]);
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        screen.done(format!("Scanned {}", took(&report)));
        screen.done("Checked what each item is and who uses it");
        let answer = screen.ask(
            &mut pick,
            &|pick, screen| view.picture(pick, screen),
            &press,
        );
        screen.keep();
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
        let text = format!("  {done} of {all} · checking each one again first");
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

    /// The space that an item gives back, or why it has to stay.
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

    /// The plan. While somebody picks, only as many rows as fit.
    fn plan(&self, pick: &Pick, screen: &Screen) -> Vec<Vec<Line>> {
        let hint = match (pick.at, self.is_all) {
            (None, _) => "",
            (_, true) if screen.is_wide() => {
                "  Safe items, all ticked. Space toggles, Enter confirms."
            }
            _ => "  Space toggles, Enter confirms.",
        };
        let left = self.left_out(screen);
        let window = screen.window(pick, left.len() + 8, if screen.is_wide() { 1 } else { 2 });
        let mut lines = Vec::new();
        for i in window.clone() {
            let (item, bytes) = self.ready[i];
            let mark = match pick.is_on[i] {
                true => green("[✓]"),
                false => dim("[ ]"),
            };
            let name = plain(&self.report.items[item].finding.entry.name).left(34);
            let line = vec![
                pick.here(i),
                mark,
                bold(size(bytes)).right(9),
                plain("  "),
                name,
            ];
            lines.extend(screen.beside(line, 16, dim(self.path(item, screen))));
        }
        if window.len() < self.ready.len() {
            let text = format!("{} of {}, ↑↓ for more", window.len(), self.ready.len());
            lines.push(vec![plain(" ".repeat(16)), dim(text)]);
        }
        vec![vec![vec![label("Plan"), dim(hint)]], lines, left]
    }

    fn left_out(&self, screen: &Screen) -> Vec<Line> {
        let mut lines = vec![vec![dim("Not included")]];
        for (item, reason) in self.left.iter().take(3) {
            let line = vec![yellow("!  "), plain(self.path(*item, screen)).left(38)];
            lines.extend(screen.beside(line, 3, dim(reason)));
        }
        if self.left.len() > 3 {
            let more = self.left.len() - 3;
            lines.push(vec![dim(format!("   and {more} more · purgd scan --all"))]);
        }
        lines.extend(unchecked(self.report));
        if lines.len() == 1 {
            return Vec::new();
        }
        let lines = lines.into_iter();
        lines
            .flat_map(|line| screen.fold(line, screen.inner()))
            .collect()
    }

    fn picture(&self, pick: &Pick, screen: &Screen) -> Vec<Line> {
        let on: Vec<_> = pick.ticked(&self.ready).collect();
        let all = self
            .found
            .bytes(&on.iter().map(|(item, _)| *item).collect());
        // Files can share space with others without having the same number.
        let less = on.iter();
        let less = less.map(|(item, bytes)| self.report.items[*item].finding.freed - bytes);
        let bytes = bold(size(all.saturating_sub(less.sum())));
        let items = bold(count(on.len(), "item"));
        let question = [
            plain("Move "),
            items,
            plain(" · "),
            bytes,
            plain(" to the Trash?"),
        ];
        let buttons = [(Style::Danger, "Move to Trash"), (Style::Button, "Cancel")];
        let mut lines = screen.lay_out(&self.plan(pick, screen));
        lines.push(Vec::new());
        lines.extend(screen.with_buttons(&question, &buttons, pick.button));
        lines
    }

    /// Says why nothing can be cleaned.
    fn nothing(&self, screen: &mut Screen) -> Outcome {
        if self.is_all && self.left.is_empty() {
            match screen.options.json {
                true => screen.json(&json!({ "moved_bytes": 0, "moved": [], "left": [] })),
                false => screen.print([plain("Nothing to clean.")]),
            }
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
            if screen.options.json {
                return Err(Failure::new(title, next));
            }
            let bytes = size(self.report.items[*item].finding.freed);
            let place = format!("   {} · {bytes}", self.path(*item, screen));
            let title = vec![yellow("!  "), bold(title)];
            parts.push(vec![
                title,
                vec![dim(place)],
                vec![plain("   "), plain(next)],
            ]);
        }
        screen.show(&parts);
        Ok(false)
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
        let bytes = self.found.bytes(&moved);
        if screen.options.json {
            let left = left.iter().map(|(item, reason)| {
                let path = self.report.items[*item].finding.path.to_string_lossy();
                json!({ "path": path, "reason": reason })
            });
            let left: Vec<_> = left.collect();
            screen.json(&json!({ "moved_bytes": bytes, "moved": done, "left": left }));
            return Ok(!moved.is_empty());
        }
        let is_quiet = screen.options.quiet;
        if is_quick && !is_quiet {
            let picked = count(self.ready.len() + self.left.len(), "item");
            let checked = format!("{} ready, {} left out", moved.len(), left.len());
            for (name, rest) in [
                ("Scanned", took(self.report)),
                (
                    "Picked Safe items only",
                    picked + " · Needs a look is never included",
                ),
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
            let text = bold(format!("Moved {} to the Trash", size(bytes)));
            let hint = if is_quick {
                " · restore any of it with purgd trash"
            } else {
                ""
            };
            screen.print([green("✓ "), text, dim(hint)]);
        }
        for (item, reason) in &left {
            let text = format!("{} left as is. {reason}", self.path(*item, screen));
            screen.print([yellow("!  "), plain(text)]);
        }
        let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
        if ready.count() > results.len() {
            screen.print([
                yellow("!  "),
                plain("Stopped. The rest stays where it was."),
            ]);
        }
        if plan.may_free_more && !is_quiet {
            let text = "Some of this shares space with other files; more may be freed.";
            screen.print([dim(text)]);
        }
        if !is_quick && !moved.is_empty() {
            let see = [green("purgd trash"), dim("  see or restore it    ")];
            let free = [
                green("purgd trash delete"),
                dim("  free the space for good"),
            ];
            screen.show(&[vec![[see, free].concat()]]);
        }
        Ok(!moved.is_empty())
    }
}
