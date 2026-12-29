//! Old installers and possible copies, right in the Downloads folder. These are the user's own
//! files, so what isn't certain is left out, and nothing is offered without a look.

pub(crate) mod copies;
mod packages;

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::Deserialize;

use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Entry, is_like};
use crate::clean::open_quietly;
use crate::dpkg::Status;
use crate::leftovers::Places;
use crate::platform::{FileId, OpenFiles, id_of, on_disk};
use crate::walker::{DAY, Scan};
use copies::Copies;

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
    /// What it is once every byte was compared.
    pub exact_copy: String,
    copy: Entry,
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

/// A file right in the Downloads folder that nothing speaks against.
struct Download {
    path: PathBuf,
    name: OsString,
    meta: Metadata,
}

impl Download {
    /// Some downloads get the date they had on the server, so when it arrived counts too.
    fn newest(&self) -> i64 {
        self.meta.mtime().max(self.meta.ctime())
    }

    fn finding(&self, entry: Cow<'static, Entry>) -> Finding<'static> {
        let (path, id, size) = (self.path.clone(), id_of(&self.meta), on_disk(&self.meta));
        Finding::new(Source::Download, entry, path, id, size, self.newest())
    }
}

pub(crate) struct Search<'a> {
    pub places: &'a Places<'a>,
    pub scan: &'a Scan,
    pub catalog: &'a Catalog,
    pub open: &'a OpenFiles,
    pub dpkg: &'a Status,
    pub now: i64,
    pub stop: &'a AtomicBool,
}

/// Downloads that may be an old installer or a copy, but purgd couldn't tell.
#[derive(Default)]
pub(crate) struct LeftOut {
    pub not_compared: BTreeSet<PathBuf>,
    pub in_use: BTreeMap<PathBuf, InUse>,
}

pub(crate) enum InUse {
    Programs(BTreeSet<String>),
    /// As a disk, such as a system image.
    Mounted,
}

/// Adds old installers and possible copies to the findings, and takes their size off the Downloads
/// folder.
pub(crate) fn add(search: &Search, findings: &mut Vec<Finding>) -> LeftOut {
    let is_downloads = |found: &Finding| {
        // Never true for a rule of the user.
        found.entry.is_downloads() && found.path.starts_with(&search.places.home.path)
    };
    let Some(outer) = findings.iter().position(is_downloads) else {
        return LeftOut::default();
    };
    let Some((downloads, in_use)) = downloads_in(&findings[outer], search) else {
        return LeftOut::default();
    };
    let menus = LazyCell::new(|| menu_entries(search.places));
    let may_be_used = |download: &Download| {
        let can_start = download.meta.mode() & 0o111 != 0;
        let menus = || menus.as_ref();
        can_start || menus().is_none_or(|menus| is_named(&download.name, menus))
    };
    let Copies {
        found: mut copies,
        not_compared,
    } = copies::find(search, &downloads, &findings[outer], findings);
    let (copied, others): (Vec<_>, Vec<_>) = downloads
        .iter()
        .partition(|download| copies.contains_key(&download.path) && !may_be_used(download));
    let copied = copied.into_iter().map(|download| Finding {
        may_be_copy_of: copies.remove(&download.path),
        ..download.finding(Cow::Borrowed(&BUILT_IN.downloads.copy))
    });
    let mut found: Vec<_> = copied.collect();
    found.extend(old_installers(search, others, &may_be_used));
    found.sort_by(|one, other| one.path.cmp(&other.path));
    for found in found {
        let mut rows = findings.iter_mut();
        let row = rows.find(|row| row.source == Source::Unknown && row.path == found.path);
        if let Some(row) = row {
            // Now purgd knows it, and its space was taken off already.
            let outer = row.outer;
            *row = Finding { outer, ..found };
            continue;
        }
        findings[outer].freed = findings[outer].freed.saturating_sub(found.freed);
        findings.push(Finding {
            outer: Some(outer),
            ..found
        });
    }
    LeftOut {
        not_compared,
        in_use,
    }
}

