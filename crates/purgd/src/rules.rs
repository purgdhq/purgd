use std::ops::Range;

use purgd_core::catalog::RulesError;
use purgd_core::engine::{Engine, Failure, Rule, Sum};
use serde_json::json;

use crate::Outcome;
use crate::scan::look;
use crate::screen::{
    Line, NAME, Screen, alarm, bold, count, dim, green, label, next, plain, red, size,
};

const ABOUT: &str = "\
What rules can and can't do
Can    Protect any folder in your home. A protect rule always wins.
Can    Offer more of your own files for cleaning, by age or size.
Can't  Reach outside your home, or open private folders like ~/.ssh.
Can't  Run commands.";

const EXAMPLE: &str = "\
An example for that file
[[entry]]
path = \"~/dev/my-app\"
protect = true";

pub fn rules(engine: &Engine, screen: &mut Screen, is_check: bool) -> Outcome {
    let path = engine.home.config().join("purgd/rules.toml");
    let shown = screen.tidy(&path);
    if let Some(error) = engine.rules_error() {
        let title = "Your rules file has a mistake, so nothing can be cleaned.";
        return mistake(screen, error, title, "purgd rules check");
    }
    if is_check {
        match screen.options.json {
            true => screen.json(&json!({ "error": null })),
            false => screen.done(format!("No mistakes in {shown}")),
        }
        return Ok(true);
    }
    // Only what a rule covers needs a scan.
    let rules = match engine.has_rules() {
        true => look(engine, screen)?.0.rules(),
        false => Vec::new(),
    };
    if screen.options.json {
        screen.json(&json!(rules));
        return Ok(true);
    }
    let state = if path.exists() {
        green("✓  no mistakes")
    } else {
        dim("not there yet")
    };
    let head = vec![label("Your rules"), dim(format!("  {shown}  ")), state];
    let list = match rules.is_empty() {
        true => vec![vec![plain("  You have no rules.")]],
        false => rules.iter().map(|rule| row(rule, screen)).collect(),
    };
    let about = ABOUT.lines().map(|line| match line.split_once("  ") {
        Some(("Can", text)) => vec![green("  Can    "), plain(text.trim_start())],
        Some((word, text)) => vec![dim(format!("  {word}  ")), plain(text)],
        None => vec![dim(line)],
    });
    let mut parts = vec![vec![head], list, about.collect()];
    let mut title = "Want to change them?";
    if rules.is_empty() {
        let example = EXAMPLE.lines().enumerate().map(|(i, line)| match i {
            0 => vec![dim(line)],
            _ => vec![plain(format!("  {line}"))],
        });
        parts.insert(2, example.collect());
        title = "Want to add one?";
    }
    screen.show(&parts);
    let text = "Look for mistakes after you edit the file.";
    screen.advise(next(title), "purgd rules check", text);
    Ok(true)
}

fn row(rule: &Rule, screen: &Screen) -> Line {
    let age = |days: u32| format!("older than {}", count(days as usize, "day"));
    let limits = [
        rule.older_than_days.map(age),
        rule.larger_than
            .map(|limit| format!("larger than {}", size(limit.0))),
    ];
    let limits: Vec<_> = limits.into_iter().flatten().collect();
    let when = match rule.what {
        "protect" | "keep" => "never cleaned".to_owned(),
        _ if limits.is_empty() => "always".to_owned(),
        _ => format!("when {}", limits.join(" and ")),
    };
    let (what, covers) = match rule.what {
        "protect" => (green("protect"), "covers "),
        what => (plain(what), ""),
    };
    let Sum { bytes, items } = rule.sum;
    let covers = match items {
        0 => "nothing now".to_owned(),
        _ => format!("{covers}{}, {}", count(items, "item"), size(bytes)),
    };
    let path = plain(screen.tidy(rule.path.as_ref())).tab(NAME);
    vec![
        plain("  "),
        what.left(10),
        path,
        dim(format!("{when}, {covers}")),
    ]
}

pub fn mistake(screen: &mut Screen, error: &RulesError, title: &str, command: &str) -> Outcome {
    let next = format!("Fix that line, or move the file away, then run {command} again.");
    if screen.options.json {
        return Err(Failure::new(error.to_string(), next));
    }
    let line = error
        .line
        .map_or(String::new(), |line| format!(", line {line}"));
    let place = format!("   {}{line}", screen.tidy(&error.path));
    let mut lines = vec![vec![red("✕  "), bold(title)], vec![dim(place)]];
    if let Some(number) = error.line.filter(|_| !error.text.is_empty()) {
        let part = |range| error.text.get(range).unwrap_or_default();
        let Range { start, end } = error.wrong;
        let wrong = [plain(part(0..start)), red(part(start..end))];
        let rest = plain(part(end..error.text.len()));
        let number = vec![dim(number.to_string()).right(6), plain("  ")];
        lines.push([number, wrong.into(), vec![rest]].concat());
    }
    lines.push(vec![plain(" ".repeat(8)), dim(&error.message)]);
    screen.print_all(lines);
    let title = alarm("Fix that line, or move the file away.");
    screen.advise(title, command, "Run this again after that.");
    Ok(false)
}
