//! `purgd remove`: apps with what belongs to them, or what those left that are gone already.

use std::collections::HashSet;
use std::path::Path;

use clap::Args;
use purgd_core::engine::{
    App, Data, Engine, Failure, Found, Group, Leaving, Report, Row, Tool, quote,
};
use serde_json::json;

use crate::Outcome;
use crate::list::{End, List};
use crate::screen::{Line, Screen, bold, dim, green, plain, yellow};
use crate::text::{count, names, size};

#[derive(Args)]
pub struct RemoveArgs {
    /// Names as in your menu, or of packages. Without any, what apps left that are gone
    apps: Vec<String>,
    /// Remove them and their Safe items without asking
    #[arg(short, long)]
    yes: bool,
}

pub fn remove(engine: &Engine, screen: &mut Screen, args: &RemoveArgs) -> Outcome {
    if args.apps.is_empty() {
        return left_behind(engine, screen, args.yes);
    }
    let can_ask = !args.yes && screen.can_ask && !screen.options.json;
    loop {
        let text = "Looking for what belongs to it";
        let (found, is_clear) = screen.working(&engine.stop, text, || {
            let apps = engine.apps(&args.apps)?;
            let mut unclear = args
                .apps
                .iter()
                .zip(&apps)
                .filter(|(_, apps)| apps.len() > 1);
            let is_clear = match unclear.next() {
                Some((name, apps)) if !can_ask => return Err(which(name, apps)),
                unclear => unclear.is_none(),
            };
            Ok((engine.leaving(&apps.concat())?, is_clear))
        })?;
        let report = found.report();
        if args.yes {
            check_alone(&found)?;
        }
        let (items, title) = match &found.apps[..] {
            [only] => (only.items.clone(), "What belongs to it"),
            apps => (apps.iter().map(|app| app.whole).collect(), "App"),
        };
        // If a name means several, only the user can say which.
        let mut ticked = if is_clear {
            safe(&found, &report)
        } else {
            HashSet::new()
        };
        if !can_ask {
            // It stays while it runs, and so does all that belongs to it.
            let running = found
                .apps
                .iter()
                .filter(|leaver| leaver.app.why_not_now().is_some());
            for item in running.flat_map(|leaver| &leaver.items) {
                ticked.remove(item);
            }
        }
        let mut list = List::new(&found, &report, rows(&items), &ticked, false);
        list.head = vec![Vec::new(), head(&found, &report, is_clear, screen)];
        list.title = title;
        if args.yes {
            return list.clean_now(engine, screen);
        }
        if !can_ask {
            if !screen.options.json {
                let head = vec![
                    Vec::new(),
                    head(&found, &report, is_clear, screen),
                    Vec::new(),
                ];
                let others = found.apps.iter().map(|leaver| &leaver.app);
                let others = others.filter(|app| !app.others.is_empty() || app.data.is_some());
                let others: Vec<_> = others
                    .map(|app| vec![yellow("!  "), plain(about(app))])
                    .collect();
                let gap = vec![Vec::new()];
                let gap_before = if others.is_empty() {
                    Vec::new()
                } else {
                    gap.clone()
                };
                screen.print_all([head, list.lines(screen), gap_before, others, gap].concat());
            }
            let next = "Add --yes to remove apps and their Safe items without asking.";
            return Err(Failure::new("Nothing was removed.", next));
        }
        // A tool that deletes the data anyway leaves no choice.
        if is_clear && found.apps.iter().all(|leaver| leaver.app.data.is_none()) {
            list = list.for_all();
        }
        match list.open(is_clear, engine, screen)? {
            End::ScanAgain => {}
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left => {
                screen.print([dim("Nothing was removed.")]);
                return Ok(true);
            }
        }
    }
}

fn rows<'f>(items: &[usize]) -> Vec<Row<'f>> {
    items.iter().map(|item| Row::Item(*item)).collect()
}

/// What starts ticked: the apps, and what is Safe.
fn safe(found: &Found, report: &Report) -> HashSet<usize> {
    let items = found.apps.iter().flat_map(|app| app.items.iter().copied());
    let is_ticked = |item: &usize| matches!(report.items[*item].group, Group::App | Group::Safe);
    items.filter(is_ticked).collect()
}

fn which(name: &str, apps: &[App]) -> Failure {
    let ids: Vec<_> = apps.iter().map(App::id).collect();
    Failure::with_command(
        format!("{name} can mean {} apps: {}.", apps.len(), ids.join(", ")),
        "Use the exact name, such as this one.",
        format!("purgd remove {}", quote(&ids[0])),
    )
}

/// About the row of an app.
pub fn about(app: &Leaving) -> String {
    let data = app
        .data
        .map(|data| format!(", its data goes too{}", how_much(data)));
    app.about() + &data.unwrap_or_default()
}

/// ", at least 6 MB", or nothing if purgd sees none.
fn how_much(data: Data) -> String {
    match (data.bytes, data.has_unseen) {
        (0, _) => String::new(),
        (bytes, true) => format!(", at least {}", size(bytes)),
        (bytes, false) => format!(", {}", size(bytes)),
    }
}

