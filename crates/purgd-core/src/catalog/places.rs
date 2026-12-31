//! Where the places of the catalog are for this user.

use std::fs;
use std::path::{Path, PathBuf};

use super::{BUILT_IN, Catalog, Entry, PRIVATE, Pattern, SENSITIVE, Verdict};
use crate::leftovers::{replaced, versions};
use crate::platform::{Family, Home};

impl Catalog {
    pub fn new(home: &Home, family: Family) -> Self {
        let user_dirs = fs::read(home.config().join("user-dirs.dirs")).ok();
        let user_dirs = user_dirs.as_deref().map(String::from_utf8_lossy);
        let entries = entries_for(family);
        let placed_with = |trusted: &Home| -> Vec<Entry> {
            let placed = entries.iter().flat_map(|entry| {
                let paths = places(entry, home, trusted, user_dirs.as_deref());
                paths.into_iter().map(|path| Entry {
                    path,
                    ..entry.clone()
                })
            });
            placed.collect()
        };
        let with_all_variables = placed_with(home);
        let without_variables = placed_with(&home.only(|_, _| false));
        // With settings right in the home, `~/.config/*/logs` would be `~/*/logs`.
        let trusted = home.only(|variable, folder| {
            !home.path.starts_with(folder) && !is_stricter(&with_all_variables, variable, folder)
        });
        let mut built_in = placed_with(&trusted);
        // The usual rule holds for a usual place.
        let is_usual = |path: &Pattern| {
            let mut usual = without_variables.iter();
            usual.any(|entry| path.is_inside(&entry.path))
        };
        built_in.retain(|entry| entry.variable.is_none() || !is_usual(&entry.path));
        Self {
            home: home.path.clone(),
            profiles: BUILT_IN
                .sensitive
                .iter()
                .flat_map(super::profiles_of)
                .flat_map(|place| place.places(home, &[]))
                .collect(),
            browsers: BUILT_IN
                .browser
                .iter()
                .flat_map(|browser| {
                    let folders = exact(&browser.folders, home);
                    folders.map(|folder| (folder, &*browser.apps))
                })
                .collect(),
            app_places: exact(&BUILT_IN.app_places, home)
                // With settings right in the home, everything there would be of an app.
                .filter(|place| !home.path.starts_with(place))
                .collect(),
            image_places: exact(&BUILT_IN.image_places, home).collect(),
            versions: versions::placed(&trusted),
            // A profile only makes more stay, so all variables count.
            replaced: replaced::placed(home),
            built_in,
            rules: Vec::new(),
            rules_path: None,
            rules_error: None,
        }
    }
}

/// Where these are for this user.
fn exact(places: &[Pattern], home: &Home) -> impl Iterator<Item = PathBuf> {
    let itself = [Pattern::exactly("/")];
    let places = places
        .iter()
        .flat_map(move |place| place.places(home, &itself));
    places.filter_map(|place| place.as_path())
}

/// Also the folders that are always protected.
fn entries_for(family: Family) -> Vec<Entry> {
    let applies = |entry: &&Entry| {
        let families = entry.families.as_ref();
        families.is_none_or(|families| families.contains(&family))
    };
    let known = BUILT_IN.entry.iter().filter(applies).cloned();
    let sensitive = SENSITIVE.iter().map(|path| Entry {
        path: path.clone(),
        ..PRIVATE.clone()
    });
    known.chain(sensitive).collect()
}

/// Where an entry is for this user. Only what is protected follows all variables, the rest only
/// those in `trusted`.
fn places(entry: &Entry, home: &Home, trusted: &Home, user_dirs: Option<&str>) -> Vec<Pattern> {
    match (&entry.variable, &entry.user_dir, user_dirs) {
        (Some(variable), ..) => named_by(variable, entry, trusted),
        (_, Some(key), Some(user_dirs))
            if let Some(folder) = user_dir(user_dirs, key, &home.path) =>
        {
            // The home itself is how a user says that they don't want this folder.
            let is_home = home.path.starts_with(&folder);
            (!is_home)
                .then(|| Pattern::exactly(&folder))
                .into_iter()
                .collect()
        }
        _ if entry.verdict() == Verdict::Protected => entry.path.places(home, &[]),
        _ => entry.path.places(trusted, &entry.known),
    }
}

/// The folders in this variable whose own name is the one in the entry's path.
fn named_by(variable: &str, entry: &Entry, trusted: &Home) -> Vec<Pattern> {
    let listed = trusted.moved.iter().filter(|(name, _)| *name == variable);
    let folders = listed.map(|(_, folder)| Pattern::exactly(folder));
    let expected = entry.path.parts.last();
    let is_named = |folder: &Pattern| {
        let names = expected.zip(folder.parts.last());
        names.is_some_and(|(expected, name)| expected.meets(name))
    };
    let named = folders.filter(is_named);
    named.flat_map(|folder| folder.with(&entry.known)).collect()
}

/// Whether the folder that a variable names is in a place that has to stay or needs a look without
/// it. Then the variable must not make it cleanable.
fn is_stricter(entries: &[Entry], variable: &str, folder: &Path) -> bool {
    let folder = Pattern::exactly(folder);
    entries.iter().any(|entry| {
        let is_safe = matches!(entry.verdict(), Verdict::Safe | Verdict::SafeIf);
        let is_own = entry.variable.as_deref() == Some(variable) && entry.path == folder;
        !is_safe && !is_own && folder.is_inside(&entry.path)
    })
}

/// Finds a line like `XDG_MUSIC_DIR="$HOME/Musik"`. Without one that names a folder, the usual
/// place counts, so that it never goes whole.
fn user_dir(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let mut lines = text.lines().rev();
    let value = lines.find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))?;
    let value = value.trim_matches('"').replace('\\', "");
    let inside = value
        .strip_prefix("$HOME")
        .map(|inside| inside.trim_matches('/'));
    let folder = inside.map_or(PathBuf::from(&value), |inside| home.join(inside));
    folder.is_absolute().then_some(folder)
}
