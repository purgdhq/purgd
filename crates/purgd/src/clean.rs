use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use clap::Args;
use purgd_core::engine::{Choice, Engine, Failure, Found, Group, Reason, Report, quote};

use crate::Outcome;
use crate::duplicates;
use crate::list::{End, List, Make, as_json, end, reason, stay};
use crate::rounds::Rounds;
use crate::scan::{all_tidy, command, find_one, last_scan, scan_now};
use crate::screen::{FEW, Line, Screen, bold, dim, green, look_first, next, plain, yellow};
use crate::text::{count, size};

#[derive(Args)]
pub struct CleanArgs {
    /// Names or paths from `purgd scan`, or a folder. Without any, everything
    items: Vec<String>,
    /// Move all Safe items without asking
    #[arg(short, long)]
    yes: bool,
    /// Scan first, instead of using the last scan
    #[arg(short, long)]
    scan: bool,
}

/// What a clean is about.
struct Subject<'e> {
    found: Found<'e>,
    /// The items that the user named. None for everything, or a folder.
    named: Vec<usize>,
    is_folder: bool,
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    // A folder with this name is `./duplicates`.
    if args.items == [duplicates::NAME] {
        return duplicates::clean(engine, screen, args.yes, args.scan);
    }
    let mut rounds = Rounds::default();
    let result = choose(engine, screen, args, &mut rounds);
    rounds.end(result, screen)
}

fn choose(engine: &Engine, screen: &mut Screen, args: &CleanArgs, rounds: &mut Rounds) -> Outcome {
    let is_asked = !args.yes;
    let mut is_new = args.scan;
    loop {
        let mut subject = subject(engine, screen, &args.items, is_new)?;
        let Subject {
            found,
            named,
            is_folder,
        } = &mut subject;
        let is_folder = *is_folder;
        let report = found.report();
        let mut choice = report.choose(named, is_asked);
        let can_ask = is_asked && screen.can_ask && !screen.options.json;
        let texts = named
            .iter()
            .copied()
            .zip(args.items.iter().map(String::as_str));
        let texts: HashMap<_, _> = texts.collect();
        let left = take_impossible(found, &report, &mut choice, can_ask, &texts, screen)?;
        if choice.items.is_empty() || !can_ask && choice.ticked.is_empty() {
            return nothing(found, &report, &choice, &left, screen);
        }
        let left = left.into_iter();
        let left = left.map(|(item, why)| (report.items[item].finding.path.clone(), why));
        let left: Vec<_> = left.collect();
        let make: Make = &|found, report, is_first, _| {
            // After a round only the user ticks, and what was named ends with the first one.
            let again = (!is_first).then(|| Choice {
                ticked: HashSet::new(),
                ..report.choose(&[], true)
            });
            let choice = again.as_ref().unwrap_or(&choice);
            let mut rows = found.grouped(report, &choice.items);
            if choice.is_all && !rows.is_empty() {
                rows.extend(found.kept_by_apps(report));
            }
            let mut list = List::new(found, report, rows, &choice.ticked, is_folder);
            list.head = old_scan(engine, found);
            list.left.clone_from(&left);
            list.hints_duplicates = choice.is_all;
            list.is_plan = can_ask;
            list.stays = choice.is_all;
            list
        };
        if !can_ask {
            let mut list = make(found, &report, true, screen);
            if !is_asked {
                return list.clean_now(engine, screen);
            }
            if !screen.options.json {
                let lines = old_scan(engine, found).into_iter().chain([Vec::new()]);
                let lines = lines.chain(list.lines(screen));
                screen.print_all(lines.collect());
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        drop(report);
        match stay(found, rounds, true, make, engine, screen)? {
            Some(End::ScanAgain) => is_new = true,
            Some(End::Cleaned(is_whole)) => return Ok(is_whole),
            _ if rounds.is_empty() => {
                screen.print([dim("Nothing was moved.")]);
                return Ok(true);
            }
            left => {
                let report = found.report();
                let none_left = left.is_none().then(|| all_tidy(found, &report));
                return end(rounds, none_left, report.duplicates.bytes, screen);
            }
        }
    }
}

fn subject<'e>(
    engine: &'e Engine,
    screen: &mut Screen,
    items: &[String],
    is_new: bool,
) -> Result<Subject<'e>, Failure> {
    let everything = |found, named| Subject {
        found,
        named,
        is_folder: false,
    };
    let [text] = items else {
        let found = last_scan(engine, screen, None, is_new)?;
        let report = found.report();
        let named = items.iter().map(|text| report.find(text, &screen.home));
        let named = named.collect::<Result<_, _>>()?;
        return Ok(everything(found, named));
    };
    if let Some(folder) = engine.path_of(text)?.filter(|path| path.is_dir()) {
        let found = last_scan(engine, screen, Some(&folder), is_new)?;
        let report = found.report();
        let item = report.look_up(text, &screen.home)?;
        // Then this is about everything in it.
        let item = item.filter(|item| report.items[*item].group != Group::Unknown);
        return Ok(Subject {
            found,
            named: item.into_iter().collect(),
            is_folder: item.is_none(),
        });
    }
    if is_new {
        let found = scan_now(engine, screen, None)?;
        let item = found.report().find(text, &screen.home)?;
        return Ok(everything(found, vec![item]));
    }
    let (found, item) = find_one(engine, screen, text)?;
    Ok(everything(found, vec![item]))
}

