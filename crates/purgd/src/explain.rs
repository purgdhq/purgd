//! `purgd explain`: what an item is, and what happens if it goes.

use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::{Details, Engine, Failure, Found, Group, Item};
use serde_json::json;

use crate::Outcome;
use crate::scan::{listed, look};
use crate::screen::{
    Line, Screen, Span, Style, ago, bold, count, dim, green, label, look_first, next, plain, quote,
    size, yellow,
};

pub fn explain(engine: &Engine, screen: &mut Screen, text: &str) -> Outcome {
    let found = look(engine, screen, false)?;
    let report = found.report();
    let at = report.find(text, &screen.home)?;
    let item = &report.items[at];
    let details = found.explain(item);
    if screen.options.json {
        screen.json(&json!(details));
        return Ok(true);
    }
    let (finding, group) = (item.finding, item.group);
    let entry = &finding.entry;

    let state = match group {
        Group::Safe => green("● Safe"),
        Group::Review => yellow("● Needs a look"),
        Group::Kept => dim("● Kept"),
        Group::System => dim("● Outside your home"),
    };
    let (name, bytes) = (label(&entry.name), bold(size(finding.freed)));
    let used = name.width() + state.width() + 4;
    let space = screen.inner().saturating_sub(used).max(bytes.width());
    let head = vec![name, plain("  "), state, bytes.right(space)];

    let mut about = vec![
        fact("Where", screen.tidy(&finding.path)),
        fact("What it is", sentence(&entry.what)),
    ];
    if finding.verdict == Verdict::Review {
        let why = finding.reason.as_deref().or(entry.condition.as_deref());
        let why = why.unwrap_or("Only you know whether you still need it.");
        about.push(fact("Why ask", sentence(why)));
    }
    about.push(fact("If removed", sentence(&entry.if_removed)));
    let back = match entry.comes_back {
        true => "Yes, as you use it.",
        false => "No.",
    };
    about.push(fact("Comes back", back.to_owned()));
    if let (Group::Safe, Some(condition)) = (group, &entry.condition) {
        let condition = condition.strip_prefix("Only when ").unwrap_or(condition);
        about.push(fact("Only when", sentence(condition)));
        let state = match &details.in_use {
            Some(programs) => yellow(format!("! {programs}")),
            None => green("✓ Not in use now"),
        };
        about.push(vec![dim("").left(15), state]);
    }
    // Outside the home, that is the hint.
    if let Some(command) = entry
        .tool_command
        .as_ref()
        .filter(|_| group != Group::System)
    {
        about.push(fact("Clean it with", command.clone()));
    }
    about.push(fact("Last changed", ago(finding.newest)));

    let inside = match group == Group::Review || screen.options.verbose {
        true => inside(&details, screen),
        false => Vec::new(),
    };
    screen.show(&[vec![head], about, shared(&details, screen), inside]);

    let short = quote(&report.short(at, &screen.home));
    match (group, finding.clean) {
        (Group::Safe, Some(_)) => {
            let text = "It goes to the Trash, so you can undo it.";
            let title = next("Want it gone?");
            screen.advise(title, &format!("purgd clean {short}"), text);
        }
        (Group::Review, Some(Clean::Trash)) if item.reviewed => {
            let text = "It's in the plan, unticked until you tick it.";
            screen.advise(next("You looked at it."), "purgd clean", text);
        }
        (Group::Review, Some(Clean::Trash)) => ask(&found, item, &short, screen)?,
        (Group::Review, Some(Clean::NeverWhole)) => {
            let text = "purgd never cleans all of it. Remove what you don't need yourself.";
            screen.show(&[vec![vec![dim(text)]]]);
        }
        (Group::System, Some(_)) => {
            let title = match finding.verdict {
                Verdict::Review => look_first("Want it gone?"),
                _ => next("Want it gone?"),
            };
            let command = entry.tool_command.as_deref().unwrap_or_default();
            screen.advise(title, command, "Run it yourself.");
        }
        _ => {}
    }
    Ok(true)
}

/// Asks whether to add a Review item to the next plan.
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
    if screen.choose(&question, &buttons, 0) != Some(0) {
        screen.print([dim("Kept. Nothing changes.")]);
        return Ok(());
    }
    found.review(item)?;
    screen.done("Added. It'll be in the plan next time, still unticked until you tick it.");
    screen.print([green("purgd clean"), dim("  see the plan")]);
    Ok(())
}

/// Space that stays because something else uses it too.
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
    vec![fact("Shared", text), vec![dim("").left(15), dim(rest)]]
}

fn inside(details: &Details, screen: &Screen) -> Vec<Line> {
    let inside = &details.inside;
    if inside.is_empty() {
        return Vec::new();
    }
    let width = screen.inner().saturating_sub(26);
    let row = |size: Span, name: Span, changed: &str| {
        let (size, name) = (size.right(8), name.left(width));
        vec![size, plain("  "), name, plain("  "), dim(changed)]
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

fn fact(name: &str, text: String) -> Line {
    vec![dim(name).left(15), plain(text)]
}

/// Texts in the catalog have no full stop at the end.
fn sentence(text: &str) -> String {
    match text.ends_with(['.', '!', '?']) {
        true => text.to_owned(),
        false => format!("{text}."),
    }
}
