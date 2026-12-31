//! Folders and files that no entry is about. purgd shows them because they take space, and only the
//! user can say whether they can go. All that makes them impossible to move is decided here.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::assess::About;
use crate::catalog::{Catalog, Entry};
use crate::clean::OUTSIDE;
use crate::engine::SMALL;
use crate::platform::is_hidden;
use crate::walker::Scan;

/// Why something can't go, whatever the user does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lock {
    /// In a few words.
    pub short: &'static str,
    pub why: String,
    /// Also for each thing inside, so that there is nothing to decide.
    pub is_for_all: bool,
}

const MAIN_FOLDER: &str = "It is one of your main folders, so it always stays.";
const HOLDS_MAIN: &str = "One of your main folders is in it, so it always stays.";
pub(crate) const ONLY_INSIDE: &str = "only what is inside can go";
pub(crate) const HAS_TO_STAY: &str = "something in it has to stay";
pub(crate) const UNREAD: &str = "purgd can't read all of it";

impl Lock {
    pub(crate) fn new(short: &'static str, why: impl Into<String>) -> Self {
        let why = why.into();
        let is_for_all = false;
        Self {
            short,
            why,
            is_for_all,
        }
    }

    fn for_all(short: &'static str, why: &str) -> Self {
        let is_for_all = true;
        Self {
            is_for_all,
            ..Self::new(short, why)
        }
    }

    /// If this was last changed after purgd `began` to look. Then a later change could go unseen.
    pub(crate) fn of_time(last_change: i64, began: i64) -> Option<Self> {
        let why = "Something in it changed just now, or while the clock was ahead, so purgd can't \
            tell whether it changes again. Scan again later.";
        (last_change > began).then(|| Self::new("purgd can't tell if it still changes", why))
    }
}

/// What the path alone says. A clean asks this too, right before it moves something.
pub(crate) fn lock(path: &Path, catalog: &Catalog) -> Option<Lock> {
    let Ok(inside) = path.strip_prefix(&catalog.home) else {
        return Some(Lock::for_all("it is outside your home folder", OUTSIDE));
    };
    let is_of_app = is_of_app(path, inside, catalog);
    let mut places = catalog.app_places.iter();
    if places.any(|place| place.starts_with(path)) || inside.as_os_str().is_empty() {
        let lock = Lock::new(ONLY_INSIDE, "It holds the data of your apps.");
        return Some(Lock {
            is_for_all: is_of_app,
            ..lock
        });
    }
    if is_of_app {
        let why = "It belongs to an app, and purgd can't tell what breaks.";
        return Some(Lock::for_all("it belongs to an app", why));
    }
    if catalog.holds_main_folder(path) {
        let is_one = catalog.is_main_folder(path);
        let why = if is_one { MAIN_FOLDER } else { HOLDS_MAIN };
        return Some(Lock::new(ONLY_INSIDE, why));
    }
    if let Some(entry) = catalog.stays_with(path) {
        let why = format!("It has to stay: {}.", entry.name);
        return Some(Lock::new(HAS_TO_STAY, why));
    }
    None
}

/// Hidden, or where apps keep their data. `inside` is the path from the home.
fn is_of_app(path: &Path, inside: &Path, catalog: &Catalog) -> bool {
    let mut places = catalog.app_places.iter();
    inside.iter().any(is_hidden) || places.any(|place| path.starts_with(place))
}

/// The outermost folder around this that is of one app: of `~/.config/Code/logs`, it is
/// `~/.config/Code`. `None` if no app has it.
pub(crate) fn app_folder<'p>(path: &'p Path, catalog: &Catalog) -> Option<&'p Path> {
    let inside = path.strip_prefix(&catalog.home).ok()?;
    if !is_of_app(path, inside, catalog) {
        return None;
    }
    let is_one = |folder: &&Path| {
        let mut places = catalog.app_places.iter();
        let inside = folder.strip_prefix(&catalog.home).unwrap_or(folder);
        is_of_app(folder, inside, catalog) && !places.any(|place| place.starts_with(folder))
    };
    let folders = path.ancestors().take(inside.iter().count());
    // A rule of the user can be about a place of all apps.
    Some(folders.filter(is_one).last().unwrap_or(path))
}

