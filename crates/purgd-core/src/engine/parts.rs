//! Items that can go in parts, such as a folder with one download each.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Found, Group, Item};
use crate::assess::{About, Finding};
use crate::catalog::{Clean, Verdict};
use crate::clean::{self, Seen};
use crate::platform::{id_of, on_disk};

/// One thing right inside an item.
pub struct Part {
    pub name: String,
    /// Why it can't go, in a few words. Then no plan takes it.
    pub cannot_move: Option<&'static str>,
    pub(super) finding: Finding<'static>,
    /// For the user's own files.
    pub(super) seen: Option<Seen>,
}

impl Part {
    pub fn path(&self) -> &Path {
        &self.finding.path
    }

    pub fn bytes(&self) -> u64 {
        self.finding.freed
    }

    pub fn changed(&self) -> i64 {
        self.finding.newest
    }
}

impl Found<'_> {
    /// Largest first. Empty for an item that only goes as a whole. The parts are always all that is
    /// in it, so that without some of them it is clear what stays. Of Downloads, they are all that
    /// isn't an item of its own.
    pub fn parts(&self, item: &Item) -> Vec<Part> {
        let parts = match item.group {
            Group::Yours => self.own_files(item.finding),
            _ => self.parts_of(item.finding),
        };
        let mut parts = parts.unwrap_or_default();
        parts.sort_by(|one, other| one.finding.place().cmp(&other.finding.place()));
        parts
    }

    fn own_files(&self, whole: &Finding) -> Option<Vec<Part>> {
        let Some(About::Folder(at)) = whole.about else {
            return None;
        };
        let folders = (0..).zip(&self.scan.folders);
        let folders = folders.filter(|(_, folder)| folder.parent == Some(at));
        let folders: HashMap<_, _> = folders.map(|(i, folder)| (folder.id, i)).collect();
        let shared = self.shared_with_others(at);
        let entries = fs::read_dir(&whole.path).ok()?.flatten();
        let parts = entries.filter_map(|entry| {
            let (path, meta) = (entry.path(), entry.metadata().ok()?);
            // A link takes no space, and what it leads to is somewhere else.
            if !meta.is_file() && !meta.is_dir() {
                return None;
            }
            let findings = self.assessment.findings.iter();
            let findings = findings.filter(|finding| finding.path.starts_with(&path));
            let (here, inside): (Vec<_>, Vec<_>) = findings.partition(|f| f.path == path);
            if here.iter().any(|finding| !finding.verdict.stays()) {
                return None;
            }
            let id = id_of(&meta);
            let folder = folders.get(&id).copied();
            let (bytes, newest) = match folder {
                Some(i) => {
                    let totals = self.scan.folders[i as usize].totals;
                    (totals.disk, totals.newest)
                }
                None if meta.is_dir() => (0, meta.mtime()),
                None => (on_disk(&meta), meta.mtime()),
            };
            let less = match folder {
                Some(i) => shared.get(&i).copied().unwrap_or(0),
                None if meta.is_file() && meta.nlink() > 1 => bytes,
                None => 0,
            };
            let less = less + inside.iter().map(|finding| finding.freed).sum::<u64>();

            let mut about = whole.entry.clone().into_owned();
            let name = entry.file_name().to_string_lossy().into_owned();
            about.name = format!("{name} from {}", whole.entry.name);
            about.clean = Clean::Trash;
            let looks = clean::seen(&path).ok();
            let is_unread = looks.is_none()
                || meta.is_dir() && folder.is_none()
                || meta.is_file() && clean::open_quietly(&path).is_err()
                || self
                    .scan
                    .unreadable
                    .iter()
                    .any(|other| other.starts_with(&path));
            let has_to_stay = here.iter().chain(&inside).any(|f| f.verdict.stays())
                || self.engine.catalog.keeps(&path, &about);
            let cannot_move = if has_to_stay && meta.is_file() {
                Some("it has to stay")
            } else if has_to_stay {
                Some("something in it has to stay")
            } else if !inside.is_empty() {
                Some("something in it is listed on its own")
            } else if is_unread {
                Some("purgd can't read all of it")
            } else {
                None
            };
            let new = Finding::new(
                whole.source,
                Cow::Owned(about),
                path,
                id,
                bytes.saturating_sub(less),
                newest,
            );
            let finding = Finding {
                verdict: Verdict::Review,
                clean: cannot_move.is_none().then_some(Clean::Trash),
                reason: cannot_move.map(|why| format!("Can't be moved: {why}.")),
                ..new
            };
            Some(Part {
                name,
                cannot_move,
                finding,
                seen: looks,
            })
        });
        Some(parts.collect())
    }

    /// For each folder right inside this one: the space of files that also have names outside of
    /// it. It isn't free again if only that folder goes.
    fn shared_with_others(&self, at: u32) -> HashMap<u32, u64> {
        // For each folder, the one right inside that it is in.
        let mut tops: Vec<Option<u32>> = Vec::with_capacity(self.scan.folders.len());
        for (i, folder) in (0..).zip(&self.scan.folders) {
            tops.push(match folder.parent {
                Some(parent) if parent == at => Some(i),
                parent => parent.and_then(|parent| tops[parent as usize]),
            });
        }
        let mut shared = HashMap::new();
        for (_, link) in self.scan.links() {
            let mut names = self.scan.folders_of(link).map(|i| tops[i as usize]);
            // It counts in the first.
            if let Some(Some(top)) = names.next()
                && (link.missing > 0 || names.any(|name| name != Some(top)))
            {
                *shared.entry(top).or_default() += link.disk;
            }
        }
        shared
    }

    fn parts_of(&self, whole: &Finding) -> Option<Vec<Part>> {
        let Some(About::Folder(at)) = whole.about else {
            return None;
        };
        let mut others = self.assessment.findings.iter();
        let has_inner = others.any(|f| f.path != whole.path && f.path.starts_with(&whole.path));
        let is_whole = whole.clean == Some(Clean::Trash) && !whole.size_incomplete;
        if whole.entry.parts.is_none() || !is_whole || has_inner || self.shares_files(at) {
            return None;
        }
        let folders = self.scan.folders.iter();
        let folders = folders.filter(|folder| folder.parent == Some(at));
        let folders: HashMap<_, _> = folders.map(|folder| (folder.id, folder.totals)).collect();
        let parts = fs::read_dir(&whole.path).ok()?.map(|entry| {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            let id = id_of(&meta);
            let (bytes, newest) = match folders.get(&id) {
                Some(totals) => (totals.disk, totals.newest),
                None if meta.is_file() => (on_disk(&meta), meta.mtime()),
                None => return None,
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut about = whole.entry.clone().into_owned();
            about.name = format!("{name} from {}", whole.entry.name);
            let finding = Finding {
                verdict: whole.verdict,
                ..Finding::new(
                    whole.source,
                    Cow::Owned(about),
                    entry.path(),
                    id,
                    bytes,
                    newest,
                )
            };
            Some(Part {
                name,
                cannot_move: None,
                finding,
                seen: None,
            })
        });
        parts.collect()
    }

    /// Whether a file in this folder has another name. Then one part alone can free less than its
    /// size.
    fn shares_files(&self, at: u32) -> bool {
        let mut is_in: Vec<bool> = Vec::with_capacity(self.scan.folders.len());
        for (i, folder) in (0..).zip(&self.scan.folders) {
            let is_inside = folder.parent.is_some_and(|parent| is_in[parent as usize]);
            is_in.push(i == at || is_inside);
        }
        let mut links = self.scan.links();
        links.any(|(_, link)| {
            let mut folders = self.scan.folders_of(link);
            folders.any(|folder| is_in[folder as usize])
        })
    }
}
