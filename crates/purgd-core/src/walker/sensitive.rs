use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::platform::{FileId, Mount, MountKind, id_of, mount_holding};

/// Names of folders with keys, passwords and browser profiles.
const SENSITIVE: &str = ".ssh .gnupg .password-store keyrings kwalletd .mozilla .thunderbird \
    .zen zen .librewolf librewolf .waterfox .floorp epiphany google-chrome google-chrome-beta \
    google-chrome-unstable chromium BraveSoftware microsoft-edge microsoft-edge-beta \
    microsoft-edge-dev vivaldi vivaldi-snapshot opera opera-beta opera-developer \
    net.imput.helium";

/// The home folders on this machine: those in `/etc/passwd`, every folder in
/// `/home`, which can have users that passwd doesn't list, and `/root`.
pub fn user_homes(mounts: &[Mount]) -> Vec<PathBuf> {
    let passwd = fs::read("/etc/passwd").unwrap_or_default();
    let passwd = String::from_utf8_lossy(&passwd);
    let listed = passwd.lines().filter_map(|line| line.split(':').nth(5));
    let mut homes = children(Path::new("/home"), mounts);
    homes.push("/root".into());
    homes.extend(listed.map(PathBuf::from));
    homes
}

/// Finds sensitive folders.
pub(super) struct Sensitive {
    homes: Vec<PathBuf>,
    /// Those there were at the start. By identity, not by path: a folder can be a
    /// symlink to another place, or be reached through a bind mount.
    pub(super) folders: HashSet<FileId>,
    /// The folders that they can be in, and whether each is for settings.
    bases: HashMap<FileId, bool>,
}

impl Sensitive {
    pub(super) fn new(homes: &[PathBuf], mounts: &[Mount]) -> Self {
        let id = |path: &Path| fs::metadata(resolve(path, mounts)?).ok().map(|m| id_of(&m));
        let resolved = homes.iter().filter_map(|home| resolve(home, mounts));
        let mut found = Self {
            homes: resolved.collect(),
            folders: HashSet::new(),
            bases: HashMap::new(),
        };
        for base in homes.iter().flat_map(|home| base_folders(home, mounts)) {
            let is_config = base.ends_with(".config") || base.ends_with("config");
            found.bases.extend(id(&base).map(|id| (id, is_config)));
            let extra = is_config.then_some("mozilla");
            for name in SENSITIVE.split_whitespace().chain(extra) {
                found.folders.extend(id(&base.join(name)));
            }
        }
        found
    }

    /// Also checks name and place, for a folder that was created after the start.
    pub(super) fn matches(&self, path: &Path, id: FileId, parent: FileId) -> bool {
        let (Some(name), Some(base)) = (path.file_name(), path.parent()) else {
            return false;
        };
        let is_listed = SENSITIVE.split_whitespace().any(|listed| name == listed);
        // Firefox's new folder has a common name, so it counts only among settings.
        let counts = |is_config: bool| is_listed || is_config && name == "mozilla";
        let in_home = |home: &PathBuf| base_kind(base.strip_prefix(home).ok()?);
        self.folders.contains(&id)
            || self
                .bases
                .get(&parent)
                .is_some_and(|&is_config| counts(is_config))
            || (is_listed || name == "mozilla") && self.homes.iter().filter_map(in_home).any(counts)
    }
}

/// Whether a folder, given by its path inside a home, is one of [`base_folders`],
/// and then whether it is for settings.
fn base_kind(folder: &Path) -> Option<bool> {
    let parts = folder.iter().map(|part| part.to_str().unwrap_or("?"));
    let parts: Vec<_> = parts.collect();
    let inside = match &parts[..] {
        [".var", "app", _, "config"] => return Some(true),
        [".var", "app", _, "data"] => return Some(false),
        ["snap", _, _, inside @ ..] | [".var", "app", _, inside @ ..] => inside,
        inside => inside,
    };
    match inside {
        [".config"] => Some(true),
        [] | [".local", "share"] => Some(false),
        _ => None,
    }
}

/// Where programs keep their settings and data: in the home folder itself, and in
/// the ones that Snap (per revision) and Flatpak give each app.
fn base_folders(home: &Path, mounts: &[Mount]) -> Vec<PathBuf> {
    let snaps = children(&home.join("snap"), mounts);
    let revisions = snaps.iter().flat_map(|snap| children(snap, mounts));
    let flatpaks = children(&home.join(".var/app"), mounts);
    let mut folders = Vec::new();
    for app in &flatpaks {
        folders.extend([app.join("config"), app.join("data")]);
    }
    for place in revisions.chain(flatpaks).chain([home.to_owned()]) {
        folders.extend([place.join(".config"), place.join(".local/share"), place]);
    }
    folders
}

fn children(folder: &Path, mounts: &[Mount]) -> Vec<PathBuf> {
    let entries = resolve(folder, mounts).and_then(|folder| fs::read_dir(folder).ok());
    let entries = entries.into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

/// Resolves symlinks one step at a time. `None` if the path leads to a network
/// mount: those are never walked, and touching a dead server would hang.
fn resolve(path: &Path, mounts: &[Mount]) -> Option<PathBuf> {
    let parts = |path: &Path| Vec::from_iter(path.iter().rev().map(OsString::from));
    let mut left = parts(path);
    let mut done = PathBuf::new();
    // Links can go in circles; no real path takes this many steps.
    for _ in 0..1000 {
        let Some(part) = left.pop() else {
            return Some(done);
        };
        if part == ".." {
            done.pop();
            continue;
        }
        let next = done.join(part);
        if mount_holding(mounts, &next).is_some_and(|m| m.kind == MountKind::Network) {
            return None;
        }
        match fs::read_link(&next) {
            Ok(target) => left.extend(parts(&target)),
            Err(_) => done = next,
        }
    }
    None
}
