//! snapd deletes the data of a snap itself, of everyone on the computer. Mostly it keeps a copy for
//! some time, but only the administrator can see whether that is turned on.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{
    App, Computer, Data, Entry, Installed, Leaving, Result, Tool, can_ask, entries_in, names_in,
    program_name, programs_in, run_as_root, scan,
};
use crate::catalog::Catalog;
use crate::failure::Failure;
use crate::platform::{OpenFiles, modified, on_disk};
use crate::run::{Ended, Output, output};

const MENU: &str = "var/lib/snapd/desktop/applications";
const MOST_TIME: Duration = Duration::from_secs(10);

/// Where each snap has a folder with all its revisions.
fn folder(root: &Path) -> Option<PathBuf> {
    let folders = ["snap", "var/lib/snapd/snap"].map(|folder| root.join(folder));
    folders.into_iter().find(|folder| folder.is_dir())
}

fn is_name(name: &str) -> bool {
    let is_fine = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c);
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(is_fine)
}

/// Such a snap keeps its files where every other program does.
fn is_classic(folder: &Path, name: &str) -> bool {
    let about = fs::read_to_string(folder.join(name).join("current/meta/snap.yaml"));
    about.is_ok_and(|text| text.lines().any(|line| line == "confinement: classic"))
}

pub(super) fn add_all(installed: &mut Installed, root: &Path) {
    let Some(folder) = folder(root) else {
        return;
    };
    for name in names_in(&folder).into_iter().filter(|name| name != "bin") {
        installed.own([name.to_lowercase()], &format!("snap:{name}"));
    }
    // `code` or `code.url-handler`.
    let programs = fs::read_dir(folder.join("bin"));
    for program in programs.into_iter().flatten().flatten() {
        let name = program.file_name().to_string_lossy().to_lowercase();
        let snap = name.split('.').next().unwrap_or_default();
        installed.own([snap.to_owned()], &format!("snap:{snap}"));
    }
    for place in entries_in(&root.join(MENU)) {
        let Some(entry) = Entry::read(&place).filter(|entry| is_name(&entry.snap)) else {
            continue;
        };
        let mut names = entry.names;
        names.insert(entry.snap.clone());
        names.extend(program_name(&entry.program));
        installed.own(names.clone(), &format!("snap:{}", entry.snap));
        if entry.is_hidden {
            continue;
        }
        installed.apps.push(App {
            name: entry.name,
            tool: Tool::Snap,
            called: entry.called.union(&names).cloned().collect(),
            names: match is_classic(&folder, &entry.snap) {
                true => names,
                false => BTreeSet::new(),
            },
            package: entry.snap,
            version: String::new(),
            place,
        });
    }
}

/// Its files, such as `slack_123.snap`, one for each revision.
fn revisions(name: &str, root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut revisions = Vec::new();
    for file in fs::read_dir(root.join("var/lib/snapd/snaps"))? {
        let file = file?.file_name();
        let revision = file.to_str().and_then(|file| file.strip_suffix(".snap"));
        if revision.is_some_and(|file| file.rsplit_once('_').is_some_and(|(of, _)| of == name)) {
            revisions.push(root.join("var/lib/snapd/snaps").join(file));
        }
    }
    revisions.sort_unstable();
    Ok(revisions)
}

