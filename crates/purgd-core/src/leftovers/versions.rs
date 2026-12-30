//! Versions of a tool, such as Node.js, that are older than another one and that nothing names.
//! Unlike the others here, purgd can move these itself: they are only a folder.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::filled;
use crate::catalog::{BUILT_IN, Catalog, Entry, Pattern, capital};
use crate::clean::open_quietly;
use crate::platform::Home;
use crate::walker::Scan;

/// What Python puts into an environment. Its `version` can be about the Python of the system, so
/// only the paths in it count.
const ENVIRONMENT: &str = "pyvenv.cfg";

/// A file that names a version is short.
const MOST_BYTES: u64 = 64 * 1024;

/// How often one name can lead to another.
const MOST_STEPS: usize = 5;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tool {
    folders: Vec<Pattern>,
    /// In each of those. With `/*` at the end, each folder there is a tool with its own versions.
    versions: String,
    /// The file with the default, or a folder with names for versions.
    names: Option<String>,
    /// Files in a project that name a version.
    pub pins: Vec<String>,
    entry: Entry,
}

/// A tool, and a folder that it keeps its versions in for this user.
#[derive(Clone)]
pub(crate) struct Placed {
    tool: &'static Tool,
    folder: PathBuf,
}

struct Version {
    folder: String,
    /// The name without its number. Only versions with the same one are compared.
    kind: String,
    text: String,
    numbers: Vec<u64>,
}

/// The versions in one folder, and which of them are needed.
struct Installed {
    place: PathBuf,
    versions: Vec<Version>,
    needed: HashSet<usize>,
}

/// The `pins` have to be all of the whole home. Otherwise a needed version could seem unused.
pub(crate) fn old_versions(catalog: &Catalog, pins: &BTreeSet<PathBuf>) -> HashMap<PathBuf, Entry> {
    let mut found = HashMap::new();
    for placed in &catalog.versions {
        for place in placed.places() {
            let installed = Installed::read(place);
            // What can't be read could name any of them.
            let installed = installed.and_then(|all| all.with_needs(placed, pins, catalog));
            if let Some(installed) = installed {
                found.extend(installed.old(placed.tool, catalog));
            }
        }
    }
    found
}

/// Whether a tool keeps its versions right in the folder that this is in.
pub(crate) fn is_version(catalog: &Catalog, path: &Path) -> bool {
    let mut places = catalog.versions.iter().flat_map(Placed::places);
    places.any(|place| path.parent() == Some(&*place))
}

pub(crate) fn is_pin(path: &Path) -> bool {
    BUILT_IN.version.iter().any(|tool| tool.is_pinned_by(path))
}

pub(crate) fn placed(home: &Home) -> Vec<Placed> {
    let itself = [Pattern::exactly("/")];
    let tools = BUILT_IN.version.iter().flat_map(|tool| {
        let folders = tool.folders.iter();
        let folders = folders.flat_map(|folder| folder.places(home, &itself));
        let folders: BTreeSet<_> = folders.filter_map(|folder| folder.as_path()).collect();
        folders
            .into_iter()
            .map(move |folder| Placed { tool, folder })
    });
    tools.collect()
}

/// All files that name a version for a project. In what was installed or downloaded they say
/// nothing about this user's own projects.
pub(crate) fn pins(scan: &Scan, catalog: &Catalog) -> BTreeSet<PathBuf> {
    let is_own = |path: &Path| {
        let known = catalog.find(path).filter(|found| !found.is_user_rule);
        let can_go = known
            .is_some_and(|found| !found.entry.verdict().stays() && !found.entry.is_main_folder());
        let mut tools = catalog.versions.iter();
        !can_go
            && !path.iter().any(|name| name == "node_modules")
            && !tools.any(|placed| path.starts_with(&placed.folder))
    };
    let mut pins = BTreeSet::new();
    for project in &scan.projects {
        let markers = project.markers.iter().map(Path::new);
        let markers: Vec<_> = markers.filter(|marker| is_pin(marker)).collect();
        if markers.is_empty() {
            continue;
        }
        let folder = scan.path(project.folder);
        let is_own = is_own(&folder);
        let markers = markers.into_iter();
        let markers = markers.filter(|marker| is_own || marker.ends_with(ENVIRONMENT));
        pins.extend(markers.map(|marker| folder.join(marker)));
    }
    pins
}

