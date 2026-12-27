use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::catalog::{self, Part};
use crate::platform::{FileId, Mount, MountKind, id_of, mount_holding};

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
    /// The folders that they can be in, and the names to look for there.
    bases: HashMap<FileId, Vec<&'static [OsString]>>,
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
        for home in homes {
            for pattern in catalog::SENSITIVE.iter() {
                let Some((Part::Names(names), base)) = pattern.parts.split_last() else {
                    continue;
                };
                for base in expand(base, home, mounts) {
                    if let Some(id) = id(&base) {
                        found.bases.entry(id).or_default().push(names);
                    }
                    found
                        .folders
                        .extend(names.iter().filter_map(|name| id(&base.join(name))));
                }
            }
        }
        found
    }

    /// Also checks name and place, for a folder that was created after the start.
    pub(super) fn matches(&self, path: &Path, id: FileId, parent: FileId) -> bool {
        let is_name = |name: &OsString| path.file_name() == Some(name);
        self.folders.contains(&id)
            || self
                .bases
                .get(&parent)
                .is_some_and(|names| names.iter().copied().flatten().any(is_name))
            || self
                .homes
                .iter()
                .any(|home| catalog::is_sensitive(path, home))
    }
}

/// The folders in a home that a pattern without `**` stands for.
fn expand(pattern: &[Part], home: &Path, mounts: &[Mount]) -> Vec<PathBuf> {
    let mut folders = vec![home.to_owned()];
    for part in pattern {
        let next = folders.iter().flat_map(|folder| match part {
            Part::Names(names) => names.iter().map(|name| folder.join(name)).collect(),
            _ => children(folder, mounts),
        });
        folders = next.collect();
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