/// Installers that nothing needs any more, because of their age or what is installed.
fn old_installers(
    search: &Search,
    downloads: Vec<&Download>,
    may_be_used: &dyn Fn(&Download) -> bool,
) -> Vec<Finding<'static>> {
    let downloads = downloads.into_iter();
    let installers = downloads.filter_map(|download| Some((download, installer(download)?)));
    let installers: Vec<_> = installers.collect();
    let mut done = packages::no_longer_needed(search, &installers);
    let old = installers.into_iter().filter_map(|(download, installer)| {
        let why = done.remove(&download.path);
        let age = search.now - download.newest();
        let days = installer.entry.older_than_days;
        let is_old = days.is_some_and(|days| age >= i64::from(days.0) * DAY);
        if !is_old && why.is_none() || installer.is_app && may_be_used(download) {
            return None;
        }
        let mut entry = Cow::Borrowed(&installer.entry);
        if why.is_some() {
            // Not the `reason` of a finding, as that is why something can't be cleaned.
            entry.to_mut().condition = why;
        }
        Some(download.finding(entry))
    });
    old.collect()
}

/// Those that nothing speaks against, and those in use. `None` if the folder can't be read, is
/// another one than in the scan, or is the same on other computers.
fn downloads_in(
    outer: &Finding,
    search: &Search,
) -> Option<(Vec<Download>, BTreeMap<PathBuf, InUse>)> {
    let folder = &outer.path;
    let meta = fs::symlink_metadata(folder).ok()?;
    let is_scanned = meta.is_dir() && id_of(&meta) == outer.id;
    if !is_scanned || is_synced(folder, &search.places.home.path) {
        return None;
    }
    let owner = meta.uid();
    let mounted = mounted_images(search.places.root);
    let (mut downloads, mut in_use) = (Vec::new(), BTreeMap::new());
    for name in names_in(folder).ok()? {
        let path = folder.join(&name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let is_own = meta.is_file() && meta.uid() == owner && meta.nlink() == 1;
        let known = || search.catalog.find(&path);
        if !is_own || is_unfinished(&path) || !known().is_some_and(|it| it.entry.is_downloads()) {
            continue;
        }
        if let Some(programs) = search.open.in_use.get(&id_of(&meta)) {
            in_use.insert(path, InUse::Programs(programs.clone()));
        } else if mounted.iter().any(|image| image.is(&name, &meta)) {
            in_use.insert(path, InUse::Mounted);
        } else {
            downloads.push(Download { path, name, meta });
        }
    }
    Some((downloads, in_use))
}

fn is_unfinished(path: &Path) -> bool {
    UNFINISHED.iter().any(|end| {
        let mut other = path.as_os_str().to_owned();
        other.push(end);
        fs::symlink_metadata(other).is_ok()
    })
}

fn names_in(folder: &Path) -> io::Result<BTreeSet<OsString>> {
    let entries = fs::read_dir(folder)?;
    entries.map(|entry| Ok(entry?.file_name())).collect()
}

/// `None` if the name and what is in the file don't agree.
fn installer(download: &Download) -> Option<&'static Installer> {
    let name = download.name.to_str()?.to_lowercase();
    let mut installers = BUILT_IN.downloads.installer.iter();
    let has_ending = |file_type: &&FileType| name.ends_with(&file_type.ending);
    let installer = installers.find(|one| one.types.iter().any(|t| has_ending(&t)))?;
    let file = open_quietly(&download.path).ok()?;
    let meta = file.metadata().ok()?;
    if id_of(&meta) != id_of(&download.meta) {
        return None;
    }
    let has_bytes = |file_type: &FileType| {
        let from_end = || meta.len().checked_add_signed(file_type.at);
        let at = u64::try_from(file_type.at).ok().or_else(from_end);
        let mut bytes = vec![0; file_type.bytes.len()];
        let is_read = at.is_some_and(|at| file.read_exact_at(&mut bytes, at).is_ok());
        is_read && bytes == file_type.bytes
    };
    let is_real = installer.types.iter().filter(has_ending).any(has_bytes);
    is_real.then_some(installer)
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

/// A file that is mounted as a disk, which no program has open.
struct Image {
    name: OsString,
    /// `None` if it can't be reached by its path, such as from a container. Then the name counts.
    id: Option<FileId>,
}

impl Image {
    fn is(&self, name: &OsStr, meta: &Metadata) -> bool {
        self.id.map_or(self.name == name, |id| id == id_of(meta))
    }
}

fn mounted_images(root: &Path) -> Vec<Image> {
    let disks = fs::read_dir(root.join("sys/block")).into_iter().flatten();
    let images = disks.flatten().filter_map(|disk| {
        let text = fs::read(disk.path().join("loop/backing_file")).ok()?;
        let path = Path::new(OsStr::from_bytes(text.strip_suffix(b"\n").unwrap_or(&text)));
        Some(Image {
            name: path.file_name()?.to_owned(),
            id: fs::metadata(path).ok().map(|meta| id_of(&meta)),
        })
    });
    images.collect()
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
