//! Thin on purpose: everything that matters happens in `purgd_core::engine`.

mod clean;
mod explain;
mod hidden;
mod history;
#[cfg(test)]
mod install_tests;
mod keys;
mod moves;
#[cfg(test)]
mod pty_tests;
mod rules;
mod scan;
mod screen;
mod steps;
#[cfg(test)]
mod tests;
mod text;
mod trash;

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use purgd_core::engine::{Engine, Failure, quote};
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
    /// What takes space, grouped by how safe it is
    Scan {
        /// List every item
        #[arg(long)]
        all: bool,
        #[arg(hide = true)]
        path: Option<PathBuf>,
    },
    /// Details for one item
    Explain {
        /// Its name or path from `purgd scan --all`, or `hidden` for hidden space
        item: String,
    },
    /// Plan, confirm, move to the Trash
    Clean(clean::CleanArgs),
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
    obey(command, &Engine::new(home, current_mounts()?)?, screen)
}

fn obey(command: &Command, engine: &Engine, screen: &mut Screen) -> Outcome {
    screen.home.clone_from(&engine.home.path);
    match command {
        Command::Scan { all, path } => match path {
            Some(path) => Err(engine.not_scanned(path).unwrap_or_else(|| {
                let next = "See what is known about it.";
                let command = format!("purgd explain {}", quote(&path.to_string_lossy()));
                Failure::with_command(
                    "purgd always scans everything, not one folder.",
                    next,
                    command,
                )
            })),
            None => scan::scan(engine, screen, *all),
        },
        // A folder with this name is `./hidden`.
        Command::Explain { item } if item == "hidden" => hidden::explain(engine, screen),
        Command::Explain { item } => explain::explain(engine, screen, item),
        Command::Clean(args) => clean::clean(engine, screen, args),
        Command::Trash { command } => trash::trash(engine, screen, command.as_ref()),
        Command::History => history::history(engine, screen),
        Command::Rules { command } => rules::rules(engine, screen, command.is_some()),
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
  scan                         what takes space, grouped by how safe it is
  explain <item>               details for one item
  clean [item…]                plan, confirm, move to the Trash
  clean --yes                  move all Safe items without asking
  clean --review <item>        also offer an item that needs a look first
  trash                        see, restore or delete what purgd moved
  history                      what was cleaned, and when
  rules                        your own rules: protect folders, set ages

Options
  -v, -q                       more detail, or only the result
  --json                       for scripts; exact bytes

Nothing is deleted without asking. purgd works offline and sends nothing anywhere.";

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
