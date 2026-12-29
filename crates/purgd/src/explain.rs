use std::sync::atomic::{AtomicU64, Ordering};

use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::{Details, Engine, Failure, Group, Item, Report, quote};
use serde_json::json;

use crate::Outcome;
use crate::clean::from_scan;
use crate::hidden;
use crate::scan::{One, SMALL, find_one, in_progress, last_scan, progress};
use crate::screen::{
    FEW, Line, Screen, Span, bold, dim, green, label, look_first, next, plain, yellow,
};
use crate::text::{ago, count, names, size};

pub fn explain(engine: &Engine, screen: &mut Screen, text: Option<&str>) -> Outcome {
    // A folder with this name is `./hidden`.
    let text = match text {
        None => return stays(engine, screen),
        Some("hidden") => return hidden::explain(engine, screen),
        Some(text) => text,
    };
    let One { found, item, .. } = find_one(engine, screen, text)?;
    let report = found.report();
    let at = match item {
        Some(at) => at,
        None => return Err(not_one(engine, &report, text, screen)?),
    };
    let item = &report.items[at];
    let details = comparing(engine, screen, item, |progress| {
        found.explain(item, progress)
    })?;
    if screen.options.json {
        screen.json(&json!(details));
        return Ok(true);
    }
    let card = screen.page(&card(&details, screen));
    screen.print_all(card);
    if item.group == Group::Review && screen.can_ask {
        // Somebody saw it, so they can tick it. Without a database they look once more.
        let _ = found.review(item);
    }
    let short = quote(&report.short(at, &screen.home));
    offer(&details, &short, screen);
    Ok(true)
}

/// Why this path isn't an item.
fn not_one(
    engine: &Engine,
    report: &Report,
    text: &str,
    screen: &Screen,
) -> Result<Failure, Failure> {
    let folder = engine.path_of(text)?.filter(|path| path.is_dir());
    let inside = report.choose(&[], true).items.len();
    let Some(folder) = folder.filter(|_| inside > 0) else {
        report.find(text, &screen.home)?;
        return Ok(Failure::new(format!("{text} isn't an item."), ""));
    };
    let folder = screen.tidy(&folder);
    let items = count(inside, "item");
    let command = format!("purgd scan {}", quote(&folder));
    Ok(Failure::with_command(
        format!("{folder} is a folder with {items} in it."),
        "See what is in there.",
        command,
    ))
}

/// All about one item, here and in a list.
pub fn card(details: &Details, screen: &Screen) -> Vec<Vec<Line>> {
    let Item { group, finding, .. } = details.item;
    let state = match group {
        Group::Safe => green("●  Safe"),
        Group::Review => yellow("●  Needs a look"),
        Group::Kept => dim("●  Kept"),
        Group::System => dim("●  System"),
    };
    // Every byte of a copy was compared.
    let head = head(finding.exact_name(), state, finding.freed, screen);
    let inside = match *group == Group::Review || screen.options.verbose {
        true => inside(details, screen),
        false => Vec::new(),
    };
    let about = about(details, screen);
    vec![vec![head], about, shared(details, screen), inside]
}

/// What can be done with it.
fn offer(details: &Details, short: &str, screen: &mut Screen) {
    let Item { group, finding, .. } = details.item;
    let clean = format!("purgd clean {short}");
    match (group, finding.clean, &finding.entry.tool_command) {
        (_, Some(Clean::Tool), Some(command)) => {
            // No Trash and no way back, unlike what purgd does.
            let title = "Want it gone? Run it yourself.";
            let title = match finding.verdict {
                Verdict::Review => look_first(title),
                _ => next(title),
            };
            screen.advise(title, command);
        }
        (Group::Review, Some(Clean::NeverWhole), _) => {
            let title = "Never cleaned whole. Want to offer old files?";
            screen.advise(look_first(title), "purgd rules");
        }
        // It says already what to do first.
        (Group::Safe | Group::Review, Some(_), _) if details.in_use.is_some() => {}
        (Group::Safe, Some(_), _) => screen.advise_free(next, finding.freed, &clean),
        (Group::Review, Some(_), _) => screen.advise_free(look_first, finding.freed, &clean),
        _ => screen.end([plain("   purgd leaves this alone.")]),
    }
}

/// What a clean leaves out, and why.
fn stays(engine: &Engine, screen: &mut Screen) -> Outcome {
    let found = last_scan(engine, screen, None, false)?;
    let report = found.report();
    let in_use = report.in_use();
    let system_items = report.in_group(Group::System);
    if screen.options.json {
        let items = |all: &[usize]| all.iter().map(|i| &report.items[*i]).collect::<Vec<_>>();
        screen.json(&json!({
            "in_use": items(&in_use),
            "system": items(&system_items),
            "hidden": report.hidden,
            "unchecked": report.unchecked,
        }));
        return Ok(true);
    }
    let mut head = vec![label("What stays, and why"), plain("  ")];
    head.extend(from_scan(engine, &found));
    let mut used = Vec::new();
    for i in in_use {
        let finding = report.items[i].finding;
        let programs: Vec<_> = finding.in_use.iter().cloned().collect();
        let programs = match programs.len() {
            many if many > FEW => count(many, "program"),
            _ => programs.join(", "),
        };
        used.extend(stays_row(
            size(finding.freed),
            &finding.entry.name,
            programs,
            screen,
        ));
    }
    if !used.is_empty() {
        used.insert(0, section("In use", "Close the program, then clean again."));
    }
    let hidden = hidden::part(&report, screen);
    let is_nothing = used.is_empty() && system_items.is_empty() && hidden.is_empty();
    let has_hidden = !hidden.is_empty();
    let parts = [
        vec![head],
        used,
        system(&report, screen),
        hidden,
        unchecked(&report, screen),
    ];
    let lines = screen.page(&parts);
    screen.print_all(lines);
    if is_nothing {
        screen.end([plain("   Nothing stays that a clean could take.")]);
    } else if has_hidden {
        let title = plain("See more of the hidden space with");
        screen.advise_with(next, &[title], "purgd explain hidden");
    }
    Ok(true)
}

