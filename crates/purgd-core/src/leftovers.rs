//! Moving these to the Trash would break the program that manages them, so only its own command can
//! remove them. Here they are only found.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::makedev;

use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Clean, Entry, capital};
use crate::platform::{FileId, Home, Mount, OpenFiles, entries, id_of, on_disk};
use crate::walker::Scan;

pub(crate) mod flatpak;
mod kernels;
pub(crate) mod replaced;
mod system;
pub(crate) mod versions;
pub(crate) use flatpak::name_apps;
pub use flatpak::unused_runtimes;
pub use kernels::old_kernels;
pub(crate) use system::{SNAPD, all as of_the_system, places_of};

pub struct Places<'a> {
    pub root: &'a Path,
    /// Of the user who runs purgd.
    pub home: &'a Home,
    /// Of all users, also this one.
    pub homes: &'a [Home],
    pub mounts: &'a [Mount],
}

/// snapd keeps them to go back to.
pub fn old_snaps(
    places: &Places,
    scan: &Scan,
    catalog: &Catalog,
    open: &OpenFiles,
) -> Vec<Finding<'static>> {
    let files = entries(&places.root.join("var/lib/snapd/snaps"));
    let old = files.filter_map(|file| {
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
        let app = capital(name);
        let texts = [("<App>", &*app)];
        let entry = filled(&BUILT_IN.leftover.snap, &texts);
        let folders = data;
        let data = Inside::of(&folders, scan)?;
        let (id, size) = (id_of(&meta), on_disk(&meta) + data.disk);
        let mut found = finding(entry, file.path(), id, size, data.newest.max(meta.mtime()));
        found.parts = vec![name.to_owned(), revision.to_owned()];
        found.elsewhere = folders.into_iter().collect();
        found.in_use = open.in_use.get(&id).cloned().unwrap_or_default();
        Some(found)
    });
    old.collect()
}

impl Places<'_> {
    /// `None` if that isn't clear: the snap is turned off, the user went back to an older version,
    /// or versions can't be compared.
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

    fn is_in_use(&self, mount_point: &Path, open: &OpenFiles) -> bool {
        let mut mounts = self.mounts.iter();
        let mount = mounts.find(|mount| mount.mount_point == mount_point);
        let device = mount.map(|mount| makedev(mount.device.0, mount.device.1));
        open.in_use.keys().any(|(on, _)| Some(*on) == device)
    }
}

/// These are told to a tool, which must not read them as something else.
pub(crate) fn is_plain(name: &str) -> bool {
    let is_fine = |c: char| c.is_ascii_alphanumeric() || "._+-~".contains(c);
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(is_fine)
}

pub(crate) fn filled(entry: &Entry, texts: &[(&str, &str)]) -> Entry {
    let fill = |text: &str| {
        let texts = texts.iter();
        texts.fold(text.to_owned(), |text, (name, value)| {
            text.replace(name, value)
        })
    };
    let mut entry = entry.clone();
    entry.name = fill(&entry.name);
    entry.what = fill(&entry.what);
    entry.if_removed = fill(&entry.if_removed);
    entry.condition = entry.condition.as_deref().map(fill);
    entry.tool_command = entry.tool_command.as_deref().map(fill);
    entry
}

/// Locks what can't be removed here, as its tool is missing or nothing can ask for the password.
pub(crate) fn lock(findings: &mut [Finding], root: &Path) {
    for finding in findings {
        if let Clean::System(system) = finding.entry.clean
            && let Some(why) = system.why_not(root)
        {
            (finding.clean, finding.reason) = (None, Some(why.error));
        }
    }
}

fn finding(entry: Entry, path: PathBuf, id: FileId, freed: u64, newest: i64) -> Finding<'static> {
    Finding::new(Source::Leftover, Cow::Owned(entry), path, id, freed, newest)
}

struct Inside {
    /// For each folder of the scan.
    folders: Vec<bool>,
    disk: u64,
    newest: i64,
}

impl Inside {
    /// Only what could be read is counted. `None` if there is private data in them.
    fn of(paths: &HashSet<PathBuf>, scan: &Scan) -> Option<Self> {
        let metas = paths
            .iter()
            .filter_map(|path| fs::symlink_metadata(path).ok());
        let folders = metas.filter(|meta| meta.is_dir());
        let ids: HashSet<FileId> = folders.map(|meta| id_of(&meta)).collect();
        let (mut disk, mut newest) = (0, 0);
        // Parents come first.
        let mut folders = vec![false; scan.folders.len()];
        for (i, folder) in scan.folders.iter().enumerate() {
            let is_top = ids.contains(&folder.id);
            folders[i] = is_top || folder.parent.is_some_and(|parent| folders[parent as usize]);
            if folders[i] && folder.sensitive {
                return None;
            }
            if is_top {
                disk += folder.totals.disk;
                newest = newest.max(folder.totals.newest);
            }
        }
        Some(Self {
            folders,
            disk,
            newest,
        })
    }

    /// Without files that have a name anywhere else, except in the store.
    fn alone_with(&self, store: &Self, scan: &Scan) -> u64 {
        let (mut more, mut less) = (0, 0);
        for (_, link) in scan.links() {
            let names: Vec<_> = scan
                .folders_of(link)
                .map(|folder| folder as usize)
                .collect();
            // It is in the total of the folder with the first name.
            less += if self.folders[names[0]] { link.disk } else { 0 };
            let is_here = names.iter().any(|name| self.folders[*name]);
            let is_only_here = names
                .iter()
                .all(|name| self.folders[*name] || store.folders[*name]);
            if is_here && is_only_here && link.missing == 0 {
                more += link.disk;
            }
        }
        (self.disk + more).saturating_sub(less)
    }
}
