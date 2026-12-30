use std::collections::HashSet;
use std::path::PathBuf;

use clap::Args;
use purgd_core::engine::{Choice, Engine, Failure, Found, Group, Reason, Report, quote};

use crate::Outcome;
use crate::list::{End, List, as_json, reason};
use crate::scan::{One, all_tidy, command, find_one, in_use_note, last_scan, scan_now};
use crate::screen::{FEW, Line, Screen, Span, bold, dim, green, look_first, plain, yellow};
use crate::text::{count, since, size};

/// From then on, a scan is so old that people should know.
const OLD: i64 = 60 * 60;

/// Names all of them at once.
pub const DUPLICATES: &str = "duplicates";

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
    /// If not, only the place of one item was checked.
    is_scanned: bool,
}

pub fn clean(engine: &Engine, screen: &mut Screen, args: &CleanArgs) -> Outcome {
    let is_asked = !args.yes;
    let is_duplicates = args.items == [DUPLICATES];
    if is_duplicates && !is_asked {
        let error = "Nothing was moved: only you can say which duplicates go.";
        let next = "Run it without --yes to choose.";
        return Err(Failure::new(error, next));
    }
    let mut is_new = args.scan;
    loop {
        let subject = subject(engine, screen, &args.items, is_new)?;
        let Subject { found, named, .. } = &subject;
        let report = found.report();
        // No name means everything.
        if is_duplicates && named.is_empty() {
            match screen.options.json {
                true => screen.json(&as_json(0, &[], &[])),
                false => screen.print(no_duplicates()),
            }
            return Ok(true);
        }
        let mut choice = report.choose(named, is_asked);
        let can_ask = is_asked && screen.can_ask && !screen.options.json;
        let left = take_impossible(found, &report, &mut choice, can_ask, screen);
        if choice.items.is_empty() || !can_ask && choice.ticked.is_empty() {
            return nothing(found, &report, &choice, &left, screen);
        }
        let note = in_use_note(found, &report, screen).filter(|_| choice.is_all);
        let (items, ticked) = (&choice.items, &choice.ticked);
        let left = left.into_iter();
        let left = left.map(|(item, why)| (report.items[item].finding.path.clone(), why));
        let mut list = List::new(found, &report, items, ticked, subject.is_folder)
            .below(head(engine, &subject))
            .with(note.clone(), left.collect());
        if !is_asked {
            return list.clean_now(engine, screen);
        }
        if !can_ask {
            if !screen.options.json {
                let note = note.into_iter().flat_map(|note| [Vec::new(), note]);
                let lines = head(engine, &subject).into_iter().chain([Vec::new()]);
                let lines = lines.chain(list.lines(screen)).chain(note);
                screen.print_all(lines.collect());
            }
            let next = "Add --yes to clean Safe items without asking.";
            return Err(Failure::new("Nothing was moved.", next));
        }
        list = list.for_plan();
        if choice.is_all {
            list = list.with_rest();
        }
        match list.open(list.is_ticked(), engine, screen)? {
            End::ScanAgain => is_new = true,
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left => {
                screen.print([dim("Nothing was moved.")]);
                return Ok(true);
            }
        }
    }
}

pub fn no_duplicates() -> Line {
    vec![green("✓  "), bold("No duplicates found.")]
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
        is_scanned: true,
    };
    let [text] = items else {
        let mut found = last_scan(engine, screen, None, is_new)?;
        let find = |found: &Found, screen: &Screen| -> Result<Vec<usize>, Failure> {
            let report = found.report();
            let items = items.iter();
            items.map(|text| report.find(text, &screen.home)).collect()
        };
        let named = match find(&found, screen) {
            Err(_) if found.saved.is_some() => {
                // It can be new since then.
                found = scan_now(engine, screen, None)?;
                find(&found, screen)?
            }
            named => named?,
        };
        return Ok(everything(found, named));
    };
    if text == DUPLICATES {
        let found = last_scan(engine, screen, None, is_new)?;
        let named = found.report().duplicates();
        return Ok(everything(found, named));
    }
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
            is_scanned: true,
        });
    }
    if is_new {
        let found = scan_now(engine, screen, None)?;
        let item = found.report().find(text, &screen.home)?;
        return Ok(everything(found, vec![item]));
    }
    let One {
        found,
        item,
        is_scanned,
    } = find_one(engine, screen, text)?;
    Ok(Subject {
        is_scanned,
        ..everything(found, vec![item])
    })
}

/// Of what the user named, some can't go at all. Everything else is only in the list if it can.
fn take_impossible(
    found: &Found,
    report: &Report,
    choice: &mut Choice,
    can_ask: bool,
    screen: &Screen,
) -> Vec<(usize, Reason)> {
    if choice.is_all {
        return Vec::new();
    }
    let named: HashSet<_> = choice.items.iter().copied().collect();
    let plan = found.plan(&named, can_ask);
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
                let short = quote(&report.short(item, &screen.home));
                let text = format!("Needs a look first: purgd explain {short}");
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
    left
}

fn head(engine: &Engine, subject: &Subject) -> Vec<Line> {
    let line = came_from(engine, &subject.found, subject.is_scanned, plain);
    vec![Vec::new(), line]
}

/// How old the scan is that the places are from. They were all checked again since then. Without a
/// scan their places were known. In line with a list below it.
pub fn came_from(
    engine: &Engine,
    found: &Found,
    is_scanned: bool,
    shade: fn(String) -> Span,
) -> Line {
    if !is_scanned {
        return vec![plain("   "), shade("Looked at just now.".to_owned())];
    }
    let age = found.saved.map_or(0, |time| (engine.now)() - time);
    let sign = if age >= OLD {
        yellow("!  ")
    } else {
        plain("   ")
    };
    vec![sign, shade(format!("From your scan {}.", since(age)))]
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
    if choice.is_all && !report.in_group(Group::Review).is_empty() {
        screen.print([bold("Nothing was moved.")]);
        screen.advise_free(look_first, report.review.bytes, &command(found, screen));
        return Ok(true);
    }
    if choice.is_all {
        if !screen.options.quiet {
            let note = in_use_note(found, report, screen);
            let lines = [Some(all_tidy(found, report)), note];
            screen.print_all(lines.into_iter().flatten().collect());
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
