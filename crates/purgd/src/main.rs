//! Thin on purpose: everything that matters happens in `purgd_core::engine`.

mod card;
mod clean;
mod duplicates;
mod explain;
mod history;
#[cfg(test)]
mod install_tests;
mod keys;
mod list;
mod moves;
mod outline;
#[cfg(test)]
mod pty_tests;
mod remove;
mod rounds;
mod rules;
mod scan;
mod screen;
#[cfg(test)]
mod tests;
mod text;
mod trash;
mod update;

use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use purgd_core::engine::{Engine, Failure};
use purgd_core::platform::{Home, current_mounts};
use serde_json::json;

use screen::{Line, Screen, alarm, bold, complain, dim, green, label, plain, red};
use text::is_code;

/// Whether it worked. If not, the user was told already.
type Outcome = Result<bool, Failure>;

#[derive(Parser)]
#[command(version, about, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    options: Options,
}

#[derive(Args, Default)]
struct Options {
    /// More detail
    #[arg(short, long, global = true, conflicts_with = "quiet")]
    verbose: bool,
    /// Only the result
    #[arg(short, long, global = true)]
    quiet: bool,
    /// For scripts; exact bytes
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// What takes space, and what of it can go
    Scan {
        /// Only this folder. Without one, everything
        folder: Option<String>,
    },
    /// What an item is, and what happens if it goes
    Explain {
        /// Its name or path from `purgd scan`
        item: Option<String>,
    },
    /// Plan, confirm, move to the Trash
    Clean(clean::CleanArgs),
    /// An app and what belongs to it
    Remove(remove::RemoveArgs),
    /// See, restore or delete what is in the Trash
    Trash {
        #[command(subcommand)]
        command: Option<trash::TrashCommand>,
    },
    /// What was cleaned, and when
    History,
    /// Your own rules: protect folders, set ages
    Rules {
        #[command(subcommand)]
        command: Option<RulesCommand>,
    },
    /// Get the newest purgd, after a question
    Update,
    /// What purgd starts by itself with every other command
    #[command(hide = true)]
    LookForUpdate,
}

#[derive(Subcommand)]
enum RulesCommand {
    /// Look for mistakes
    Check,
}

fn main() -> ExitCode {
    let mut screen = Screen::stdout();
    let words: Vec<_> = env::args_os().skip(1).collect();
    if matches!(&words[..], [word] if word == "-h" || word == "--help" || word == "help") {
        help(&mut screen);
        return ExitCode::SUCCESS;
    }
    screen.options.json = words.iter().any(|word| word == "--json");
    let result = match Cli::try_parse() {
        Err(error) if screen.options.json && error.use_stderr() => {
            let text = error.to_string();
            // What is wrong can take more lines, up to an empty one.
            let lines = text.lines().map(str::trim);
            let text: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            let text = text.join(" ");
            let text = text.trim_start_matches("error: ");
            Err(Failure::with_command(
                text,
                "See how it works.",
                "purgd --help",
            ))
        }
        Err(error) => return explain_words(&error, &words),
        Ok(cli) => run(cli, &mut screen),
    };
    ExitCode::from(finish(result, &mut screen))
}

/// Help, or what is wrong with the words. These can have codes in them, like file names, and clap
/// only takes them out if this isn't a terminal.
fn explain_words(error: &clap::Error, words: &[OsString]) -> ExitCode {
    let has_codes = |word: &OsString| word.to_string_lossy().contains(is_code);
    match words.iter().any(has_codes) {
        true => error
            .to_string()
            .lines()
            .for_each(|line| complain("", line)),
        false => drop(error.print()),
    }
    ExitCode::from(error.exit_code() as u8)
}

/// Ctrl+C has the code that shells give it, so that `purgd clean && …` ends there.
fn finish(result: Outcome, screen: &mut Screen) -> u8 {
    let is_done = result.unwrap_or_else(|failure| {
        fail(&failure, screen);
        false
    });
    match screen.is_stopped {
        true => 130,
        // What was written is not complete, for example because the disk is full.
        false => u8::from(!is_done || screen.is_broken),
    }
}

