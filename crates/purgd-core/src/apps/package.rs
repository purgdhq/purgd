//! What the packages of apt, dnf and pacman have in common.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, fs};

use super::{App, Entry, Installed, Leaving, Result, Tool, program_name};
use crate::failure::Failure;
use crate::platform::{OpenFiles, id_of};

const MENU: &str = "/usr/share/applications/";
/// For a tool to answer, with what is installed on a slow disk.
pub(super) const MOST_TIME: Duration = Duration::from_secs(60);

/// A package that would go.
pub(super) struct Part {
    pub name: String,
    pub bytes: u64,
    /// All that it brought, as whole paths.
    pub paths: Vec<String>,
    /// Why its tool wants it to stay.
    pub stays: Option<&'static str>,
}

fn on_disk(root: &Path, path: &str) -> PathBuf {
    root.join(path.trim_start_matches('/'))
}

/// What a package with these paths has in the menu.
pub(super) fn entries(paths: &[&str], root: &Path) -> Vec<(PathBuf, Entry)> {
    let entries = paths.iter().filter(|path| {
        let name = path.strip_prefix(MENU);
        name.is_some_and(|name| name.ends_with(".desktop") && !name.contains('/'))
    });
    let entries = entries.filter_map(|path| {
        let place = on_disk(root, path);
        let mut entry = Entry::read(&place)?;
        // Not an interpreter such as python3, which is of another package.
        let program = &entry.program;
        let is_own = match program.starts_with('/') {
            true => paths.contains(&&**program),
            false => {
                let end = format!("/bin/{program}");
                let game = format!("/games/{program}");
                let is_it = |path: &&str| path.ends_with(&end) || path.ends_with(&game);
                !program.is_empty() && paths.iter().any(is_it)
            }
        };
        entry.names.extend(program_name(program).filter(|_| is_own));
        Some((place, entry))
    });
    entries.collect()
}

impl Installed {
    pub(super) fn add_package<'e>(
        &mut self,
        tool: Tool,
        package: &str,
        version: &str,
        entries: impl IntoIterator<Item = &'e (PathBuf, Entry)>,
    ) {
        let mut app = App {
            name: String::new(),
            tool,
            package: package.to_owned(),
            version: version.to_owned(),
            names: [package.to_lowercase()].into(),
            called: BTreeSet::new(),
            place: PathBuf::new(),
        };
        let owner = app.id();
        self.own(app.names.clone(), &owner);
        for (place, entry) in entries {
            let mut names = entry.names.clone();
            names.insert(package.to_lowercase());
            self.own(names.clone(), &owner);
            if !entry.is_hidden {
                app.name.clone_from(&entry.name);
                app.called = entry.called.union(&names).cloned().collect();
                app.names = names;
                app.place.clone_from(place);
                self.apps.push(app.clone());
            }
        }
    }
}

/// Why nobody should remove a package with these paths now.
fn has_to_stay(paths: &[String], root: &Path) -> Option<&'static str> {
    let release = fs::read_to_string(root.join("proc/sys/kernel/osrelease")).unwrap_or_default();
    let release = release.trim();
    let kernels = [
        format!("/boot/vmlinuz-{release}"),
        format!("/usr/lib/modules/{release}/vmlinuz"),
        format!("/lib/modules/{release}/vmlinuz"),
    ];
    let itself = env::current_exe().unwrap_or_default();
    let is_session = |path: &String| {
        let folders = ["/usr/share/wayland-sessions/", "/usr/share/xsessions/"];
        folders.iter().any(|folder| path.starts_with(folder))
    };
    if paths.iter().any(is_session) {
        Some("is your desktop")
    } else if paths.iter().any(|path| kernels.contains(path)) {
        Some("is the Linux that runs now")
    } else if paths.iter().any(|path| Path::new(path) == itself) {
        Some("is purgd itself")
    } else {
        None
    }
}

/// An app that takes these `parts` along. `names` are what the tool calls them. It has no `newest`
/// and no `parts` yet.
pub(super) fn leaving(
    app: &App,
    parts: Vec<Part>,
    names: Vec<String>,
    (installed, root, open): (&Installed, &Path, &OpenFiles),
    counted: &mut BTreeSet<String>,
) -> Result<Leaving> {
    let App { name, package, .. } = app;
    let (mut bytes, mut in_use) = (0, BTreeSet::new());
    for part in &parts {
        let other = &part.name;
        if let Some(why) = part.stays.or_else(|| has_to_stay(&part.paths, root)) {
            let error = match other == package {
                true => format!("{name} can't be removed: it {why}."),
                false => format!("{name} can't be removed: {other} would go too, and it {why}."),
            };
            return Err(Failure::new(error, ""));
        }
        if counted.insert(other.clone()) {
            bytes += part.bytes;
        }
        for path in &part.paths {
            // Other packages have the same folders.
            if let Ok(meta) = fs::symlink_metadata(on_disk(root, path))
                && !meta.is_dir()
                && let Some(programs) = open.in_use.get(&id_of(&meta))
            {
                in_use.extend(programs.iter().cloned());
            }
        }
    }
    super::can_ask(app, root)?;
    let is_part = |other: &str| parts.iter().any(|part| part.name == other);
    let more = installed.apps.iter();
    let more = more.filter(|other| other.tool == app.tool && is_part(&other.package));
    let more = more.map(|other| &other.name).filter(|other| *other != name);
    let others = names.iter().filter(|part| name_of(part) != package);
    let others: BTreeSet<_> = others.chain(more).cloned().collect();
    Ok(Leaving {
        app: app.clone(),
        is_gone: false,
        others: others.into_iter().collect(),
        data: None,
        has_other_people: false,
        bytes,
        newest: 0,
        in_use,
        parts: Vec::new(),
    })
}

/// If its tool doesn't say what else would go.
pub(super) fn unclear(app: &App, next: &str) -> Failure {
    let (tool, name) = (app.tool.name(), &app.name);
    let error = format!("{tool} can't say what goes with {name}, so nothing was removed.");
    Failure::with_command(error, next, app.tool.command(&app.package))
}

/// Without the architecture, which apt adds if it isn't the usual one.
pub(super) fn name_of(part: &str) -> &str {
    part.split(':').next().unwrap_or_default()
}

/// Whether these names can't be mistaken for anything else.
pub(super) fn are_plain(names: &[String]) -> bool {
    let is_fine = |c: char| c.is_ascii_alphanumeric() || "+-._:@~^".contains(c);
    names.iter().all(|name| {
        name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(is_fine)
    })
}
