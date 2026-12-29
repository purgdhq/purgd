use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::{Details, Engine, Failure, Found, Group, Item};
use serde_json::json;

use crate::Outcome;
use crate::scan::{listed, look};
use crate::screen::{
    Line, Screen, Span, Style, ago, bold, count, dim, green, label, look_first, next, plain, quote,
    size, yellow,
};
use crate::steps::{Step, Steps, keep, progress};

pub fn explain(engine: &Engine, screen: &mut Screen, text: &str) -> Outcome {
    let (found, mut steps) = look(engine, screen)?;
    let report = found.report();
    let at = report.find(text, &screen.home)?;
    let item = &report.items[at];
    let bytes = item.finding.may_be_copy_of.as_ref();
    let bytes = bytes.map(|_| item.finding.freed);
    let details = comparing(engine, screen, &mut steps, bytes, |progress| {
        found.explain(item, progress)
    })?;
    keep(screen);
    if screen.options.json {
        screen.json(&json!(details));
        return Ok(true);
    }
    let (finding, group) = (item.finding, item.group);
    let entry = &finding.entry;

    let state = match group {
        Group::Safe => green("●  Safe"),
        Group::Review => yellow("●  Needs a look"),
        Group::Kept => dim("●  Kept"),
        Group::System => dim("●  System"),
    };
    let head = head(finding.exact_name(), state, finding.freed, screen);

    let mut about = vec![fact("Where", screen.tidy(&finding.path))];
    // A user's rule doesn't have to say this.
    if !entry.what.is_empty() {
        about.push(fact("What it is", sentence(&entry.what)));
    }
    if let Some(other) = &finding.may_be_copy_of {
        let text = format!("{}, every byte compared", screen.tidy(other));
        about.push(fact("The same as", text));
    }
    if finding.verdict == Verdict::Review {
        let why = finding.reason.as_deref().or(entry.condition.as_deref());
        let why = why.unwrap_or("Only you know whether you still need it.");
        about.push(fact("Why ask", sentence(why)));
    }
    if !entry.if_removed.is_empty() {
        about.push(fact("If removed", sentence(&entry.if_removed)));
    }
    let back = match entry.comes_back {
        true => "Yes, as you use it.",
        false => "No.",
    };
    about.push(fact("Comes back", back.to_owned()));
    if let (Group::Safe, Some(condition)) = (group, &entry.condition) {
        let condition = condition.strip_prefix("Only when ").unwrap_or(condition);
        about.push(fact("Only when", sentence(condition)));
        let state = match &details.in_use {
            Some(programs) => yellow(format!("!  {programs}")),
            None => green("✓  Not in use now"),
        };
        about.push(vec![dim("").left(17), state]);
    }
    about.push(fact("Last changed", ago(finding.newest)));

    let inside = match group == Group::Review || screen.options.verbose {
        true => inside(&details, screen),
        false => Vec::new(),
    };
    screen.show(&[vec![head], about, shared(&details, screen), inside]);

    let short = quote(&report.short(at, &screen.home));
    match (group, finding.clean, &entry.tool_command) {
        (Group::Safe | Group::Review | Group::System, Some(Clean::Tool), Some(command)) => {
            let title = match finding.verdict {
                Verdict::Review => look_first("Want it gone?"),
                _ => next("Want it gone?"),
            };
            screen.advise(title, command, "Run it yourself.");
        }
        (Group::Safe, Some(_), _) => {
            let text = "It goes to the Trash, so you can undo it.";
            let title = next("Want it gone?");
            screen.advise(title, &format!("purgd clean {short}"), text);
        }
        (Group::Review, Some(Clean::Trash), _) if item.reviewed => in_plan(screen),
        (Group::Review, Some(Clean::Trash), _) => ask(&found, item, &short, screen)?,
        (Group::Review, Some(Clean::NeverWhole), _) => {
            let title = look_first("purgd never cleans all of it.");
            screen.advise(title, "purgd rules", "A rule can offer old files in it.");
        }
        _ => screen.suggest_scan("purgd leaves this alone."),
    }
    Ok(true)
}