/// What a look is about, which decides what gets a row besides what purgd knows.
#[derive(Clone, Copy)]
pub(crate) enum Show<'p> {
    /// Each child of a place that only holds other things.
    Everything,
    /// Each child of this folder.
    Inside(&'p Path),
    /// Only these, whatever they are.
    Itself(&'p BTreeSet<PathBuf>),
    /// These folders of apps that go, each with what it is.
    OfApps(&'p BTreeMap<PathBuf, Entry>),
}

/// What gets a row although no entry is about it.
#[derive(Default)]
pub struct Rows {
    pub(crate) about: HashSet<About>,
    /// Also in something that has to stay, as the user asked for what is in there.
    pub(crate) in_what_stays: bool,
    /// Older versions of tools.
    pub(crate) versions: HashMap<u32, Entry>,
    /// Folders of apps that go.
    pub(crate) of_apps: HashMap<u32, Entry>,
}

impl Rows {
    /// Adds files to the scan that are large enough for a row, although it wasn't told of them.
    pub(crate) fn of(scan: &mut Scan, catalog: &Catalog, show: Show) -> Self {
        let holds = match show {
            Show::Everything => holders(scan, catalog),
            Show::Inside(top) => {
                let top = scan.find_any(top);
                let folders = (0..).zip(&scan.folders);
                let holds = folders.map(|(i, folder)| Some(i) == top && !folder.sensitive);
                holds.collect()
            }
            Show::Itself(paths) => {
                // A smaller file isn't in the scan on its own.
                let files = paths.iter().filter(|path| {
                    path.starts_with(&catalog.home) && scan.find_any(path).is_none()
                });
                let around = files.filter_map(|path| scan.find_any(path.parent()?));
                for folder in around.collect::<BTreeSet<_>>() {
                    scan.add_files(folder, 0);
                }
                let folders = paths.iter().filter_map(|path| scan.find(path));
                let files = scan.large_files.iter().enumerate();
                let files = files.filter(|(_, file)| paths.contains(&file.path));
                let files = files.map(|(i, _)| About::File(i));
                return Self {
                    about: folders.map(About::Folder).chain(files).collect(),
                    in_what_stays: true,
                    ..Self::default()
                };
            }
            Show::OfApps(folders) => {
                let folders = folders.iter();
                let folders =
                    folders.filter_map(|(path, entry)| Some((scan.find(path)?, entry.clone())));
                return Self {
                    of_apps: folders.collect(),
                    ..Self::default()
                };
            }
        };
        let is_held = |parent: u32| holds[parent as usize];
        for i in (0..)
            .zip(&holds)
            .filter(|(_, holds)| **holds)
            .map(|(i, _)| i)
        {
            scan.add_files(i, SMALL);
        }
        let folders = (0..).zip(&scan.folders);
        let folders = folders.filter(|(i, folder)| {
            let is_whole = !scan.passed.contains(i);
            is_whole && !is_held(*i) && folder.parent.is_some_and(is_held)
        });
        let files = scan.large_files.iter().enumerate();
        let files = files.filter(|(_, file)| is_held(file.folder));
        let files = files.map(|(i, _)| About::File(i));
        Self {
            about: folders
                .map(|(i, _)| About::Folder(i))
                .chain(files)
                .collect(),
            in_what_stays: !matches!(show, Show::Everything),
            ..Self::default()
        }
    }
}

/// For each folder, whether it only holds other things. Going down to where the space is would
/// give names like `data`, that say nothing.
fn holders(scan: &Scan, catalog: &Catalog) -> Vec<bool> {
    let is_place = |i| {
        let path = scan.path(i);
        let mut places = catalog.app_places.iter().chain([&catalog.home]);
        places.any(|place| place.starts_with(&path))
    };
    let mut holds: Vec<bool> = Vec::with_capacity(scan.folders.len());
    for (i, folder) in (0..).zip(&scan.folders) {
        // Paths take long, and most folders are deep inside.
        let is_holder = match folder.parent {
            Some(parent) => holds[parent as usize] && is_place(i),
            None => true,
        };
        holds.push(is_holder && !folder.sensitive);
    }
    holds
}

pub(crate) fn entry(path: &Path, is_folder: bool) -> Entry {
    let name = path.file_name().unwrap_or(path.as_os_str());
    Entry::unknown(name.to_string_lossy().into_owned(), is_folder)
}