pub fn section(name: &str, about: &str) -> Line {
    vec![bold(name), dim(format!("  {about}"))]
}

pub fn stays_row(bytes: String, name: &str, note: String, screen: &Screen) -> Vec<Line> {
    let line = vec![
        plain(bytes).right(9),
        plain("  "),
        plain(name).tab(screen.name(11)),
    ];
    screen.beside(line, 11, dim(note))
}

/// What purgd can't clean itself, each with the command that can.
pub fn system(report: &Report, screen: &Screen) -> Vec<Line> {
    let items = report.in_group(Group::System);
    if items.is_empty() {
        return Vec::new();
    }
    let rows = items.iter().flat_map(|i| {
        let finding = report.items[*i].finding;
        let (entry, mut name) = (&finding.entry, finding.entry.name.clone());
        if entry.tool_command.is_some() && finding.verdict == Verdict::Review {
            name += ", needs a look";
        }
        let command = entry.tool_command.clone();
        let note = command.unwrap_or_else(|| screen.short(&finding.path));
        stays_row(size(finding.freed), &name, note, screen)
    });
    let about = section("System", "purgd shows the command, you run it.");
    [about].into_iter().chain(rows).collect()
}

/// Safety rule 4: programs that can have files open without purgd knowing.
pub fn unchecked(report: &Report, screen: &Screen) -> Vec<Line> {
    if report.unchecked.is_empty() {
        return Vec::new();
    }
    let mut programs: Vec<_> = report.unchecked.iter().cloned().collect();
    // Everyone has it, and knows its name.
    programs.sort_by_key(|name| name != "systemd");
    let most = if screen.options.verbose {
        programs.len()
    } else {
        1
    };
    let them = if programs.len() == 1 { "it" } else { "them" };
    let programs = names(&programs, most, " and ");
    let text = format!("Linux keeps {programs} private, so purgd can't check {them}.");
    vec![vec![dim(text)]]
}

fn about(details: &Details, screen: &Screen) -> Vec<Line> {
    let Item { group, finding, .. } = details.item;
    let entry = &finding.entry;
    let mut about = Vec::new();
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
        about.push(fact("If it goes", sentence(&entry.if_removed)));
    }
    about.push(fact("Where", screen.tidy(&finding.path)));
    about.push(fact("Last changed", ago(finding.newest)));
    if let Some(programs) = &details.in_use {
        about.push(vec![
            dim("Right now").left(FACT),
            yellow(format!("!  {programs}")),
        ]);
    } else if let (Group::Safe, Some(condition)) = (group, &entry.condition) {
        let condition = condition.strip_prefix("Only when ").unwrap_or(condition);
        about.push(fact("Only when", sentence(condition)));
    }
    about
}

/// Only takes time for a possible copy.
pub fn comparing<T: Send>(
    engine: &Engine,
    screen: &mut Screen,
    item: &Item,
    work: impl FnOnce(&dyn Fn(u64)) -> Result<T, Failure> + Send,
) -> Result<T, Failure> {
    if item.finding.may_be_copy_of.is_none() {
        return work(&|_| {});
    }
    let (all, compared) = (item.finding.freed, AtomicU64::new(0));
    let picture = |sign: Span, screen: &Screen| {
        let bytes = compared.load(Ordering::Relaxed).min(all);
        let progress = progress(bytes * 100 / all.max(1), bytes, all);
        in_progress(sign, "Comparing every byte", &progress, screen)
    };
    screen.during(&engine.stop, &picture, || {
        work(&|bytes| compared.store(bytes, Ordering::Relaxed))
    })
}

fn shared(details: &Details, screen: &Screen) -> Vec<Line> {
    let finding = details.item.finding;
    if finding.shared == 0 {
        return Vec::new();
    }
    let others = details.shared_with.iter();
    let others: Vec<_> = others.map(|other| screen.tidy(other.as_ref())).collect();
    let others = names(&others, FEW, " and ");
    let (all, freed) = (size(finding.shared), size(finding.freed));
    let text = format!("{all} here is also used by {others}.");
    let rest = format!("It stays when you clean this, so it isn't counted in {freed}.");
    vec![fact("Shared", text), more(rest)]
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
    let shown = match all {
        true => inside
            .iter()
            .take_while(|inner| inner.bytes >= SMALL)
            .count(),
        false => inside.len().min(3),
    };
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

/// How wide the names of facts are.
const FACT: usize = 15;

pub fn fact(name: &str, text: String) -> Line {
    vec![dim(name).left(FACT), plain(text)]
}

/// Below a fact.
pub fn more(text: String) -> Line {
    vec![dim("").left(FACT), dim(text)]
}

/// Texts in the catalog have no full stop at the end.
fn sentence(text: &str) -> String {
    match text.ends_with(['.', '!', '?']) {
        true => text.to_owned(),
        false => format!("{text}."),
    }
}