pub(super) fn is_there(name: &str, root: &Path) -> bool {
    match revisions(name, root) {
        Ok(revisions) => !revisions.is_empty(),
        // What can't be read counts as there.
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Whether there is any file in it. Fails with the first that has to stay, and never opens that.
fn has_files(folder: &Path, catalog: &Catalog) -> Result<bool> {
    let mut has_any = false;
    for entry in fs::read_dir(folder)? {
        let (entry, path) = entry.map(|entry| (entry.file_type(), entry.path()))?;
        let name = path.file_name().unwrap_or_default();
        if catalog.has_name(name) && catalog.kept_of_app(&path).is_some() {
            let error = format!(
                "Snap would also delete {}, which has to stay.",
                path.display()
            );
            return Err(Failure::new(error, ""));
        }
        let kind = entry?;
        has_any |= kind.is_file() || kind.is_dir() && has_files(&path, catalog)?;
    }
    Ok(has_any)
}

pub(super) fn leaving(
    app: &App,
    installed: &Installed,
    computer: Computer,
    open: &OpenFiles,
) -> Result<Leaving> {
    let App { name, package, .. } = app;
    let (root, home) = (computer.root, &computer.home.path);
    let (mut bytes_of_data, mut in_use) = (0, BTreeSet::new());
    for place in [home.join("snap"), home.join(".snap/data")] {
        let folder = place.join(package);
        if fs::symlink_metadata(&folder).is_err() {
            continue;
        }
        let kept = computer.catalog.kept_of_app(&folder).map(|_| {
            let error = format!(
                "Snap would also delete {}, which has to stay.",
                folder.display()
            );
            Failure::new(error, "")
        });
        let files = kept.map_or_else(|| has_files(&folder, computer.catalog), Err);
        let has_any = files.map_err(|why| {
            let error = format!("{name} can't be removed. {}", why.error);
            Failure::with_command(error, "Remove it yourself.", Tool::Snap.command(package))
        })?;
        if has_any {
            bytes_of_data += scan(&folder, computer, open).1;
        }
        in_use.extend(programs_in(&folder, open));
    }
    // Services can keep files here that only root can read.
    let system = root.join("var/snap").join(package);
    let is_missing = |error: io::Error| error.kind() == ErrorKind::NotFound;
    let is_system = !fs::symlink_metadata(&system).is_err_and(is_missing);
    let files = is_system.then(|| has_files(&system, computer.catalog));
    let has_unseen = matches!(files, Some(Err(_)));
    if is_system {
        let (scan, bytes) = scan(&system, computer, open);
        let has_any = scan.folders.first().is_some_and(|all| all.totals.files > 0);
        // Folders alone say nothing about how much there is.
        bytes_of_data += if has_any { bytes } else { 0 };
    }
    let revisions = revisions(package, root)?;
    let sizes = revisions
        .iter()
        .filter_map(|file| fs::symlink_metadata(file).ok());
    let bytes = sizes.map(|meta| on_disk(&meta)).sum();
    if let Some(folder) = folder(root) {
        in_use.extend(programs_in(&folder.join(package), open));
        for revision in names_in(&folder.join(package)) {
            in_use.extend(programs_in(&folder.join(package).join(revision), open));
        }
    }
    can_ask(app, root)?;
    let others = installed.apps.iter().filter(|other| other.id() == app.id());
    let others = others.map(|other| other.name.clone());
    Ok(Leaving {
        app: app.clone(),
        is_gone: false,
        others: others.filter(|other| other != name).collect(),
        data: Some(Data {
            bytes: bytes_of_data,
            has_unseen,
        }),
        has_other_people: has_other_people(computer),
        bytes,
        newest: modified(&app.place),
        in_use,
        parts: revisions
            .iter()
            .map(|file| file.display().to_string())
            .collect(),
    })
}

/// Whether anybody else has a home here. purgd can't look into it.
fn has_other_people(computer: Computer) -> bool {
    let own = |home: &Path| *home == computer.home.path;
    let people = fs::read(computer.root.join("etc/passwd")).unwrap_or_default();
    let people = String::from_utf8_lossy(&people);
    let mut listed = people.lines().filter_map(|line| {
        let fields: Vec<_> = line.split(':').collect();
        // Above are `nobody` and what services use.
        let is_person = (1000..60_000).contains(&fields.get(2)?.parse::<u32>().ok()?);
        let home = computer.root.join(fields.get(5)?.trim_start_matches('/'));
        is_person.then_some(home)
    });
    // Those that a company has on its server aren't in the list.
    let homes = fs::read_dir(computer.root.join("home"));
    let mut homes = homes
        .into_iter()
        .flatten()
        .flatten()
        .map(|home| home.path());
    let is_of_person = |home: &Path| fs::metadata(home).is_ok_and(|meta| meta.uid() >= 1000);
    listed.any(|home| !own(&home) && home.is_dir())
        || homes.any(|home| !own(&home) && home.is_dir() && is_of_person(&home))
}

/// The numbers of the copies that snapd made itself when this was removed.
pub(super) fn copies(name: &str, root: &Path) -> BTreeSet<u64> {
    let words = ["saved", name].map(AsRef::as_ref);
    let snap = root.join("usr/bin/snap");
    let Output::Whole(text) = output(&snap, &words, MOST_TIME, &AtomicBool::new(false)) else {
        return BTreeSet::new();
    };
    let text = String::from_utf8_lossy(&text);
    let copies = text.lines().filter_map(|line| {
        let words: Vec<_> = line.split_whitespace().collect();
        let is_own = words.get(1) == Some(&name) && words.last() == Some(&"auto");
        words.first().filter(|_| is_own)?.parse().ok()
    });
    copies.collect()
}

pub(super) fn remove(name: &str, root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    run_as_root(root, "snap", &["remove"], &[name.to_owned()], on_start)
}
