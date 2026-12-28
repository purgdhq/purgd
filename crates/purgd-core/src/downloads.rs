//! Old installers right in the Downloads folder. These are the user's own files, so what isn't
//! certain is left out, and nothing is offered without a look.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Entry, is_like};
use crate::clean::open_quietly;
use crate::leftovers::Places;
use crate::platform::{OpenFiles, id_of};

/// Next to a download that isn't complete yet.
const UNFINISHED: [&str; 3] = [".part", ".crdownload", ".aria2"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Downloads {
    /// Files and folders in the top folder of what a program keeps the same on several computers.
    synced_with: Vec<String>,
    /// Names of such folders, if the program leaves nothing in them.
    synced_names: Vec<String>,
    installer: Vec<Installer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Installer {
    types: Vec<FileType>,
    /// It can be the app itself, which people keep and start here.
    #[serde(default)]
    is_app: bool,
    entry: Entry,
}

/// A name can say anything, so the file must have these bytes too.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileType {
    ending: String,
    /// Less than 0 counts from the end.
    at: i64,
    bytes: Vec<u8>,
}

/// Adds them to the findings, and takes their size off the Downloads folder.
pub fn add_old_installers(
    places: &Places,
    catalog: &Catalog,
    open: &OpenFiles,
    now: i64,
    findings: &mut Vec<Finding>,
) {
    let home = &places.home.path;
    let is_downloads = |found: &Finding| {
        // Never true for a rule of the user.
        found.entry.is_downloads() && found.path.starts_with(home)
    };
    let Some(outer) = findings.iter().position(is_downloads) else {
        return;
    };
    let (folder, id) = (findings[outer].path.clone(), findings[outer].id);
    let is_same = |meta: &Metadata| meta.is_dir() && id_of(meta) == id;
    let owner = match fs::symlink_metadata(&folder) {
        Ok(meta) if is_same(&meta) => meta.uid(),
        _ => return,
    };
    let Ok(names) = names_in(&folder) else {
        return;
    };
    if is_synced(&folder, home) {
        return;
    }
    let mounted = mounted_images(places.root);
    let menus = LazyCell::new(|| menu_entries(places));
    for name in &names {
        let path = folder.join(name);
        let Some((meta, installer)) = installer(&path, name) else {
            continue;
        };
        let entry = &installer.entry;
        // Some downloads get the date they had on the server, so when it arrived counts too.
        let newest = meta.mtime().max(meta.ctime());
        let is_old = entry
            .older_than_days
            .is_some_and(|days| now - newest >= i64::from(days) * 24 * 60 * 60);
        let is_unfinished = UNFINISHED.iter().any(|end| {
            let mut other = name.clone();
            other.push(end);
            names.contains(&other)
        });
        let is_known = catalog
            .find(&path)
            .is_some_and(|found| found.entry.is_downloads());
        let is_in_use = open.in_use.contains_key(&id_of(&meta)) || mounted.contains(name);
        let is_own = meta.uid() == owner && meta.nlink() == 1;
        let may_be_used = || {
            let can_start = meta.mode() & 0o111 != 0;
            can_start || menus.as_ref().is_none_or(|menus| is_named(name, menus))
        };
        let is_safe_to_ask = is_old && is_known && is_own && !is_unfinished && !is_in_use;
        if !is_safe_to_ask || installer.is_app && may_be_used() {
            continue;
        }
        let size = meta.blocks() * 512;
        findings[outer].freed = findings[outer].freed.saturating_sub(size);
        findings.push(Finding {
            about: None,
            path,
            id: id_of(&meta),
            source: Source::Download,
            verdict: entry.verdict(),
            clean: Some(entry.clean),
            entry: Cow::Borrowed(entry),
            reason: None,
            freed: size,
            newest,
            shared: 0,
            size_incomplete: false,
            outer: Some(outer),
            holds_protected: false,
            in_use: BTreeSet::new(),
        });
    }
}

fn names_in(folder: &Path) -> io::Result<BTreeSet<OsString>> {
    let entries = fs::read_dir(folder)?;
    entries.map(|entry| Ok(entry?.file_name())).collect()
}

/// `None` if the name and what is in the file don't agree.
fn installer(path: &Path, name: &OsStr) -> Option<(Metadata, &'static Installer)> {
    let name = name.to_str()?.to_lowercase();
    let mut installers = BUILT_IN.downloads.installer.iter();
    let has_ending = |file_type: &&FileType| name.ends_with(&file_type.ending);
    let installer = installers.find(|one| one.types.iter().any(|t| has_ending(&t)))?;
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = open_quietly(path).ok()?;
    let meta = file.metadata().ok().filter(Metadata::is_file)?;
    let has_bytes = |file_type: &FileType| {
        let from_end = || meta.len().checked_add_signed(file_type.at);
        let at = u64::try_from(file_type.at).ok().or_else(from_end);
        let mut bytes = vec![0; file_type.bytes.len()];
        let is_read = at.is_some_and(|at| file.read_exact_at(&mut bytes, at).is_ok());
        is_read && bytes == file_type.bytes
    };
    let is_real = installer.types.iter().filter(has_ending).any(has_bytes);
    is_real.then_some((meta, installer))
}

/// Moving a file out of such a folder removes it on the other computers too.
fn is_synced(folder: &Path, home: &Path) -> bool {
    let Downloads {
        synced_with,
        synced_names,
        ..
    } = &BUILT_IN.downloads;
    let around = folder.ancestors().take_while(|path| path.starts_with(home));
    around.into_iter().any(|path| {
        let has_name = path.file_name().is_some_and(|name| {
            path != home && synced_names.iter().any(|synced| name == &**synced)
        });
        let marks = |name: &OsString| {
            let name = name.to_string_lossy();
            synced_with.iter().any(|mark| match mark.contains('*') {
                true => is_like(&name, mark),
                false => name == *mark,
            })
        };
        has_name || names_in(path).map_or(true, |names| names.iter().any(marks))
    })
}

/// Names of files that are mounted as a disk, which no program has open.
fn mounted_images(root: &Path) -> HashSet<OsString> {
    let disks = fs::read_dir(root.join("sys/block")).into_iter().flatten();
    let files = disks.flatten().filter_map(|disk| {
        let file = fs::read_to_string(disk.path().join("loop/backing_file")).ok()?;
        Some(
            PathBuf::from(file.trim_end_matches('\n'))
                .file_name()?
                .to_owned(),
        )
    });
    files.collect()
}

/// What starts from a menu or when the user signs in. `None` if some of it can't be read.
fn menu_entries(places: &Places) -> Option<Vec<String>> {
    let folders = [
        places.home.data().join("applications"),
        places.home.config().join("autostart"),
        places.root.join("usr/share/applications"),
        places.root.join("usr/local/share/applications"),
        places.root.join("etc/xdg/autostart"),
    ];
    let mut texts = Vec::new();
    for folder in folders {
        let names = match names_in(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            names => names.ok()?,
        };
        for path in names.iter().map(|name| folder.join(name)) {
            let is_entry = path.extension().is_some_and(|end| end == "desktop");
            // Many are links, also to what is gone. A pipe must not block.
            if is_entry && fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
                texts.push(String::from_utf8_lossy(&fs::read(&path).ok()?).into_owned());
            }
        }
    }
    Some(texts)
}

/// Whichever way the entry writes the name.
fn is_named(name: &OsStr, menus: &[String]) -> bool {
    let name = name.to_string_lossy().replace('\\', "");
    menus.iter().any(|text| {
        let text = text.replace("\\s", " ").replace("%%", "%");
        text.replace('\\', "").contains(&name)
    })
}
