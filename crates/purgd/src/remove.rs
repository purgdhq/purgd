//! `purgd remove`: apps with what belongs to them, or what those left that are gone already.

use std::collections::HashSet;

use clap::Args;
use purgd_core::engine::{App, Engine, Failure, Found, Group, Report, quote};
use serde_json::json;

use crate::Outcome;
use crate::list::{End, List};
use crate::rules::mistake;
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
    if let Some(error) = engine.rules_error() {
        let title = "Nothing was removed: your rules file has a mistake.";
        return mistake(screen, error, title);
    }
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
        let ticked = if is_clear {
            safe(&found, &report)
        } else {
            HashSet::new()
        };
        let mut list = List::new(&found, &report, &items, &ticked, false)
            .below(vec![Vec::new(), head(&found, &report, is_clear)])
            .titled(title);
        if args.yes {
            return list.clean_now(engine, screen);
        }
        if !can_ask {
            if !screen.options.json {
                let head = vec![Vec::new(), head(&found, &report, is_clear), Vec::new()];
                let others = found.apps.iter().map(|leaver| &leaver.app);
                let others = others.filter(|app| !app.others.is_empty());
                let others: Vec<_> = others
                    .map(|app| vec![yellow("!  "), plain(app.about())])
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
        match list.open(false, engine, screen)? {
            End::ScanAgain => {}
            End::Cleaned(is_whole) => return Ok(is_whole),
            End::Left => {
                screen.print([dim("Nothing was removed.")]);
                return Ok(true);
            }
        }
    }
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
        if let Some(why) = leaver.app.why_not_now() {
            let Failure { error, next, .. } = why.into();
            return Err(Failure::new(format!("{} stays. {error}", app.name), next));
        }
    }
    Ok(())
}

fn head(found: &Found, report: &Report, is_clear: bool) -> Line {
    let sizes = found
        .apps
        .iter()
        .map(|app| report.items[app.whole].finding.freed);
    let bytes = size(sizes.sum());
    match &found.apps[..] {
        [only] => {
            let App { name, tool, .. } = &only.app.app;
            let text = format!("  Installed with {}.", tool.name());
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
        let text = match found.apps.len() {
            0 => "No app that is gone left anything that purgd knows of.".to_owned(),
            1 => "Found 1 app that is gone, but left something".to_owned(),
            many => format!("Found {many} apps that are gone, but left something"),
        };
        let head = vec![Vec::new(), vec![green("✓  "), plain(text)]];
        if found.apps.is_empty() {
            screen.print_all(head[1..].to_vec());
            return Ok(true);
        }
        let items: Vec<_> = found.apps.iter().map(|app| app.whole).collect();
        let mut list = List::new(&found, &report, &items, &HashSet::new(), false)
            .below(head.clone())
            .titled("App");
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