/// What the question says if the tool deletes the data too. `whose` is "Its" or a name.
pub fn about_data(app: &Leaving, whose: &str) -> Option<String> {
    let much = how_much(app.data?);
    Some(format!(
        "{whose} data goes too{much}, for everyone on this computer, and can't be restored.\n"
    ))
}

/// Without a question, nothing may go that the user didn't name, and nothing that runs.
fn check_alone(found: &Found) -> Result<(), Failure> {
    for leaver in &found.apps {
        let (app, others) = (&leaver.app.app, &leaver.app.others);
        let named: HashSet<_> = found
            .apps
            .iter()
            .map(|other| &other.app.app.package)
            .collect();
        let others: Vec<_> = others
            .iter()
            .filter(|other| !named.contains(other))
            .cloned()
            .collect();
        if !others.is_empty() {
            return Err(Failure::with_command(
                format!(
                    "Nothing was removed: {} would go too.",
                    names(&others, 5, " and ")
                ),
                format!(
                    "To see all that goes with {}, run it without --yes.",
                    app.name
                ),
                format!("purgd remove {}", quote(&app.id())),
            ));
        }
        let lost = match leaver.app.data {
            Some(data) if data.bytes > 0 || data.has_unseen => {
                Some(format!("its data would go too{}", how_much(data)))
            }
            _ if leaver.app.has_other_people => {
                Some("other people on this computer could lose their data of it".to_owned())
            }
            _ => None,
        };
        if let Some(lost) = lost {
            return Err(Failure::with_command(
                format!("{} stays: {lost}.", app.name),
                "To answer that yourself, run it without --yes.",
                format!("purgd remove {}", quote(&app.id())),
            ));
        }
        if let Some(why) = leaver.app.why_not_now() {
            let Failure { error, next, .. } = why.into();
            return Err(Failure::new(format!("{} stays. {error}", app.name), next));
        }
    }
    Ok(())
}

fn head(found: &Found, report: &Report, is_clear: bool, screen: &Screen) -> Line {
    let sizes = found
        .apps
        .iter()
        .map(|app| report.items[app.whole].finding.freed);
    let bytes = size(sizes.sum());
    match &found.apps[..] {
        [only] => {
            let App { name, tool, .. } = &only.app.app;
            let text = match tool {
                Tool::AppImage => "  An AppImage.".to_owned(),
                Tool::Folder | Tool::SystemFolder => {
                    let place = screen.tidy(Path::new(&only.app.app.package));
                    format!("  Installed without a package tool in {place}.")
                }
                _ => format!("  Installed with {}.", tool.name()),
            };
            vec![
                plain("   "),
                bold(name),
                plain(format!("  {bytes}")),
                dim(text),
            ]
        }
        apps => {
            let text = format!("{}, {bytes}", count(apps.len(), "app"));
            let more = if is_clear {
                ""
            } else {
                "  Tick the one that you mean."
            };
            vec![plain("   "), bold(text), dim(more)]
        }
    }
}

/// Without a name.
fn left_behind(engine: &Engine, screen: &mut Screen, is_yes: bool) -> Outcome {
    if is_yes {
        let error = "Nothing was removed: --yes needs the name of an app.";
        return Err(Failure::new(error, ""));
    }
    loop {
        let text = "Looking for what apps left";
        let found = screen.working(&engine.stop, text, || engine.gone())?;
        let report = found.report();
        if screen.options.json {
            let apps = found.apps.iter().map(|app| {
                let items = app.items.iter().map(|item| &report.items[*item]);
                json!({ "app": app.app.app, "items": items.collect::<Vec<_>>() })
            });
            screen.json(&json!(apps.collect::<Vec<_>>()));
            return Ok(true);
        }
        let items: Vec<_> = found.apps.iter().map(|app| app.whole).collect();
        let sizes = items.iter().map(|item| report.items[*item].finding.freed);
        let bytes = size(sizes.sum());
        let text = match &found.apps[..] {
            [] => "Found nothing from removed apps".to_owned(),
            [only] => format!("{} is gone, but left {bytes}", only.app.app.name),
            many => format!("{} removed apps left {bytes}", many.len()),
        };
        let head = vec![Vec::new(), vec![green("✓  "), plain(text)]];
        if found.apps.is_empty() {
            screen.print_all(head[1..].to_vec());
            return Ok(true);
        }
        let mut list = List::new(&found, &report, rows(&items), &HashSet::new(), false);
        list.head.clone_from(&head);
        list.title = "App";
        list.last_title = "";
        if !screen.can_ask {
            screen.print_all([head, vec![Vec::new()], list.lines(screen)].concat());
            return Ok(true);
        }
        match list.open(false, engine, screen)? {
            End::ScanAgain => {}
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left => {
                screen.print_all(head);
                return Ok(true);
            }
        }
    }
}
