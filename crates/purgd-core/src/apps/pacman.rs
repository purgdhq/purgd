//! Arch and what is based on it. pacman says what still needs an app, and removes exactly what it is
//! told: without `-s` or `-c`, it refuses if anything else needs that.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::{fs, io};

use super::package::{self, MOST_TIME, Part, are_plain, entries, unclear};
use super::{App, Installed, Leaving, Result, Tool, run_as_root};
use crate::failure::Failure;
use crate::platform::{OpenFiles, folders_in, modified};
use crate::run::{Ended, Output, output};

struct Package {
    name: String,
    version: String,
    bytes: u64,
    folder: PathBuf,
}

/// The lines below `%NAME%`.
fn lines<'t>(text: &'t str, name: &str) -> impl Iterator<Item = &'t str> {
    let mut lines = text.lines();
    lines.find(|line| {
        line.strip_prefix('%')
            .and_then(|line| line.strip_suffix('%'))
            == Some(name)
    });
    lines.take_while(|line| !line.is_empty())
}

fn all(root: &Path) -> Vec<Package> {
    let folder = root.join("var/lib/pacman/local");
    let packages = folders_in(&folder).into_iter().filter_map(|name| {
        let folder = folder.join(name);
        let text = fs::read_to_string(folder.join("desc")).ok()?;
        let first = |name| lines(&text, name).next();
        Some(Package {
            name: first("NAME")?.to_owned(),
            version: first("VERSION")?.to_owned(),
            bytes: first("SIZE")
                .and_then(|size| size.parse().ok())
                .unwrap_or(0),
            folder,
        })
    });
    packages.collect()
}

/// "name-version" of all that is installed.
pub(crate) fn versions(root: &Path) -> impl Iterator<Item = String> {
    let all = all(root).into_iter();
    all.map(|package| format!("{}-{}", package.name, package.version))
}

impl Package {
    fn paths(&self) -> Vec<String> {
        let text = fs::read(self.folder.join("files")).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        lines(&text, "FILES")
            .map(|path| format!("/{path}"))
            .collect()
    }
}

pub(super) fn add_all(installed: &mut Installed, root: &Path) {
    for package in all(root) {
        let paths = package.paths();
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        // Every package has at least one.
        let known = (!paths.is_empty()).then(|| paths.iter().copied());
        installed.packaged.add(known);
        let entries = entries(&paths, root);
        installed.add_package(Tool::Pacman, &package.name, &package.version, &entries);
    }
}

pub(super) fn is_there(package: &str, root: &Path) -> bool {
    let all = all(root);
    // If the database can't be read, nobody knows that it is gone.
    all.is_empty() || all.iter().any(|one| one.name == package)
}

/// The app and all that needs it.
fn what_goes(app: &App, root: &Path, stop: &AtomicBool) -> Result<Vec<String>> {
    let App { name, package, .. } = app;
    let mut names = vec![package.clone()];
    loop {
        let words = "-R --print --print-format %n --noconfirm --".split(' ');
        let words: Vec<_> = words.chain(names.iter().map(String::as_str)).collect();
        let unclear = || unclear(app, "See what it says.");
        let answer = match are_plain(&names) {
            true => output(&root.join("usr/bin/pacman"), &words, MOST_TIME, stop),
            false => return Err(unclear()),
        };
        let text = match &answer {
            Output::Whole(text) | Output::Failed(text) => String::from_utf8_lossy(text),
            _ => return Err(unclear()),
        };
        if matches!(answer, Output::Whole(_)) {
            let goes: BTreeSet<_> = text.lines().collect();
            return match goes == names.iter().map(String::as_str).collect() {
                true => Ok(names),
                false => Err(unclear()),
            };
        }
        if text.contains("HoldPkg") {
            let error = format!("{name} can't be removed: pacman holds a package that would go.");
            return Err(Failure::new(error, ""));
        }
        let needed = text
            .lines()
            .filter_map(|line| line.rsplit_once(" required by "));
        let needed: BTreeSet<_> = needed.map(|(_, by)| by.to_owned()).collect();
        let before = names.len();
        names.extend(
            needed
                .into_iter()
                .filter(|by| !names.contains(by))
                .collect::<Vec<_>>(),
        );
        if names.len() == before {
            return Err(unclear());
        }
    }
}

pub(super) fn leaving(
    app: &App,
    place: (&Installed, &Path, &OpenFiles),
    counted: &mut BTreeSet<String>,
    stop: &AtomicBool,
) -> Result<Leaving> {
    let root = place.1;
    let names = what_goes(app, root, stop)?;
    let all = all(root);
    let parts = all.iter().filter(|one| names.contains(&one.name));
    let parts = parts.map(|one| Part {
        name: one.name.clone(),
        bytes: one.bytes,
        paths: one.paths(),
        stays: (one.name == "base").then_some("is part of your system"),
    });
    let note = all.iter().find(|one| one.name == app.package);
    Ok(Leaving {
        newest: note.map_or(0, |one| modified(&one.folder.join("desc"))),
        parts: names.clone(),
        ..package::leaving(app, parts.collect(), names, place, counted)?
    })
}

pub(super) fn remove(parts: &[String], root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    run_as_root(
        root,
        "pacman",
        &["-R", "--noconfirm", "--"],
        parts,
        on_start,
    )
}
