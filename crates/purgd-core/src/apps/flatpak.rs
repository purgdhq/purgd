use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{App, Computer, Entry, Folder, Installed, Leaving, Result, Tool, run};
use crate::catalog::capital;
use crate::clean::{Watch, check_unused};
use crate::failure::Reason;
use crate::leftovers::is_plain;
use crate::platform::{OpenFiles, modified};
use crate::run::Ended;
use crate::walker::Walk;

/// Where the apps of this tool are.
fn apps(tool: Tool, computer: Computer) -> PathBuf {
    let folder = match tool {
        Tool::FlatpakUser => computer.home.data().join("flatpak"),
        _ => computer.root.join("var/lib/flatpak"),
    };
    folder.join("app")
}

fn names_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let folders = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let mut names: Vec<_> = folders
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    names
}

/// The architecture and branch of all that is installed under this id, such as `x86_64/stable`.
fn versions(place: &Path) -> Vec<String> {
    let versions = names_in(place).into_iter().flat_map(|arch| {
        let branches = names_in(&place.join(&arch)).into_iter();
        branches.map(move |branch| format!("{arch}/{branch}"))
    });
    let is_active =
        |version: &String| fs::symlink_metadata(place.join(version).join("active")).is_ok();
    versions.filter(is_active).collect()
}

pub(super) fn add_all(installed: &mut Installed, computer: Computer) {
    for tool in [Tool::Flatpak, Tool::FlatpakUser] {
        let folder = apps(tool, computer);
        for id in names_in(&folder).into_iter().filter(|id| is_plain(id)) {
            let place = folder.join(&id);
            let menu = place.join("current/active/export/share/applications");
            let entry = Entry::read(&menu.join(format!("{id}.desktop")));
            let Some(entry) = entry.filter(|entry| !entry.is_hidden) else {
                continue;
            };
            installed.apps.push(App {
                name: entry.name,
                tool,
                package: id,
                version: String::new(),
                names: BTreeSet::new(),
                called: entry.called,
                place,
            });
        }
    }
}

pub(super) fn is_there(app: &App, computer: Computer) -> bool {
    let place = apps(app.tool, computer).join(&app.package);
    // What can't be read counts as there.
    let is_missing =
        fs::symlink_metadata(&place).is_err_and(|error| error.kind() == ErrorKind::NotFound);
    !is_missing && (fs::read_dir(&place).is_err() || !versions(&place).is_empty())
}

pub(super) fn leaving(app: &App, computer: Computer, open: &OpenFiles) -> Result<Leaving> {
    let versions = versions(&app.place).into_iter();
    let parts = versions.map(|version| format!("app/{}/{version}", app.package));
    let scan = Walk {
        roots: std::slice::from_ref(&app.place),
        only: None,
        mounts: computer.mounts,
        homes: &[],
        open: &open.in_use,
        stop: &AtomicBool::new(false),
        progress: &|_| {},
    }
    .run();
    let all = scan.folders.first().map_or(0, |folder| folder.totals.disk);
    // One other name is in the store of Flatpak, which it cleans too. With more, others use it.
    let shared = scan.links().filter(|(_, link)| link.missing > 1);
    let shared = shared.map(|(_, link)| link.disk).sum();
    let watch = Watch {
        stop: &AtomicBool::new(false),
        on_file: &|| {},
    };
    let in_use = match check_unused(&app.place, open, watch) {
        Err(Reason::InUse(programs)) => programs.into_iter().collect(),
        _ => BTreeSet::new(),
    };
    Ok(Leaving {
        app: app.clone(),
        is_gone: false,
        others: Vec::new(),
        bytes: all.saturating_sub(shared),
        newest: modified(&app.place.join("current")),
        in_use,
        parts: parts.collect(),
    })
}

/// Whether the same app can be there a second time, which then uses the same folder.
pub(super) fn is_elsewhere(app: &App, computer: Computer) -> bool {
    let tool = match app.tool {
        Tool::Flatpak => Tool::FlatpakUser,
        _ => Tool::Flatpak,
    };
    let other = App {
        tool,
        ..app.clone()
    };
    let more = computer.root.join("etc/flatpak/installations.d");
    is_there(&other, computer) || fs::symlink_metadata(more).is_ok()
}

/// What an app keeps in the home, if it is sure that only this one does.
pub(super) fn folder(app: &App, computer: Computer) -> Option<Folder> {
    let path = computer.home.path.join(".var/app").join(&app.package);
    let is_folder = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
    (is_folder && !is_elsewhere(app, computer)).then_some(Folder {
        path,
        is_cache: false,
        is_by_name: false,
    })
}

/// Only Flatpak makes these folders, one for each app that was started.
pub(super) fn left(computer: Computer) -> impl Iterator<Item = App> {
    let ids = names_in(&computer.home.path.join(".var/app")).into_iter();
    ids.filter(|id| is_plain(id)).map(|id| App {
        name: capital(&id),
        tool: Tool::Flatpak,
        package: id,
        version: String::new(),
        names: BTreeSet::new(),
        called: BTreeSet::new(),
        place: PathBuf::new(),
    })
}

/// It asks for the password itself if it needs one. Not with `--noninteractive`: then it can't.
pub(super) fn remove(
    parts: &[String],
    tool: Tool,
    root: &Path,
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    let (option, real) = match tool {
        Tool::FlatpakUser => ("--user", Some("flatpak")),
        _ => ("--system", None),
    };
    let words = ["uninstall", "--assumeyes", option];
    run(&root.join("usr/bin/flatpak"), &words, parts, real, on_start)
}