impl Tool {
    fn is_pinned_by(&self, path: &Path) -> bool {
        self.pins.iter().any(|pin| path.ends_with(pin))
    }
}

impl Placed {
    fn places(&self) -> Vec<PathBuf> {
        let Some(around) = self.tool.versions.strip_suffix("/*") else {
            return vec![self.folder.join(&self.tool.versions)];
        };
        let around = self.folder.join(around);
        let names = folders_in(&around).into_iter();
        names.map(|name| around.join(name)).collect()
    }
}

/// Without links.
fn folders_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let folders = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let names = folders.filter_map(|entry| entry.file_name().into_string().ok());
    names.collect()
}

/// Where the links right in this folder lead.
fn links_in(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let targets = entries.filter_map(|entry| fs::read_link(entry.path()).ok());
    targets.map(|target| folder.join(target)).collect()
}

/// This file, or those right in this folder. What is deeper only counts if one of them names it.
fn files_of(path: &Path) -> Vec<PathBuf> {
    match fs::read_dir(path) {
        Ok(entries) => {
            let files = entries.flatten().map(|entry| entry.path());
            files.filter(|path| is_file(path)).collect()
        }
        Err(_) => vec![path.to_owned()],
    }
}

/// Also a link, although it can't be read then.
fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_dir())
}

/// All words in a file such as `.nvmrc`, `.sdkmanrc` or `settings.toml`. Too many do no harm: then
/// a version stays. `None` if it can't be read. One that is gone names nothing.
fn words_in(file: &Path) -> Option<Vec<String>> {
    let mut text = String::new();
    let read =
        open_quietly(file).and_then(|file| file.take(MOST_BYTES + 1).read_to_string(&mut text));
    match read {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {}
        Ok(bytes) if bytes as u64 <= MOST_BYTES => {}
        _ => return None,
    }
    let lines = text
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default());
    let is_between = |c: char| c.is_whitespace() || "\"'=,:[]{}".contains(c);
    let words = lines.flat_map(|line| line.split(is_between));
    let words = words.filter(|word| !word.is_empty());
    Some(words.map(String::from).collect())
}

impl Version {
    /// `None` if there is no number in it, such as in `stable`.
    fn parse(name: &str) -> Option<Self> {
        let start = name.find(|c: char| c.is_ascii_digit())?;
        let (before, rest) = name.split_at(start);
        // `2026-01-31` and `1.90.0` are one number, but not the `-linux` in `3.12.1-linux`.
        let is_inside = |(at, c): (usize, char)| {
            let next = rest[at..].chars().nth(1);
            c.is_ascii_digit() || ".-".contains(c) && next.is_some_and(|c| c.is_ascii_digit())
        };
        let end = rest.char_indices().find(|at| !is_inside(*at));
        let (text, after) = rest.split_at(end.map_or(rest.len(), |(at, _)| at));
        let numbers = text.split(['.', '-']).map(|number| number.parse().ok());
        Some(Self {
            folder: name.to_owned(),
            kind: format!("{before}*{after}"),
            text: text.to_owned(),
            numbers: numbers.collect::<Option<_>>()?,
        })
    }

    fn before(&self) -> &str {
        self.kind.split('*').next().unwrap_or_default()
    }
}

impl Installed {
    /// `None` if no version is older than another one.
    fn read(place: PathBuf) -> Option<Self> {
        let names = folders_in(&place).into_iter();
        let installed = Self {
            versions: names.filter_map(|name| Version::parse(&name)).collect(),
            needed: HashSet::new(),
            place,
        };
        let mut versions = installed.versions.iter();
        versions
            .any(|version| installed.newest(version).numbers > version.numbers)
            .then_some(installed)
    }

    fn newest<'v>(&'v self, version: &'v Version) -> &'v Version {
        let same = self.versions.iter();
        let same = same.filter(|other| other.kind == version.kind);
        same.max_by_key(|other| &other.numbers).unwrap_or(version)
    }