/// Of what the user named with these `texts`, some can't go at all. Everything else is only in the list if it can.
fn take_impossible(
    found: &Found,
    report: &Report,
    choice: &mut Choice,
    can_ask: bool,
    texts: &HashMap<usize, &str>,
    screen: &Screen,
) -> Result<Vec<(usize, Reason)>, Failure> {
    if choice.is_all {
        return Ok(Vec::new());
    }
    let named: HashSet<_> = choice.items.iter().copied().collect();
    let plan = found.check(&named, can_ask)?;
    let reason = |item: usize| {
        if can_ask && report.items[item].group == Group::Unknown {
            // It opens, and what is in it can go.
            return None;
        }
        let path = &report.items[item].finding.path;
        let Some(planned) = plan.items.iter().find(|planned| planned.path == *path) else {
            return Some(Failure::new("It no longer exists.", "").into());
        };
        match reason(&planned.step)? {
            Reason::NeedsLook => {
                let text = quote(&screen.tidy(Path::new(texts[&item])));
                let text = format!("Needs a look first: purgd explain {text}");
                Some(Failure::new(text, "").into())
            }
            why => Some(why),
        }
    };
    let left = choice.items.iter();
    let left: Vec<_> = left
        .filter_map(|item| Some((*item, reason(*item)?)))
        .collect();
    choice
        .items
        .retain(|item| !left.iter().any(|(other, _)| other == item));
    Ok(left)
}

/// Above a list or a question, if the scan is so old that people should know.
pub fn old_scan(engine: &Engine, found: &Found) -> Vec<Line> {
    let line = came_from(engine, found).map(|text| vec![plain("   "), plain(text)]);
    line.map_or_else(Vec::new, |line| vec![Vec::new(), line])
}

pub fn came_from(engine: &Engine, found: &Found) -> Option<String> {
    let hours = ((engine.now)() - found.saved?) / (60 * 60);
    let hours = usize::try_from(hours).ok().filter(|hours| *hours > 0)?;
    Some(format!("From your scan {} ago.", count(hours, "hour")))
}

fn nothing(
    found: &Found,
    report: &Report,
    choice: &Choice,
    left: &[(usize, Reason)],
    screen: &mut Screen,
) -> Outcome {
    if screen.options.json {
        let left = left.iter();
        let left = left.map(|(item, why)| (report.items[*item].finding.path.clone(), why.clone()));
        screen.json(&as_json(0, &[], &left.collect::<Vec<(PathBuf, Reason)>>()));
        return Ok(choice.is_all);
    }
    if choice.is_all && report.review.items > 0 {
        screen.print([bold("Nothing was moved.")]);
        screen.advise_free(
            look_first,
            report.review.bytes,
            &command("clean", found, screen),
        );
        return Ok(true);
    }
    if choice.is_all {
        if !report.in_use().is_empty() && !screen.options.quiet {
            screen.print([green("✓  "), bold("Nothing to clean right now")]);
            screen.advise_with(next, &[plain("Run")], &command("scan", found, screen));
        } else if !screen.options.quiet {
            screen.print(all_tidy(found, report));
            if report.duplicates.items > 0 {
                duplicates::advise("You have", report.duplicates.bytes, screen);
            }
        }
        return Ok(true);
    }
    let mut parts = Vec::new();
    for (item, reason) in left.iter().take(FEW) {
        let finding = report.items[*item].finding;
        let title = format!("Not moved: {}", finding.entry.name);
        let next = match reason {
            Reason::InUse(programs) => {
                let names = programs.join(", ");
                let (verb, them) = match programs.len() {
                    1 => ("is", &*names),
                    _ => ("are", "them"),
                };
                format!("{names} {verb} using it. Close {them}, then run the same command again.")
            }
            _ => reason.to_string(),
        };
        let place = format!("   {}, {}", screen.tidy(&finding.path), size(finding.freed));
        parts.push(vec![
            vec![yellow("!  "), bold(title)],
            vec![dim(place)],
            vec![plain("   "), plain(next)],
        ]);
    }
    if left.len() > FEW {
        let (more, were) = match left.len() - FEW {
            1 => ("1 more item".to_owned(), "was"),
            more => (count(more, "more item"), "were"),
        };
        parts.push(vec![vec![dim(format!("{more} {were} not moved."))]]);
    }
    screen.print_all(parts.join(&Vec::new()));
    Ok(false)
}
