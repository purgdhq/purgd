//! Tells about a new version, and gets it after a yes.

use std::env;
use std::ffi::OsString;

use purgd_core::engine::{Engine, Failure, Version};
use serde_json::json;

use crate::Outcome;
use crate::keys::Key;
use crate::screen::picture::turn;
use crate::screen::{Screen, Style, bold, dim, green, plain};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Turns off looking by itself.
pub const OFF: &str = "PURGD_NO_UPDATE_CHECK";

/// Only for a person who sees it, and never as root.
pub fn may_look(screen: &Screen, value: impl Fn(&str) -> Option<OsString>) -> bool {
    let is_set = |name: &&str| value(name).is_some_and(|value| !value.is_empty());
    let is_seen = !screen.is_piped() && !screen.options.json && !screen.options.quiet;
    is_seen && !["CI", OFF].iter().any(is_set) && !rustix::process::geteuid().is_root()
}

/// The last lines after a command.
pub fn tell(version: Version, engine: &Engine, screen: &mut Screen) {
    screen.print([]);
    let versions = [
        plain(format!("A new purgd is out: {CURRENT} → ")),
        green(version.to_string()),
    ];
    screen.print(versions);
    screen.print([plain("To update, run: "), bold("purgd update")]);
    engine.told_news();
}

pub fn update(engine: &Engine, screen: &mut Screen) -> Outcome {
    let name = "Looking for a new version";
    let newer = screen.working(&engine.stop, name, || match engine.look_for_update() {
        Err(_) if engine.is_stopped() => Ok(None),
        newer => newer,
    })?;
    if screen.is_stopped {
        return nothing(screen);
    }
    if screen.options.json {
        let newest = newer.map_or(CURRENT.to_owned(), |version| version.to_string());
        screen.json(&json!({ "version": CURRENT, "newest": newest }));
        return Ok(true);
    }
    let Some(version) = newer else {
        screen.print([
            green("✓  "),
            plain(format!("purgd {CURRENT} is the newest version.")),
        ]);
        return Ok(true);
    };
    engine.check_update(version)?;
    if !screen.can_ask {
        let error = format!("purgd {version} is out, but purgd asks before it updates.");
        return Err(Failure::with_command(
            error,
            "Run it in a terminal.",
            "purgd update",
        ));
    }
    let more = format!(
        "It replaces {}. Your rules and history stay.",
        screen.tidy(&engine.program)
    );
    let picture = |button: &usize, screen: &Screen| {
        let question = [bold(format!("Update purgd from {CURRENT} to {version}?"))];
        let buttons = [(Style::Button, "Update"), (Style::Button, "Cancel")];
        let keys = "Enter confirms, Esc cancels";
        [
            vec![Vec::new()],
            screen.question(&question, &more, &buttons, *button, keys),
        ]
        .concat()
    };
    let press = |button: &mut usize, key| match key {
        Key::Escape | Key::Char('n' | 'q') => Some(false),
        _ => turn(button, 2, key).then_some(*button == 0),
    };
    if screen.pick(&mut 0, &picture, &press) != Some(true) {
        return nothing(screen);
    }
    screen.remove_picture();
    engine.update(version)?;
    Ok(true)
}

fn nothing(screen: &mut Screen) -> Outcome {
    screen.print([dim("Nothing was updated.")]);
    Ok(true)
}
