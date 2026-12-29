//! Items that can go in parts, such as a folder with one download each.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Found, Item};
use crate::assess::{About, Finding};
use crate::catalog::Clean;
use crate::platform::{id_of, on_disk};

/// One thing right inside an item.
pub struct Part {
    pub name: String,
    pub(super) finding: Finding<'static>,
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
    /// in it, so that without some of them it is clear what stays.
    pub fn parts(&self, item: &Item) -> Vec<Part> {
        self.parts_of(item.finding).unwrap_or_default()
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
            Some(Part { name, finding })
        });
        let mut parts = parts.collect::<Option<Vec<_>>>()?;
        parts.sort_by(|one, other| one.finding.place().cmp(&other.finding.place()));
        Some(parts)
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