/// Without `bytes` there is nothing to compare, and no step.
pub fn comparing<T: Send>(
    engine: &Engine,
    screen: &mut Screen,
    steps: &mut Steps,
    bytes: Option<u64>,
    work: impl FnOnce(&dyn Fn(u64)) -> Result<T, Failure> + Send,
) -> Result<T, Failure> {
    let Some(all) = bytes else {
        return work(&|_| {});
    };
    let (compared, is_done) = (AtomicU64::new(0), AtomicBool::new(false));
    let now = || match is_done.load(Ordering::Relaxed) {
        true => vec![Step::done(
            "Compared every byte",
            vec![vec![dim(size(all))]],
        )],
        false => {
            let bytes = compared.load(Ordering::Relaxed).min(all);
            let progress = progress(bytes * 100 / all.max(1), bytes, all, None);
            vec![Step::now("Comparing every byte", progress)]
        }
    };
    steps.run(engine, screen, &now, || {
        let result = work(&|bytes| compared.store(bytes, Ordering::Relaxed))?;
        is_done.store(true, Ordering::Relaxed);
        Ok(result)
    })
}

fn ask(found: &Found, item: &Item, short: &str, screen: &mut Screen) -> Result<(), Failure> {
    if !screen.can_ask {
        let clean = format!("purgd clean --review {short}");
        let text = "It asks before it moves anything.";
        screen.advise(look_first("Want it gone?"), &clean, text);
        return Ok(());
    }
    let question = [plain("Add it to your next clean?")];
    let buttons = [
        (Style::Caution, "Yes, I've looked"),
        (Style::Button, "Keep it"),
    ];
    let answer = screen.choose(&question, &buttons, 0);
    screen.print([]);
    if answer != Some(0) {
        screen.print([dim("Kept. Nothing changes.")]);
        return Ok(());
    }
    found.review(item)?;
    screen.done("Added to your next clean.");
    in_plan(screen);
    Ok(())
}

fn in_plan(screen: &mut Screen) {
    let text = "It's in there, unticked until you tick it.";
    screen.advise(next("Want to see the plan?"), "purgd clean", text);
}

fn shared(details: &Details, screen: &Screen) -> Vec<Line> {
    let finding = details.item.finding;
    if finding.shared == 0 {
        return Vec::new();
    }
    let others = &details.shared_with;
    let names = others.iter().take(3);
    let mut names: Vec<_> = names.map(|other| screen.tidy(other.as_ref())).collect();
    if others.len() > 3 {
        names.push(format!("{} more", others.len() - 3));
    }
    let (all, freed) = (size(finding.shared), size(finding.freed));
    let text = format!("{all} here is also used by {}.", names.join(" and "));
    let rest = format!("It stays when you clean this, so it isn't counted in {freed}.");
    vec![fact("Shared", text), vec![dim("").left(17), dim(rest)]]
}

fn inside(details: &Details, screen: &Screen) -> Vec<Line> {
    let inside = &details.inside;
    if inside.is_empty() {
        return Vec::new();
    }
    let width = screen.inner().saturating_sub(27);
    let row = |size: Span, name: Span, changed: &str| {
        let name = name.tab(width);
        vec![size.right(8), plain("  "), name, dim(changed)]
    };
    let mut lines = vec![row(dim("Size"), dim("Inside"), "Last changed")];
    // Largest first, so what is left out is at the end.
    let all = screen.options.verbose;
    let more = if all { "" } else { ". To list them: -v" };
    let shown = listed(inside.iter().map(|inner| inner.bytes), all);
    let (shown, left) = inside.split_at(shown);
    for inner in shown {
        let (bytes, name) = (plain(size(inner.bytes)), plain(&inner.name));
        lines.push(row(bytes, name, &ago(inner.changed)));
    }
    if !left.is_empty() {
        let bytes = size(left.iter().map(|inner| inner.bytes).sum());
        let text = format!("  and {}{more}", count(left.len(), "smaller one"));
        lines.push(vec![dim(bytes).right(8), dim(text)]);
    }
    lines
}

pub fn head(name: &str, state: Span, bytes: u64, screen: &Screen) -> Line {
    let (name, bytes) = (label(name), bold(size(bytes)));
    let used = name.width() + state.width() + 4;
    let space = screen.inner().saturating_sub(used).max(bytes.width());
    vec![name, plain("  "), state, bytes.right(space)]
}

pub fn fact(name: &str, text: String) -> Line {
    vec![plain("  "), dim(name).left(15), plain(text)]
}

/// Texts in the catalog have no full stop at the end.
fn sentence(text: &str) -> String {
    match text.ends_with(['.', '!', '?']) {
        true => text.to_owned(),
        false => format!("{text}."),
    }
}
