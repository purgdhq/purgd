//! Fedora. `rpm` says what is installed and dnf what would go, which it then removes itself, so that
//! its history has it.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;

use super::package::{self, Part, are_plain, entries};
use super::{App, Installed, Leaving, Result, Tool, entries_in, run_as_root};
use crate::failure::Failure;
use crate::platform::OpenFiles;
use crate::run::{Ended, Output, PrivateFolder, output};

const MOST_TIME: Duration = Duration::from_secs(60);
const ABOUT: &str = r"%{NAME}\t%{NEVRA}\t%{VERSION}\t%{LONGSIZE}\t%{INSTALLTIME}\n";
const PATHS: &str = r"[%{=NEVRA}\t%{FILENAMES}\n]";

struct Package {
    name: String,
    /// With its version and architecture, as only one has it.
    id: String,
    version: String,
    bytes: u64,
    since: i64,
}

/// What dnf writes instead of removing anything.
#[derive(Deserialize)]
struct Stored {
    rpms: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    nevra: String,
    action: String,
}

fn rpm(root: &Path, words: &[&str], names: &[String]) -> Output {
    let words = words
        .iter()
        .copied()
        .chain(names.iter().map(String::as_str));
    let words: Vec<&OsStr> = words.map(AsRef::as_ref).collect();
    let stop = AtomicBool::new(false);
    output(&root.join("usr/bin/rpm"), &words, MOST_TIME, &stop)
}

/// Also if one of several names is unknown.
fn text(output: Output) -> String {
    match output {
        Output::Whole(text) | Output::Failed(text) => String::from_utf8_lossy(&text).into_owned(),
        _ => String::new(),
    }
}

fn all(root: &Path) -> Vec<Package> {
    let text = text(rpm(root, &["-qa", "--qf", ABOUT], &[]));
    let packages = text.lines().filter_map(|line| {
        let [name, id, version, bytes, since] = line.split('\t').collect::<Vec<_>>()[..] else {
            return None;
        };
        Some(Package {
            name: name.to_owned(),
            id: id.to_owned(),
            version: version.to_owned(),
            bytes: bytes.parse().ok()?,
            since: since.parse().ok()?,
        })
    });
    packages.collect()
}

/// Of the package with this id, in what rpm said with `PATHS`.
fn paths_of<'t>(text: &'t str, id: &str) -> Vec<&'t str> {
    let lines = text.lines().filter_map(|line| line.split_once('\t'));
    let own: BTreeSet<_> = lines
        .filter(|(of, _)| *of == id)
        .map(|(_, path)| path)
        .collect();
    own.into_iter().collect()
}

pub(super) fn add_all(installed: &mut Installed, root: &Path) {
    // Others with rpm have another tool on top of it.
    if !root.join("usr/bin/dnf5").exists() {
        return;
    }
    let menu = entries_in(&root.join("usr/share/applications")).into_iter();
    let menu = menu.filter_map(|path| {
        let path = path.strip_prefix(root).ok()?;
        Some(format!("/{}", path.to_str()?))
    });
    let text = text(rpm(
        root,
        &["-qf", "--qf", PATHS, "--"],
        &menu.collect::<Vec<_>>(),
    ));
    for package in all(root) {
        let entries = entries(&paths_of(&text, &package.id), root);
        installed.add_package(Tool::Dnf, &package.name, &package.version, &entries);
    }
}

/// `package` is a name or an id.
pub(super) fn is_there(package: &str, root: &Path) -> bool {
    let words = ["-q", "--qf", r"%{NAME}\n", "--"];
    match rpm(root, &words, &[package.to_owned()]) {
        // If the database can't be read, nobody knows that it is gone.
        Output::Failed(text) => !String::from_utf8_lossy(&text).contains("is not installed"),
        _ => true,
    }
}

/// The ids of all that would go. Needs no rights and no network.
fn what_goes(app: &App, root: &Path, stop: &AtomicBool) -> Result<Vec<String>> {
    let App { name, package, .. } = app;
    let unclear = |why: &str| {
        let error = format!("{name} can't be removed: {why}.");
        Failure::with_command(error, "See what it says.", Tool::Dnf.command(package))
    };
    let folder = PrivateFolder::new()?;
    let store = format!("--store={}", folder.0.display());
    let words = ["remove", "-y", "--no-autoremove", &store, "--", package].map(AsRef::as_ref);
    match output(&root.join("usr/bin/dnf5"), &words, MOST_TIME, stop) {
        Output::Whole(_) => {}
        Output::Failed(_) => return Err(unclear("dnf refuses it")),
        _ => return Err(unclear("dnf doesn't answer")),
    }
    let text = fs::read(folder.0.join("transaction.json"))?;
    let stored: Option<Stored> = serde_json::from_slice(&text).ok();
    let steps = stored.map_or(Vec::new(), |stored| stored.rpms);
    let is_removal = steps.iter().all(|step| step.action == "Remove");
    let ids: Vec<_> = steps.into_iter().map(|step| step.nevra).collect();
    match is_removal && are_plain(&ids) {
        true => Ok(ids),
        false => Err(unclear("dnf would do more than that")),
    }
}

/// Dnf refuses these too, but not in one sentence.
fn protected(root: &Path) -> io::Result<BTreeSet<String>> {
    let files = match fs::read_dir(root.join("etc/dnf/protected.d")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        files => files?,
    };
    let mut names = BTreeSet::new();
    for file in files {
        let text = fs::read_to_string(file?.path())?;
        names.extend(text.lines().map(|line| line.trim().to_owned()));
    }
    Ok(names)
}

pub(super) fn leaving(
    app: &App,
    place: (&Installed, &Path, &OpenFiles),
    counted: &mut BTreeSet<String>,
    stop: &AtomicBool,
) -> Result<Leaving> {
    let (App { name, package, .. }, root) = (app, place.1);
    if root.join("run/ostree-booted").exists() {
        let error = format!("{name} can't be removed: this system only changes as a whole.");
        let command = format!("rpm-ostree uninstall {package}");
        return Err(Failure::with_command(error, "Remove it yourself.", command));
    }
    if protected(root)?.contains(package) {
        let error = format!("{name} can't be removed: it is part of your system.");
        return Err(Failure::new(error, ""));
    }
    let ids = what_goes(app, root, stop)?;
    let mut all = all(root);
    all.retain(|one| ids.contains(&one.id));
    if all.len() != ids.len() || !all.iter().any(|one| one.name == *package) {
        let error = format!("purgd can't tell what goes with {name}, so nothing was removed.");
        let command = Tool::Dnf.command(package);
        return Err(Failure::with_command(error, "See what dnf says.", command));
    }
    let text = text(rpm(root, &["-q", "--qf", PATHS, "--"], &ids));
    let parts = all.iter().map(|one| Part {
        name: one.name.clone(),
        bytes: one.bytes,
        paths: paths_of(&text, &one.id)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        stays: None,
    });
    let names = all.iter().map(|one| one.name.clone()).collect();
    Ok(Leaving {
        newest: all
            .iter()
            .find(|one| one.name == *package)
            .map_or(0, |one| one.since),
        parts: ids,
        ..package::leaving(app, parts.collect(), names, place, counted)?
    })
}

pub(super) fn remove(ids: &[String], root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    let words = ["remove", "-y", "--no-autoremove", "--"];
    run_as_root(root, "dnf5", &words, ids, on_start)
}
