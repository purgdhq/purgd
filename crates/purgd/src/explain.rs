use std::sync::atomic::{AtomicU64, Ordering};

use purgd_core::assess::Finding;
use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::Row::Around;
use purgd_core::engine::{Details, Engine, Failure, Group, Item, Report, quote};
use serde_json::{Value, json};

use crate::Outcome;
use crate::card::card;
use crate::clean::old_scan;
use crate::scan::{find_one, in_progress, last_scan, progress};
use crate::screen::rows::{Columns, Place, Row, START, room_for_names};
use crate::screen::{FEW, Line, Screen, Span, bold, dim, look_first, next, plain, yellow};
use crate::text::{count, names, width_of};
use crate::{duplicates, hidden};

pub fn explain(engine: &Engine, screen: &mut Screen, text: Option<&str>) -> Outcome {
    // Folders with these names are `./hidden` and `./duplicates`.
    let text = match text {
        None => return stays(engine, screen),
        Some("hidden") => return hidden::explain(engine, screen),
        Some(duplicates::NAME) => return duplicates::explain(engine, screen),
        Some(text) => text,
    };
    let (found, at) = find_one(engine, screen, text)?;
    let report = found.report();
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
        &finding.entry.name,
        group,
        finding,
        &details,
        false,
        screen,
    ));
    screen.print_all([old_scan(engine, &found), card].concat());
    let short = quote(&report.short(at, &screen.home));
    offer(item, &details, &short, screen);
    Ok(true)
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
        _ if details.in_parts => {
            let command = format!("purgd scan {}", quote(&screen.tidy(&finding.path)));
            screen.advise_with(next, &[next("Choose what goes with")], &command);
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

/// The names of the programs, or how many they are.
pub fn used_by(finding: &Finding) -> String {
    let programs: Vec<_> = finding.in_use.iter().cloned().collect();
    match programs.len() {
        many if many > FEW => count(many, "program"),
        _ => programs.join(", "),
    }
}

/// What a command can free, and how much the rest is.
fn stays(engine: &Engine, screen: &mut Screen) -> Outcome {
    let found = last_scan(engine, screen, None, false)?;
    let report = found.report();
    let system = report.in_group(Group::System).into_iter();
    let commands = system.map(|i| &report.items[i]).filter(|item| {
        let Finding { entry, freed, .. } = item.finding;
        entry.tool_command.is_some() && *freed > 0
    });
    let commands: Vec<_> = commands.collect();
    if screen.options.json {
        screen.json(&json!({
            "commands": commands,
            "rest_bytes": report.rest_bytes,
            "hidden": report.hidden,
            "unchecked": report.unchecked,
        }));
        return Ok(true);
    }
    let row = |mark, bytes, name: &str, last: &str| Row {
        mark,
        bytes,
        place: Place::default(),
        name: name.to_owned(),
        last: last.to_owned(),
        is_kept: false,
    };
    let rows = found.grouped(&report, &report.choose(&[], true).items);
    let rest = match found.rest(&report, &rows) {
        Some(Around(all)) => all.finding.freed,
        _ => 0,
    };
    let freed = commands.iter().map(|item| item.finding.freed);
    let rest = rest.saturating_sub(freed.sum());
    let commands = commands.iter().map(|item| {
        let Finding { entry, freed, .. } = item.finding;
        let mark = match item.finding.verdict {
            Verdict::Review => yellow(" ! "),
            _ => plain(""),
        };
        let command = entry.tool_command.as_deref().unwrap_or_default();
        row(mark, *freed, &entry.name, command)
    });
    let commands: Vec<_> = commands.collect();
    let mut stays = vec![row(plain(""), rest, "System and apps", "")];
    if hidden::is_worth_showing(report.hidden) {
        let bytes = hidden::bytes(report.hidden);
        stays.push(row(plain(""), bytes, "Hidden", "purgd explain hidden"));
    }
    let all = || commands.iter().chain(&stays);
    let widest = all().map(|row| width_of(&row.name)).max().unwrap_or(0);
    // Names are whole, so only commands that fit beside them are in the column.
    let room = room_for_names(screen).saturating_sub(widest + 4);
    let last = all().map(|row| width_of(&row.last));
    let last = last.filter(|width| screen.is_piped() || *width <= room);
    let columns = Columns::with_both(widest, last.max().unwrap_or(0), screen);
    let mut lines = old_scan(engine, &found);
    for (title, rows) in [
        ("You can free this with a command", commands),
        ("The rest stays", stays),
    ] {
        if !rows.is_empty() {
            lines.extend([Vec::new(), vec![plain("   "), bold(title)]]);
            let rows = rows.into_iter();
            lines.extend(rows.flat_map(|row| with_command(row, &columns, screen)));
        }
    }
    lines.extend(screen.page(&[unchecked(&report, screen)]));
    screen.print_all(lines);
    Ok(true)
}

/// People paste the command, so it is never shortened. Without room it is below.
fn with_command(mut row: Row, columns: &Columns, screen: &Screen) -> Vec<Line> {
    if columns.has_room(&row.last) {
        return vec![columns.row(false, row)];
    }
    let command = vec![plain(" ".repeat(START)), dim(std::mem::take(&mut row.last))];
    let command = screen.fold(command, screen.width.saturating_sub(1));
    [vec![columns.row(false, row)], command].concat()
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
                false => format!(", such as {example}. All names: purgd explain -v"),
            };
            format!("{many} background programs have open{all}")
        }
    };
    let text = format!("purgd can't see which files {who}");
    vec![vec![dim(text)]]
}

/// Only takes time for a possible copy.
pub fn comparing<T: Send>(
    engine: &Engine,
    screen: &mut Screen,
    item: &Item,
    work: impl FnOnce(&dyn Fn(u64)) -> Result<T, Failure> + Send,
) -> Result<T, Failure> {
    if item.finding.may_be_duplicate_of.is_none() {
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
