//! `purgd rules`: the user's own rules, and their mistakes.

use purgd_core::catalog::RulesError;
use purgd_core::engine::{Engine, Failure, Rule};
use serde_json::json;

use crate::Outcome;
use crate::scan::look;
use crate::screen::{Line, Screen, bold, count, dim, green, label, plain, red, size};

const ABOUT: &str = "\
What rules can and can't do
✓  Protect any folder in your home. A protect rule always wins.
✓  Offer more of your own files for cleaning, by age or size.
✕  Reach outside your home, or open private folders like ~/.ssh.
✕  Run commands.";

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
    let rules = look(engine, screen, false)?.rules();
    if screen.options.json {
        screen.json(&json!(rules));
        return Ok(true);
    }
    let state = if path.exists() {
        green("✓ no mistakes")
    } else {
        dim("not there yet")
    };
    let head = vec![label("Your rules"), dim(format!("  {shown} · ")), state];
    let list = match rules.is_empty() {
        true => vec![vec![plain("You have no rules.")]],
        false => rules.iter().map(|rule| row(rule, screen)).collect(),
    };
    let about = ABOUT.lines().map(|line| match line.split_once("  ") {
        Some(("✓", text)) => vec![green("✓  "), plain(text)],
        Some((sign, text)) => vec![dim(sign), plain(format!("  {text}"))],
        None => vec![dim(line)],
    });
    screen.show(&[vec![head], list, about.collect()]);
    screen.print([]);
    let line = vec![
        plain("Edit "),
        green(shown),
        plain(", then "),
        green("purgd rules check"),
    ];
    let lines = screen.beside(line, 0, dim("  look for mistakes"));
    lines.into_iter().for_each(|line| screen.print(line));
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
    let covers = format!(
        "{}, {}",
        count(rule.sum.items, "item"),
        size(rule.sum.bytes)
    );
    let covers = match rule.sum.items {
        0 => "nothing now".to_owned(),
        _ if rule.what == "protect" => format!("covers {covers}"),
        _ => covers,
    };
    let what = if rule.what == "protect" {
        green(rule.what)
    } else {
        plain(rule.what)
    };
    let path = plain(screen.tidy(rule.path.as_ref())).left(34);
    vec![what.left(11), path, dim(format!("  {when} · {covers}"))]
}

/// Shows the line with the mistake.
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
        let part = |range| plain(error.text.get(range).unwrap_or_default());
        let wrong = red(part(error.wrong.clone()).1);
        let (start, end) = (
            part(0..error.wrong.start),
            part(error.wrong.end..error.text.len()),
        );
        lines.push(vec![
            dim(number.to_string()).right(6),
            plain("  "),
            start,
            wrong,
            end,
        ]);
    }
    lines.push(vec![plain(" ".repeat(8)), dim(&error.message)]);
    lines.push(vec![plain("   "), plain(next)]);
    screen.show(&[lines]);
    Ok(false)
}