    /// `None` if it isn't clear what is needed.
    fn with_needs(
        mut self,
        Placed { tool, folder }: &Placed,
        pins: &BTreeSet<PathBuf>,
        catalog: &Catalog,
    ) -> Option<Self> {
        let names = tool.names.as_ref().map(|names| folder.join(names));
        let commands = catalog.home.join(".local/bin");
        let links = [Some(&self.place), names.as_ref(), Some(&commands)];
        let links = links
            .into_iter()
            .flatten()
            .flat_map(|folder| links_in(folder));
        for target in links.collect::<Vec<_>>() {
            self.need_path(&target);
        }
        for (i, version) in self.versions.iter().enumerate() {
            // Environments that conda and pyenv-virtualenv made are the user's own.
            let inside = fs::read_dir(self.place.join(&version.folder).join("envs"));
            if inside.is_ok_and(|mut inside| inside.next().is_some()) {
                self.needed.insert(i);
            }
        }
        let aliases = names.as_deref();
        for file in aliases.map(files_of).unwrap_or_default() {
            self.need_all_in(&file, aliases, MOST_STEPS)?;
        }
        for pin in pins.iter().filter(|pin| tool.is_pinned_by(pin)) {
            self.need_all_in(pin, aliases, MOST_STEPS)?;
        }
        Some(self)
    }

    /// `aliases` can say what a name stands for.
    fn need_all_in(&mut self, file: &Path, aliases: Option<&Path>, steps: usize) -> Option<()> {
        for name in words_in(file)? {
            if name.starts_with('/') || file.ends_with(ENVIRONMENT) {
                self.need_path(Path::new(&name));
                continue;
            } else if name.starts_with("--") || name.contains(['<', '>', '!', '~', '^']) {
                // An option, or a range that only the tool can resolve.
                return None;
            }
            let mut parts = Path::new(&name).components();
            let is_inside = parts.all(|part| matches!(part, Component::Normal(_)));
            let alias = aliases.filter(|_| is_inside).map(|all| all.join(&name));
            let alias = alias.filter(|alias| alias != file && is_file(alias));
            match (alias, Version::parse(&name)) {
                (Some(alias), _) => self.need_all_in(&alias, aliases, steps.checked_sub(1)?)?,
                // Such as `lts/-1`, the one before the newest.
                (None, Some(version)) if version.before().contains('/') => return None,
                (None, Some(version)) => self.need_number(&version.numbers),
                // Such as `stable`, which is never an old one.
                (None, None) => {}
            }
        }
        Some(())
    }

    /// `20` is the newest 20 of each kind, unless there is one with only this number.
    fn need_number(&mut self, numbers: &[u64]) {
        let mut best: HashMap<&str, usize> = HashMap::new();
        for (i, version) in self.versions.iter().enumerate() {
            let place = |i: usize| {
                let other = &self.versions[i].numbers;
                (*other == numbers, other)
            };
            if version.numbers.starts_with(numbers) {
                let best = best.entry(&version.kind).or_insert(i);
                if place(i) > place(*best) {
                    *best = i;
                }
            }
        }
        self.needed.extend(best.into_values());
    }

    /// Only by names, as the home can be behind a link, and a drive that is gone would hang.
    fn need_path(&mut self, path: &Path) {
        let names: Vec<_> = path.iter().collect();
        let place = self.place.file_name();
        for (i, version) in self.versions.iter().enumerate() {
            let mut pairs = names.windows(2);
            if pairs.any(|pair| Some(pair[0]) == place && pair[1] == &*version.folder) {
                self.needed.insert(i);
            }
        }
    }

    fn old(&self, tool: &Tool, catalog: &Catalog) -> Vec<(PathBuf, Entry)> {
        let versions = self.versions.iter().enumerate();
        let versions = versions.filter(|(i, _)| !self.needed.contains(i));
        let old = versions.filter_map(|(_, version)| {
            let newest = self.newest(version);
            let path = self.place.join(&version.folder);
            let has_rule = || catalog.find(&path).is_some_and(|found| found.is_user_rule);
            if newest.numbers <= version.numbers || has_rule() {
                return None;
            }
            let name = self.place.file_name()?.to_string_lossy();
            let texts = [
                ("<Tool>", &*capital(&name)),
                ("<version>", &*version.text),
                ("<newest>", &*newest.text),
            ];
            let mut entry = filled(&tool.entry, &texts);
            entry.path = Pattern::exactly(&path);
            Some((path, entry))
        });
        old.collect()
    }
}
