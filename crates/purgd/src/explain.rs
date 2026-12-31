use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use purgd_core::assess::Finding;
use purgd_core::catalog::{Clean, Verdict};
use purgd_core::engine::{Details, Engine, Failure, Group, Item, quote};
use serde_json::{Value, json};

use crate::Outcome;
use crate::card::card;
use crate::clean::old_scan;
use crate::duplicates;
use crate::scan::{find_one, in_progress, progress};
use crate::screen::{FEW, Screen, Span, look_first, next, plain};
use crate::text::count;

pub fn explain(engine: &Engine, screen: &mut Screen, text: Option<&str>) -> Outcome {
    let Some(text) = text else {
        let error = "Name an item: purgd explain npm-cache";
        return Err(Failure::new(error, ""));
    };
    // A folder with this name is `./duplicates`.
    if text == duplicates::NAME {
        return duplicates::explain(engine, screen);
    }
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
    // That was clear enough to find it, and another name could mean two things.
    offer(
        item,
        &details,
        &quote(&screen.tidy(Path::new(text))),
        screen,
    );
    Ok(true)
}

/// What can be done with it.
fn offer(item: &Item, details: &Details, name: &str, screen: &mut Screen) {
    let Item { group, finding, .. } = item;
    let clean = format!("purgd clean {name}");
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
        (Group::Review, Some(_), _) | (_, Some(Clean::System(_)), _) => {
            screen.advise_free(look_first, finding.freed, &clean)
        }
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
