//! Debian, Ubuntu and what is based on them. `apt-get` says what else would go, and `dpkg` removes
//! exactly that: it refuses if anything that isn't named still needs it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::{fs, io};

use super::package::{self, Part, are_plain, entries, name_of};
use super::{App, Installed, Leaving, Result, Tool, run_as_root};
use crate::dpkg::{Installed as Package, Status};
use crate::failure::Failure;
use crate::platform::{OpenFiles, modified};
use crate::run::{Ended, Output, output};

/// With what is installed on a slow disk.
const MOST_TIME: Duration = Duration::from_secs(60);

/// The paths that a package brought, one in each line.
fn list(root: &Path, package: &str) -> (PathBuf, String) {
    let info = root.join("var/lib/dpkg/info");
    // Of packages that can be there twice, the name has the architecture.
    let named = |name: &str| info.join(format!("{name}.list"));
    let exact = named(package);
    let path = if exact.exists() {
        exact
    } else {
        let files = fs::read_dir(&info).into_iter().flatten().flatten();
        let start = format!("{package}:");
        let mut files = files.filter(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&start) && name.ends_with(".list")
        });
        files.next().map_or(exact, |file| file.path())
    };
    let text = fs::read(&path).unwrap_or_default();
    (path, String::from_utf8_lossy(&text).into_owned())
}

pub(super) fn add_all(installed: &mut Installed, root: &Path) {
    let files = fs::read_dir(root.join("var/lib/dpkg/info"));
    let mut found = Vec::new();
    for file in files.into_iter().flatten().flatten() {
        let name = file.file_name();
        let Some(package) = name.to_str().and_then(|name| name.strip_suffix(".list")) else {
            continue;
        };
        let text = fs::read(file.path()).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let paths: Vec<_> = text.lines().collect();
        for one in entries(&paths, root) {
            found.push((name_of(package).to_owned(), one));
        }
    }
    let packages: Vec<_> = installed.dpkg.installed().map(owned).collect();
    for (package, version) in packages {
        let entries = found.iter().filter(|(of, _)| *of == package);
        let entries = entries.map(|(_, entry)| entry);
        installed.add_package(Tool::Apt, &package, &version, entries);
    }
}

fn owned(installed: Package) -> (String, String) {
    let package = installed.package;
    (package.name.to_owned(), package.version.to_owned())
}

/// Also if it is only partly there.
pub(super) fn is_there(package: &str, dpkg: &Status) -> bool {
    let states = dpkg.states().filter(|(name, _)| *name == package);
    let mut states = states.map(|(_, state)| state);
    // If the database can't be read, nobody knows that it is gone.
    dpkg.states().next().is_none()
        || states.any(|state| !matches!(state, "config-files" | "not-installed"))
}

/// Removed without their settings for the whole system.
pub(super) fn left(dpkg: &Status) -> impl Iterator<Item = App> {
    let left = dpkg.states().filter(|(_, state)| *state == "config-files");
    left.map(|(name, _)| App {
        name: crate::catalog::capital(name),
        tool: Tool::Apt,
        package: name.to_owned(),
        version: String::new(),
        names: [name.to_lowercase()].into(),
        called: BTreeSet::new(),
        place: PathBuf::new(),
    })
}

/// What goes with it, as apt sees it. Only a simulation, which needs no rights.
fn what_goes(app: &App, root: &Path, stop: &AtomicBool) -> Result<Vec<String>> {
    let App { name, package, .. } = app;
    let words = ["-s", "remove", "--", package].map(AsRef::as_ref);
    let unclear = |next: &str| {
        let error = format!("apt can't say what goes with {name}, so nothing was removed.");
        let command = Tool::Apt.command(package);
        Err(Failure::with_command(error, next, command))
    };
    let text = match output(&root.join("usr/bin/apt-get"), &words, MOST_TIME, stop) {
        Output::Whole(text) => String::from_utf8_lossy(&text).into_owned(),
        _ => return unclear("See what it says."),
    };
    let first = |line: &str, word: &str| {
        let name = line.strip_prefix(word)?.split(' ').next()?;
        Some(name.to_owned())
    };
    if text.lines().any(|line| line.starts_with("Inst ")) {
        return unclear("It would install something else instead. See what it says.");
    }
    let goes = text.lines().filter_map(|line| first(line, "Remv "));
    let goes: Vec<_> = goes.collect();
    match goes.iter().any(|part| name_of(part) == package) && are_plain(&goes) {
        true => Ok(goes),
        false => unclear("See what it says."),
    }
}

/// Why apt or the system wants it to stay.
fn has_to_stay(package: &Package) -> Option<&'static str> {
    if package.is_system {
        Some("is part of your system")
    } else if package.wanted == "hold" {
        Some("is on hold, so apt keeps it")
    } else if package.section.ends_with("metapackages") {
        // Without it, apt would soon call all that it brought unneeded.
        Some("holds a part of your system together")
    } else {
        None
    }
}

pub(super) fn leaving(
    app: &App,
    place: (&Installed, &Path, &OpenFiles),
    counted: &mut BTreeSet<String>,
    stop: &AtomicBool,
) -> Result<Leaving> {
    let (installed, root, _) = place;
    let names = what_goes(app, root, stop)?;
    let parts = installed.dpkg.installed().filter(|one| {
        let is_it = |part: &String| name_of(part) == one.package.name;
        names.iter().any(is_it)
    });
    let parts = parts.map(|one| Part {
        name: one.package.name.to_owned(),
        bytes: one.bytes,
        paths: list(root, one.package.name)
            .1
            .lines()
            .map(str::to_owned)
            .collect(),
        stays: has_to_stay(&one),
    });
    Ok(Leaving {
        newest: modified(&list(root, &app.package).0),
        parts: names.clone(),
        ..package::leaving(app, parts.collect(), names, place, counted)?
    })
}

pub(super) fn remove(parts: &[String], root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    run_as_root(root, "dpkg", &["--remove", "--"], parts, on_start)
}
