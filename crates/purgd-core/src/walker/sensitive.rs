use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::{FileId, id_of};
use crate::platform::{Mount, MountKind, mount_holding};

/// Names of folders with keys, passwords and browser profiles.
const SENSITIVE: &str = ".ssh .gnupg .password-store keyrings kwalletd .mozilla .thunderbird \
    .zen zen .librewolf librewolf google-chrome chromium BraveSoftware microsoft-edge vivaldi \
    opera net.imput.helium";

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

/// The sensitive folders in these homes. By identity, not by path: a folder can
/// be a symlink to another place, or be reached through a bind mount.
pub(super) fn sensitive_folders(homes: &[PathBuf], mounts: &[Mount]) -> HashSet<FileId> {
    let mut found = HashSet::new();
    for base in homes.iter().flat_map(|home| settings_folders(home, mounts)) {
        // Firefox's new folder has a common name, so it counts only among settings.
        let is_config = base.ends_with(".config") || base.ends_with("config");
        let extra = is_config.then_some("mozilla");
        for name in SENSITIVE.split_whitespace().chain(extra) {
            let folder = resolve(&base.join(name), mounts);
            let meta = folder.and_then(|folder| fs::metadata(folder).ok());
            found.extend(meta.map(|meta| id_of(&meta)));
        }
    }
    found
}

/// Where programs keep their settings and data: in the home folder itself, and in
/// the ones that Snap (per revision) and Flatpak give each app.
fn settings_folders(home: &Path, mounts: &[Mount]) -> Vec<PathBuf> {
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
