use std::sync::atomic::{AtomicU64, Ordering};

use purgd_core::assess::Finding;
use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::{Details, Engine, Failure, Group, Item, Report, quote};
use serde_json::{Value, json};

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
    let (at, report) = (item, found.report());
    let item = &report.items[at];
    let (group, finding) = (item.group, item.finding);
    let details = comparing(engine, screen, item, |progress| {
        found.explain(item, progress)
    })?;
    if screen.options.json {
        let mut all = json!(item);
        if let (Some(all), Value::Object(details)) = (all.as_object_mut(), json!(details)) {
            all.extend(details);
        }
        screen.json(&all);
        return Ok(true);
    }
    let card = screen.page(&card(
        finding.exact_name(),
        group,
        finding,
        &details,
        screen,
    ));
    screen.print_all(card);
    if group == Group::Review && screen.can_ask {
        // Somebody saw it, so they can tick it. Without a database they look once more.
        let _ = found.review(item);
    }
    let short = quote(&report.short(at, &screen.home));
    offer(item, &details, &short, screen);
    Ok(true)
}

/// All about one item, or about something in it, here and in a list.
pub fn card(
    name: &str,
    group: Group,
    finding: &Finding,
    details: &Details,
    screen: &Screen,
) -> Vec<Vec<Line>> {
    let state = match group {
        Group::Safe => green("●  Safe"),
        Group::Review => yellow("●  Needs a look"),
        Group::Unknown => plain("●  Unknown"),
        Group::Immovable => yellow("●  Can't be moved"),
        Group::Kept => dim("●  Kept"),
        Group::System => dim("●  System"),
    };
    let head = head(name, state, finding.freed, screen);
    let inside = match matches!(group, Group::Review | Group::Unknown | Group::Immovable)
        || screen.options.verbose
    {
        true => inside(details, screen),
        false => Vec::new(),
    };
    let about = about(group, finding, details, screen);
    vec![vec![head], about, shared(finding, details, screen), inside]
}

/// What can be done with it.
fn offer(item: &Item, details: &Details, short: &str, screen: &mut Screen) {
    let Item { group, finding, .. } = item;
    let clean = format!("purgd clean {short}");
    match (group, finding.clean, &finding.entry.tool_command) {
        (_, Some(Clean::Tool), Some(command)) => {
            // No Trash and no way back, unlike what purgd does.
            let title = "Want it gone? Run this command yourself.";
            let title = match finding.verdict {
                Verdict::Review => look_first(title),
                _ => next(title),
            };
            screen.advise(title, command);
        }
        (Group::Unknown | Group::Immovable, _, _) if finding.entry.clean == Clean::NeverWhole => {
            let title = "Never cleaned whole. Want to offer old files?";
            screen.advise(look_first(title), "purgd rules");
        }
        // It says already what to do first.
        (Group::Safe | Group::Review, Some(_), _) if details.in_use.is_some() => {}
        // It says what moving it means, and that is for the user to decide.
        (Group::Unknown, Some(_), _) => {}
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
    let immovable = report.in_group(Group::Immovable);
    let system_items = report.in_group(Group::System);
    if screen.options.json {
        let items = |all: &[usize]| all.iter().map(|i| &report.items[*i]).collect::<Vec<_>>();
        screen.json(&json!({
            "in_use": items(&in_use),
            "immovable": items(&immovable),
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
    let immovable = immovable.iter().map(|i| &report.items[*i]);
    let immovable = immovable.filter(|item| item.finding.freed >= SMALL);
    let mut stuck: Vec<_> = immovable
        .flat_map(|item| {
            let (finding, why) = (item.finding, item.cannot_move.unwrap_or_default());
            stays_row(
                size(finding.freed),
                &finding.entry.name,
                why.to_owned(),
                screen,
            )
        })
        .collect();
    if !stuck.is_empty() {
        stuck.insert(
            0,
            section("Can't be moved", "Every clean leaves these where they are."),
        );
    }
    let hidden = hidden::part(&report, screen);
    let is_nothing =
        used.is_empty() && stuck.is_empty() && system_items.is_empty() && hidden.is_empty();
    let has_hidden = !hidden.is_empty();
    let parts = [
        vec![head],
        used,
        stuck,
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
    let programs: Vec<_> = report.unchecked.iter().cloned().collect();
    // Some are only named by what they do, such as "(sd-pam)".
    let example = programs.iter().find(|name| !name.starts_with('('));
    let example = example.unwrap_or(&programs[0]);
    let who = match programs.len() {
        1 => format!("{example} has open."),
        many => {
            let all = match screen.options.verbose {
                true => format!(": {}.", names(&programs, many, " and ")),
                false => format!(", such as {example}.  Names: -v"),
            };
            format!("{many} background programs have open{all}")
        }
    };
    let text = format!("purgd can't see which files {who}");
    vec![vec![dim(text)]]
}

fn about(group: Group, finding: &Finding, details: &Details, screen: &Screen) -> Vec<Line> {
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
    if let Some(why) = &details.why_not {
        about.push(fact("Why not", sentence(why)));
    } else if group == Group::Review {
        let why = finding.reason.as_deref().or(entry.condition.as_deref());
        let why = why.unwrap_or("Only you know whether you still need it.");
        about.push(fact("Why ask", sentence(why)));
    }
    if !entry.if_removed.is_empty() {
        about.push(fact("If it goes", sentence(&entry.if_removed)));
    }
    about.push(fact("Where", screen.tidy(&finding.path)));
    about.push(fact("Last changed", ago(finding.newest)));
    let hidden = &details.hidden_inside;
    if !hidden.names.is_empty() {
        let mut names = hidden.names.clone();
        if hidden.more > 0 {
            names.push(format!("{} more", hidden.more));
        }
        about.push(fact("Hidden inside", names.join(", ")));
    }
    if hidden.has_git {
        about.push(more("Work that was never pushed is only here.".to_owned()));
    }
    if let Some(programs) = &details.in_use {
        about.push(vec![
            dim("Right now").left(FACT),
            yellow(format!("!  {programs}")),
        ]);
    } else if let (Group::Safe, Some(condition)) = (group, &entry.condition) {
        let condition = condition.strip_prefix("Only when ").unwrap_or(condition);
        // Names such as uv keep their spelling.
        let condition = match condition.split_once(' ') {
            Some(("no", rest)) => format!("No {rest}"),
            Some(("the", rest)) => format!("The {rest}"),
            _ => condition.to_owned(),
        };
        let check = "purgd checks that nothing in it is open.";
        about.push(fact(
            "Safe when",
            format!("{} {check}", sentence(&condition)),
        ));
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

fn shared(finding: &Finding, details: &Details, screen: &Screen) -> Vec<Line> {
    if finding.shared == 0 {
        return Vec::new();
    }
    let others = details.shared_with.iter();
    let others: Vec<_> = others.map(|other| screen.tidy(other.as_ref())).collect();
    let others = names(&others, FEW, " and ");
    let (all, freed) = (size(finding.shared), size(finding.freed));
    let text = format!("{all} here is also used by {others}.");
    let name = &finding.entry.name;
    let rest = format!("That space stays when you clean {name}, so {freed} leaves it out.");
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
