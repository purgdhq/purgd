//! `purgd explain`: what an item is, and what happens if it goes.

use purgd_core::catalog::Clean;
use purgd_core::engine::{Details, Engine, Failure, Found, Group, Item};
use serde_json::json;

use crate::Outcome;
use crate::scan::{SMALL, look};
use crate::screen::{
    Line, Screen, Style, ago, bold, count, dim, green, label, plain, quote, size, yellow,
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

    let unsure = "Only you know whether you still need it.";
    let why = finding.reason.as_deref().or(entry.condition.as_deref());
    let back = if entry.comes_back {
        "Yes, as you use it."
    } else {
        "No."
    };
    let mut about = vec![
        ("Where", screen.tidy(&finding.path)),
        ("What it is", sentence(&entry.what)),
        ("Why ask", sentence(why.unwrap_or(unsure))),
        ("If removed", sentence(&entry.if_removed)),
        ("Comes back", back.to_owned()),
    ];
    if group != Group::Review {
        about.remove(2);
    }
    let mut about: Vec<_> = about
        .into_iter()
        .map(|(name, text)| fact(name, text))
        .collect();
    if let (Group::Safe, Some(condition)) = (group, &entry.condition) {
        let condition = condition.strip_prefix("Only when ").unwrap_or(condition);
        about.push(fact("Only when", sentence(condition)));
        let state = match &details.in_use {
            Some(programs) => yellow(format!("! {programs}")),
            None => green("✓ Not in use now"),
        };
        about.push(vec![dim("").left(15), state]);
    }
    if let Some(command) = &entry.tool_command {
        about.push(fact("Clean it with", command.clone()));
    }
    about.push(fact("Last changed", ago(finding.newest)));

    let inside = match group == Group::Review || screen.options.verbose {
        true => inside(&details, screen),
        false => Vec::new(),
    };
    screen.show(&[vec![head], about, shared(&details, screen), inside]);
    screen.print([]);

    let short = quote(&report.short(at, &screen.home));
    match (group, finding.clean) {
        (Group::Safe, Some(_)) => {
            let clean = green(format!("purgd clean {short}"));
            let more = "    -v  the biggest folders inside, with their ages";
            let has_more = screen.is_wide() && !screen.options.verbose;
            let more = dim(if has_more { more } else { "" });
            screen.print([clean, dim("  move it to the Trash"), more]);
        }
        (Group::Review, Some(Clean::Trash)) if item.reviewed => {
            screen.done("You looked at it. It's in the plan: purgd clean");
        }
        (Group::Review, Some(Clean::Trash)) => ask(&found, item, &short, screen)?,
        (Group::Review, Some(Clean::NeverWhole)) => {
            let text = "purgd never cleans all of it. Remove what you don't need yourself.";
            screen.print([dim(text)]);
        }
        _ => {}
    }
    Ok(true)
}

/// Asks whether to add a Review item to the next plan.
fn ask(found: &Found, item: &Item, short: &str, screen: &mut Screen) -> Result<(), Failure> {
    if !screen.can_ask {
        let clean = green(format!("purgd clean --review {short}"));
        screen.print([plain("If you don't need it: "), clean]);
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
    let space = || plain("  ");
    let head = vec![
        dim("Size").right(8),
        space(),
        dim("Inside").left(width),
        space(),
    ];
    let mut lines = vec![[head, vec![dim("Last changed")]].concat()];
    // Largest first, so what is left out is at the end.
    let (shown, more) = match screen.options.verbose {
        true => (
            inside
                .iter()
                .take_while(|inner| inner.bytes >= SMALL)
                .count(),
            "",
        ),
        false => (inside.len().min(3), " · -v to list"),
    };
    let (shown, left) = inside.split_at(shown);
    for inner in shown {
        let (bytes, name) = (
            plain(size(inner.bytes)).right(8),
            plain(&inner.name).left(width),
        );
        lines.push(vec![bytes, space(), name, space(), dim(ago(inner.changed))]);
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
    let end = if text.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("{text}{end}")
}
