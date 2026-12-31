//! Versions that an app replaced, by what it wrote down about them itself. It would delete the
//! same ones, but only later.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufReader, ErrorKind};
use std::num::NonZeroU64;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::filled;
use crate::catalog::{BUILT_IN, Catalog, Entry, Pattern};
use crate::clean::open_quietly;
use crate::platform::{Home, OpenFiles, folders_in};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct App {
    /// Its versions are right in there.
    folder: Pattern,
    notes: Notes,
    /// Folders with profiles, each of which can need other versions.
    #[serde(default)]
    profiles: Vec<Pattern>,
    /// They can need a version without having a file of it open.
    #[serde(default)]
    programs: Vec<String>,
    pub entry: Entry,
}

/// How the app writes down what it needs.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Notes {
    Codex,
    VsCode,
}

/// An app, and where it is for this user.
#[derive(Clone)]
pub(crate) struct Placed {
    app: &'static App,
    folder: PathBuf,
    profiles: Vec<PathBuf>,
}

struct Old {
    folder: String,
    name: String,
    version: String,
}

pub(crate) fn placed(home: &Home) -> Vec<Placed> {
    let paths = |pattern: &Pattern| {
        let places = pattern.places(home, &[]).into_iter();
        places.filter_map(|place| place.as_path())
    };
    let apps = BUILT_IN.replaced.iter().flat_map(|app| {
        paths(&app.folder).map(move |folder| Placed {
            app,
            folder,
            profiles: app.profiles.iter().flat_map(paths).collect(),
        })
    });
    apps.collect()
}

pub(crate) fn replaced(catalog: &Catalog) -> HashMap<PathBuf, Entry> {
    let mut found = HashMap::new();
    for Placed {
        app,
        folder,
        profiles,
    } in &catalog.replaced
    {
        let old = match app.notes {
            Notes::Codex => old_codex(folder),
            Notes::VsCode => old_extensions(folder, profiles),
        };
        for old in old.unwrap_or_default() {
            let path = folder.join(&old.folder);
            if catalog.find(&path).is_some_and(|found| found.is_user_rule) {
                continue;
            }
            let texts = [("<name>", &*old.name), ("<version>", &*old.version)];
            let mut entry = filled(&app.entry, &texts);
            entry.path = Pattern::exactly(&path);
            found.insert(path, entry);
        }
    }
    found
}

/// The app that keeps its versions right in the folder that this is in.
pub(crate) fn app_with<'c>(catalog: &'c Catalog, path: &Path) -> Option<&'c Placed> {
    let mut apps = catalog.replaced.iter();
    apps.find(|placed| path.parent() == Some(&*placed.folder))
}

/// The running programs that could need this version.
pub(crate) fn programs_of(catalog: &Catalog, path: &Path, open: &OpenFiles) -> BTreeSet<String> {
    let programs = app_with(catalog, path).map(|placed| placed.app.programs.iter());
    let running = programs.into_iter().flatten();
    running.filter(|name| open.runs(name)).cloned().collect()
}

fn read<T: DeserializeOwned>(file: &Path) -> io::Result<T> {
    let file = BufReader::new(open_quietly(file)?);
    Ok(serde_json::from_reader(file)?)
}

#[derive(Deserialize)]
struct Release {
    version: String,
    target: String,
}

/// As in Codex's `release_pruning.rs`. `None` if it isn't clear which ones it needs.
fn old_codex(releases: &Path) -> Option<Vec<Old>> {
    let root = releases.parent()?;
    let link = root.join("current");
    let selected = fs::canonicalize(&link).ok()?;
    let history = fs::read_to_string(root.join("selection-history")).ok()?;
    let lines: Vec<_> = history.lines().collect();
    let [current, previous, of_link] = lines[..] else {
        return None;
    };
    let link = fs::symlink_metadata(link).ok()?;
    // Only to the second, as some versions of `stat` round what Codex's installer writes there.
    let (of_link, _) = of_link.split_once('.')?;
    let is_clear = selected.parent() == Some(&*fs::canonicalize(releases).ok()?)
        && selected.file_name()? == current
        && of_link == format!("{} {} {}", link.dev(), link.ino(), link.ctime())
        && !previous.contains('/')
        && is_missing(&root.join(".migration-current"));
    if !is_clear {
        return None;
    }
    let folders = folders_in(releases).into_iter();
    let folders = folders.filter(|folder| folder != current && folder != previous);
    let old = folders.filter_map(|folder| {
        let file = releases.join(&folder).join("codex-package.json");
        let Release { version, target } = read(&file).ok()?;
        (folder == format!("{version}-{target}")).then(|| Old {
            folder,
            name: "Codex".into(),
            version,
        })
    });
    Some(old.collect())
}

fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// In `extensions.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    identifier: Identifier,
    version: String,
    location: Location,
    relative_location: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Identifier {
    id: String,
}

#[derive(Deserialize)]
struct Location {
    path: PathBuf,
}

/// The `package.json` of an extension.
#[derive(Deserialize)]
struct Package {
    publisher: String,
    name: String,
    version: String,
    #[serde(rename = "__metadata")]
    _metadata: Metadata,
}

/// Only extensions that VS Code installed itself have it.
#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "installedTimestamp")]
    _installed: NonZeroU64,
}

/// As in VS Code's `extensionManagementService.ts`, but without what the user removed. `None` if
/// it isn't clear which ones it needs.
fn old_extensions(folder: &Path, profiles: &[PathBuf]) -> Option<Vec<Old>> {
    let marked: HashMap<String, bool> = read(&folder.join(".obsolete")).ok()?;
    let mut listed: Vec<Listed> = read(&folder.join("extensions.json")).ok()?;
    // Those that VS Code comes with are one level deeper.
    let built_in = profiles.iter().map(|profiles| profiles.join("builtin"));
    for profiles in profiles.iter().cloned().chain(built_in) {
        for profile in or_none(fs::read_dir(profiles))?.into_iter().flatten() {
            let list = read(&profile.ok()?.path().join("extensions.json"));
            listed.extend(or_none::<Vec<_>>(list)?.into_iter().flatten());
        }
    }
    let is_named = |folder: &str| {
        let mut places = listed.iter().map(|one| {
            let place = one.relative_location.as_ref();
            place.unwrap_or(&one.location.path)
        });
        places.any(|place| place.ends_with(folder))
    };
    let old = folders_in(folder).into_iter().filter_map(|name| {
        if marked.get(&name) != Some(&true) || is_named(&name) {
            return None;
        }
        let package: Package = read(&folder.join(&name).join("package.json")).ok()?;
        let id = format!("{}.{}", package.publisher, package.name);
        let version = package.version;
        // A platform can follow.
        let is_it = is_start(&name, &format!("{id}-{version}"));
        let is_replaced = listed.iter().any(|one| {
            let is_same = one.identifier.id.eq_ignore_ascii_case(&id);
            is_same && one.version != version
        });
        (is_it && is_replaced).then_some(Old {
            folder: name,
            name: id,
            version,
        })
    });
    Some(old.collect())
}

fn is_start(name: &str, start: &str) -> bool {
    let (name, start) = (name.to_ascii_lowercase(), start.to_ascii_lowercase());
    let rest = name.strip_prefix(&start);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// What isn't there names nothing, but what can't be read could.
fn or_none<T>(read: io::Result<T>) -> Option<Option<T>> {
    match read {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Some(None)
        }
        read => read.ok().map(Some),
    }
}
