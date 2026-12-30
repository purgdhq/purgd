//! Debian, Ubuntu and what is based on them. `apt-get` says what else would go, and `dpkg` removes
//! exactly that: it refuses if anything that isn't named still needs it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::{env, fs, io};

use rustix::process::geteuid;

use super::{App, Entry, Installed, Leaving, Result, Tool, program_name, run};
use crate::dpkg::{Installed as Package, Status};
use crate::failure::Failure;
use crate::platform::{OpenFiles, id_of, modified};
use crate::run::{Ended, Output, output};

const MENU: &str = "/usr/share/applications/";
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

fn on_disk(root: &Path, line: &str) -> PathBuf {
    root.join(line.trim_start_matches('/'))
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
        let lines: Vec<_> = text.lines().collect();
        let entries = lines.iter().filter(|line| {
            let name = line.strip_prefix(MENU);
            name.is_some_and(|name| name.ends_with(".desktop") && !name.contains('/'))
        });
        for line in entries {
            let place = on_disk(root, line);
            let Some(mut entry) = Entry::read(&place) else {
                continue;
            };
            // Not an interpreter such as python3, which is of another package.
            let program = &entry.program;
            let is_own = match program.starts_with('/') {
                true => lines.contains(&&**program),
                false => {
                    let end = format!("/bin/{program}");
                    let game = format!("/games/{program}");
                    let is_it = |line: &&str| line.ends_with(&end) || line.ends_with(&game);
                    !program.is_empty() && lines.iter().any(is_it)
                }
            };
            entry.names.extend(program_name(program).filter(|_| is_own));
            found.push((name_of(package).to_owned(), place, entry));
        }
    }
    let packages: Vec<_> = installed.dpkg.installed().map(owned).collect();
    for (package, version) in packages {
        let owner = format!("apt:{package}");
        for (_, place, entry) in found.iter().filter(|(of, ..)| *of == package) {
            let mut names = entry.names.clone();
            names.insert(package.to_lowercase());
            installed.own(names.clone(), &owner);
            if entry.is_hidden {
                continue;
            }
            installed.apps.push(App {
                name: entry.name.clone(),
                tool: Tool::Apt,
                package: package.clone(),
                version: version.clone(),
                called: entry.called.union(&names).cloned().collect(),
                names,
                place: place.clone(),
            });
        }
        installed.own([package.to_lowercase()], &owner);
    }
}

fn owned(installed: Package) -> (String, String) {
    let package = installed.package;
    (package.name.to_owned(), package.version.to_owned())
}

/// Without the architecture, which apt adds if it isn't the usual one.
fn name_of(part: &str) -> &str {
    part.split(':').next().unwrap_or_default()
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
        let command = format!("sudo apt remove {package}");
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
        return unclear("It would install something else instead. To see it, run");
    }
    let goes = text.lines().filter_map(|line| first(line, "Remv "));
    let goes: Vec<_> = goes.collect();
    let is_plain = |name: &String| {
        let is_fine = |c: char| c.is_ascii_alphanumeric() || "+-.:".contains(c);
        name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(is_fine)
    };
    match goes.iter().any(|part| name_of(part) == package) && goes.iter().all(is_plain) {
        true => Ok(goes),
        false => unclear("See what it says."),
    }
}

/// Why this package has to stay, whoever asks.
fn has_to_stay(package: &Package, paths: &str, root: &Path) -> Option<&'static str> {
    let release = fs::read_to_string(root.join("proc/sys/kernel/osrelease")).unwrap_or_default();
    let kernel = format!("/boot/vmlinuz-{}", release.trim());
    let itself = env::current_exe().unwrap_or_default();
    let is_session = |line: &str| {
        let folders = ["/usr/share/wayland-sessions/", "/usr/share/xsessions/"];
        folders.iter().any(|folder| line.starts_with(folder))
    };
    if package.is_system {
        Some("is part of your system")
    } else if package.wanted == "hold" {
        Some("is on hold, so apt keeps it")
    } else if package.section.ends_with("metapackages") {
        // Without it, apt would soon call all that it brought unneeded.
        Some("holds a part of your system together")
    } else if paths.lines().any(is_session) {
        Some("is your desktop")
    } else if paths.lines().any(|line| line == kernel) {
        Some("is the Linux that runs now")
    } else if paths.lines().any(|line| Path::new(line) == itself) {
        Some("is purgd itself")
    } else {
        None
    }
}

pub(super) fn leaving(
    app: &App,
    installed: &Installed,
    root: &Path,
    open: &OpenFiles,
    counted: &mut BTreeSet<String>,
    stop: &AtomicBool,
) -> Result<Leaving> {
    let App { name, package, .. } = app;
    let parts = what_goes(app, root, stop)?;
    let is_part = |other: &str| parts.iter().any(|part| name_of(part) == other);
    let (mut bytes, mut in_use) = (0, BTreeSet::new());
    for one in installed.dpkg.installed() {
        let other = one.package.name;
        if !is_part(other) {
            continue;
        }
        let (_, paths) = list(root, other);
        if let Some(why) = has_to_stay(&one, &paths, root) {
            let error = match other == package {
                true => format!("{name} can't be removed: it {why}."),
                false => format!("{name} can't be removed: {other} would go too, and it {why}."),
            };
            return Err(Failure::new(error, ""));
        }
        if counted.insert(other.to_owned()) {
            bytes += one.bytes;
        }
        for line in paths.lines() {
            // Other packages have the same folders.
            if let Ok(meta) = fs::symlink_metadata(on_disk(root, line))
                && !meta.is_dir()
                && let Some(programs) = open.in_use.get(&id_of(&meta))
            {
                in_use.extend(programs.iter().cloned());
            }
        }
    }
    if !geteuid().is_root() && !root.join("usr/bin/pkexec").exists() {
        let error = format!("purgd can't ask for the password, so {name} stays.");
        let command = format!("sudo apt remove {package}");
        return Err(Failure::with_command(error, "Remove it yourself.", command));
    }
    let others = parts.iter().filter(|part| name_of(part) != package);
    let mut others: Vec<_> = others.cloned().collect();
    let more = installed.apps.iter();
    let more = more.filter(|other| other.tool == Tool::Apt && is_part(&other.package));
    others.extend(
        more.map(|other| other.name.clone())
            .filter(|other| other != name),
    );
    others.sort_unstable();
    others.dedup();
    Ok(Leaving {
        app: app.clone(),
        is_gone: false,
        others,
        bytes,
        newest: modified(&list(root, package).0),
        in_use,
        parts,
    })
}

pub(super) fn remove(parts: &[String], root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    let dpkg = root.join("usr/bin/dpkg");
    let words = ["--remove", "--"];
    if geteuid().is_root() {
        return run(&dpkg, &words, parts, Some("dpkg"), on_start);
    }
    let dpkg = dpkg.to_string_lossy();
    let words = [&[&*dpkg], &words[..]].concat();
    run(
        &root.join("usr/bin/pkexec"),
        &words,
        parts,
        Some("dpkg"),
        on_start,
    )
}
