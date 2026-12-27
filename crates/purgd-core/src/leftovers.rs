//! What do other programs leave behind? Older versions that they keep and nothing uses
//! any more. Moving those to the Trash would break the program that manages them, so
//! purgd only names the command that removes them.
//!
//! Everything is read from the disk, and no command is run.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, capital};
use crate::platform::{FileId, Home, Mount, OpenFiles, device_number, id_of};
use crate::walker::Scan;

/// Where to look.
pub struct Places<'a> {
    /// `/`, except in tests.
    pub root: &'a Path,
    pub homes: &'a [Home],
    pub mounts: &'a [Mount],
}

/// Snap versions older than the one in use. snapd keeps them to go back to.
pub fn old_snaps(
    places: &Places,
    scan: &Scan,
    catalog: &Catalog,
    open: &OpenFiles,
) -> Vec<Finding<'static>> {
    let files = fs::read_dir(places.root.join("var/lib/snapd/snaps"));
    let old = files.into_iter().flatten().flatten().filter_map(|file| {
        let name = file.file_name();
        let (name, revision) = name.to_str()?.strip_suffix(".snap")?.rsplit_once('_')?;
        let mounted = places.active_folder(name, revision)?;
        let meta = file.metadata().ok().filter(|meta| meta.is_file())?;
        if places.is_in_use(&mounted, open) {
            return None;
        }
        // Removing a version also removes the data that was saved with it.
        let homes = places.homes.iter().map(|home| home.path.join("snap"));
        let data = homes.chain([places.root.join("var/snap")]);
        let data: HashSet<_> = data.map(|base| base.join(name).join(revision)).collect();
        if data.iter().any(|folder| catalog.user_keeps(folder)) {
            return None;
        }
        let (data, newest) = size_of(&data, scan)?;
        let fill = |text: &str| {
            let text = text.replace("<App>", &capital(name));
            text.replace("<name>", name).replace("<revision>", revision)
        };
        let mut entry = BUILT_IN.leftover.snap.clone();
        entry.name = fill(&entry.name);
        entry.what = fill(&entry.what);
        entry.tool_command = entry.tool_command.as_deref().map(fill);
        Some(Finding {
            about: None,
            path: file.path(),
            id: id_of(&meta),
            source: Source::Leftover,
            verdict: entry.verdict(),
            clean: Some(entry.clean),
            entry: Cow::Owned(entry),
            reason: None,
            freed: meta.blocks() * 512 + data,
            files: 1,
            newest: newest.max(meta.mtime()),
            shared: 0,
            size_incomplete: false,
            outer: None,
            user_override: false,
            holds_protected: false,
            in_use: open.in_use.get(&id_of(&meta)).cloned().unwrap_or_default(),
        })
    });
    old.collect()
}

impl Places<'_> {
    /// Where a snap version is mounted, if a newer one is active. `None` if that isn't
    /// clear: the snap is turned off, the user went back to an older version, or
    /// versions can't be compared.
    fn active_folder(&self, name: &str, revision: &str) -> Option<PathBuf> {
        let number = |text: &str| {
            let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
            text.parse::<u32>().ok().filter(|_| is_number)
        };
        // The computer can start from an older kernel snap.
        if !is_plain(name) || name.ends_with("-kernel") {
            return None;
        }
        let bases = ["snap", "var/lib/snapd/snap"];
        let mut folders = bases
            .map(|base| self.root.join(base).join(name))
            .into_iter();
        let (folder, active) = folders.find_map(|folder| {
            let active = fs::read_link(folder.join("current")).ok()?;
            Some((folder, number(active.to_str()?)?))
        })?;
        (number(revision)? < active).then(|| folder.join(revision))
    }

    /// Whether a program has files open from what is mounted there.
    fn is_in_use(&self, mount_point: &Path, open: &OpenFiles) -> bool {
        let mut mounts = self.mounts.iter();
        let mount = mounts.find(|mount| mount.mount_point == mount_point);
        let device = mount.map(|mount| device_number(mount.device));
        open.in_use.keys().any(|(on, _)| Some(*on) == device)
    }
}

/// These go into a command that people paste, so there is nothing in them that a shell
/// could read as something else.
fn is_plain(name: &str) -> bool {
    let is_fine = |c: char| c.is_ascii_alphanumeric() || "._+-~".contains(c);
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(is_fine)
}

/// The size of these folders, as far as they could be read, and when they last changed.
/// `None` if there is private data in them.
fn size_of(folders: &HashSet<PathBuf>, scan: &Scan) -> Option<(u64, i64)> {
    let metas = folders
        .iter()
        .filter_map(|path| fs::symlink_metadata(path).ok());
    let ids: HashSet<FileId> = metas
        .filter(|meta| meta.is_dir())
        .map(|m| id_of(&m))
        .collect();
    let (mut size, mut newest) = (0, 0);
    if ids.is_empty() {
        return Some((size, newest));
    }
    // Parents come first.
    let mut inside = vec![false; scan.folders.len()];
    for (i, folder) in scan.folders.iter().enumerate() {
        let is_top = ids.contains(&folder.id);
        inside[i] = is_top || folder.parent.is_some_and(|parent| inside[parent as usize]);
        if inside[i] && folder.sensitive {
            return None;
        }
        if is_top {
            size += folder.totals.disk;
            newest = newest.max(folder.totals.newest);
        }
    }
    Some((size, newest))
}