fn run(cli: Cli, screen: &mut Screen) -> Outcome {
    let Some(command) = &cli.command else {
        help(screen);
        return Ok(true);
    };
    let home = Home::current()
        .ok_or_else(|| Failure::new("Can't find your home folder.", "Set HOME and try again."))?;
    screen.options = cli.options;
    let engine = Engine::new(home, current_mounts()?)?;
    let is_about_update = matches!(command, Command::Update | Command::LookForUpdate);
    if is_about_update || !update::may_look(screen, |name| env::var_os(name)) {
        return obey(command, &engine, screen);
    }
    // Most often the answer is there once the command is done.
    engine.look_aside("look-for-update");
    let result = obey(command, &engine, screen);
    // What went wrong is more urgent.
    let is_calm = result.is_ok() && !screen.is_stopped;
    if let Some(version) = engine.news().filter(|_| is_calm) {
        update::tell(version, screen);
    }
    result
}

fn obey(command: &Command, engine: &Engine, screen: &mut Screen) -> Outcome {
    screen.home.clone_from(&engine.home.path);
    let done = match command {
        Command::Scan { .. } | Command::Explain { .. } => Some("looked at"),
        Command::Clean(_) => Some("cleaned"),
        Command::Remove(_) => Some("removed"),
        _ => None,
    };
    // Without the user's rules, what they protect would look like something that can go.
    if let (Some(done), Some(error)) = (done, engine.rules_error()) {
        let title = format!("Nothing was {done}: your rules file has a mistake.");
        return rules::mistake(screen, error, &title);
    }
    match command {
        Command::Scan { folder } => scan::scan(engine, screen, folder.as_deref()),
        Command::Explain { item } => explain::explain(engine, screen, item.as_deref()),
        Command::Clean(args) => clean::clean(engine, screen, args),
        Command::Remove(args) => remove::remove(engine, screen, args),
        Command::Trash { command } => trash::trash(engine, screen, command.as_ref()),
        Command::History => history::history(engine, screen),
        Command::Rules { command } => rules::rules(engine, screen, command.is_some()),
        Command::Update => update::update(engine, screen),
        // Nobody sees it. The command that started it or the next one tells what it found.
        Command::LookForUpdate => Ok(engine.look_for_update().is_ok()),
    }
}

fn fail(failure: &Failure, screen: &mut Screen) {
    if screen.options.json {
        return screen.json(&json!(failure));
    }
    if !screen.is_fancy {
        screen.remove_picture();
        complain("", &failure.error);
        if !failure.next.is_empty() {
            let command = Some(&failure.command).filter(|command| !command.is_empty());
            let command = command.map_or(String::new(), |command| format!("  {command}"));
            complain("", &(failure.next.clone() + &command));
        }
        return;
    }
    screen.print([red("✕  "), bold(&failure.error)]);
    if !failure.command.is_empty() {
        screen.advise_fix(&failure.next, &failure.command);
    } else if !failure.next.is_empty() {
        screen.print([]);
        screen.print([alarm("┃ "), plain(&failure.next)]);
    }
}

const HELP: &str = "\
First time here

  1  purgd scan                see what takes space; changes nothing
  2  purgd explain <item>      what it is, and what happens if it goes
  3  purgd clean               shows the plan, then asks before moving anything

Commands
  scan [folder]                what takes space, and what of it can go
  explain <item>               what it is, and what happens if it goes
  clean [item…]                choose, confirm, move to the Trash
  clean -y, --yes              move all Safe items without asking
  clean -s, --scan             scan first, instead of using your last scan
  remove <app…>                remove apps with what belongs to them
  remove                       what apps left that are gone already
  trash                        see, restore or delete what purgd moved
  history                      what was cleaned, and when
  rules                        your own rules: protect folders, set ages
  update                       get the newest purgd, after a question

Options
  -v, -q                       more detail, or only the result
  --json                       for scripts; exact bytes

Nothing is deleted without asking. Local first: your files stay on your computer.
With each command purgd asks GitHub for its newest version. PURGD_NO_UPDATE_CHECK=1 turns that off.";

fn help(screen: &mut Screen) {
    let about =
        "Finds what takes space, explains each item, and moves only what you choose to the Trash.";
    let version = env!("CARGO_PKG_VERSION");
    let title = format!(" {version}. Clean system. No surprises.");
    let mut parts = vec![vec![vec![bold("purgd"), dim(title)], vec![dim(about)]]];
    parts.extend(HELP.split("\n\n").enumerate().map(|(i, part)| {
        let name = if i == 1 { green } else { plain };
        let lines = part.lines().map(|line| match line.split_once("   ") {
            Some((command, text)) => vec![name(command).left(31), dim(text.trim_start())],
            None if i == 0 => vec![label(line)],
            None => vec![dim(line)],
        });
        lines.collect::<Vec<Line>>()
    }));
    screen.show(&parts);
}
