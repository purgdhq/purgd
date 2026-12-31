use std::path::Path;

use purgd_core::assess::Finding;
use purgd_core::engine::{Details, Group, Reason};

use crate::scan::SMALL;
use crate::screen::{FEW, Line, Screen, Span, bold, dim, green, label, plain, yellow};
use crate::text::{ago, git_projects, names, size};

/// All about one item, or about something in it, in `purgd explain` and in a list.
pub fn card(
    name: &str,
    group: Group,
    finding: &Finding,
    details: &Details,
    is_in_list: bool,
    screen: &Screen,
) -> Vec<Vec<Line>> {
    let state = match group {
        Group::Safe => green("●  Safe"),
        Group::Review => yellow("●  Needs a look"),
        Group::App => plain("●  App"),
        Group::Unknown if details.in_parts => plain("●  Goes in parts"),
        Group::Unknown => plain("●  Unknown"),
        Group::Immovable => yellow("●  Can't be moved"),
        Group::Kept => dim("●  Kept"),
        Group::System => dim("●  System"),
    };
    let head = head(name, state, finding.freed, screen);
    let inside = match matches!(group, Group::Review | Group::Unknown | Group::Immovable)
        || finding.system().is_some()
        || screen.options.verbose
    {
        true => inside(details, screen),
        false => Vec::new(),
    };
    let about = about(group, finding, details, is_in_list, screen);
    vec![vec![head], about, shared(finding, details, screen), inside]
}

fn about(
    group: Group,
    finding: &Finding,
    details: &Details,
    is_in_list: bool,
    screen: &Screen,
) -> Vec<Line> {
    let entry = &finding.entry;
    let mut about = Vec::new();
    // A user's rule doesn't have to say what it is.
    let what = match &finding.may_be_duplicate_of {
        Some(other) => same_as(other, &finding.path, screen),
        None if entry.what.is_empty() => String::new(),
        None => sentence(&entry.what),
    };
    if !what.is_empty() {
        about.push(fact("What it is", what));
    }
    if let Some(why) = &details.why_not {
        let name = if details.in_parts {
            "Why in parts"
        } else {
            "Why not"
        };
        about.push(fact(name, sentence(why)));
    } else if group == Group::Review || finding.system().is_some() {
        let why = finding.reason.as_deref().or(entry.condition.as_deref());
        let why = why.unwrap_or("Only you know whether you still need it.");
        about.push(fact("Why not safe", sentence(why)));
    }
    if !entry.if_removed.is_empty() {
        let name = if details.in_parts {
            "If they go"
        } else {
            "If it goes"
        };
        about.push(fact(name, sentence(&entry.if_removed)));
    }
    if let Some(text) = git_projects(&finding.git_projects, "it") {
        about.push(fact("", text));
    }
    if finding.system().is_some() && details.why_not.is_none() {
        about.push(more("It goes for good, and not to the Trash.".to_owned()));
    }
    // A row around others has none.
    if finding.path != Path::new("") {
        about.push(fact("Path", screen.tidy(&finding.path)));
    }
    if finding.newest > 0 {
        about.push(fact("Last changed", ago(finding.newest)));
    }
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
    if let Some(why) = &details.in_use {
        let text = match why {
            Reason::InUse(programs) if is_in_list => {
                let them = if programs.len() == 1 { "it" } else { "them" };
                format!(
                    "In use by {}. Close {them}, then press r.",
                    programs.join(", ")
                )
            }
            _ => why.to_string(),
        };
        about.push(vec![
            dim("Right now").left(FACT),
            yellow(format!("!  {text}")),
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

/// A card is only there once every byte was compared.
fn same_as(other: &Path, path: &Path, screen: &Screen) -> String {
    let same = format!("The same file as {}.", screen.tidy(other));
    match other.parent() == path.parent() {
        true => same + " Only the name is different.",
        false => same,
    }
}

fn shared(finding: &Finding, details: &Details, screen: &Screen) -> Vec<Line> {
    if finding.shared == 0 {
        return Vec::new();
    }
    let others = details.shared_with.iter();
    let others: Vec<_> = others.map(|other| screen.tidy(other.as_ref())).collect();
    let others = names(&others, FEW);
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
    let width = screen.inner().saturating_sub(29);
    let row = |size: Span, name: Span, changed: &str| {
        let name = name.tab(width);
        vec![size.right(9), plain("   "), name, dim(changed)]
    };
    let mut lines = vec![row(dim("Size"), dim("Inside"), "Last changed")];
    // Largest first, so what is left out is at the end.
    let all = screen.options.verbose;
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
        let more = dim(format!("   {} more", left.len()));
        lines.push(vec![dim(bytes).right(9), more]);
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
pub fn sentence(text: &str) -> String {
    match text.ends_with(['.', '!', '?']) {
        true => text.to_owned(),
        false => format!("{text}."),
    }
}
