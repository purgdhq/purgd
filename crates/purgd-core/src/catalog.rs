mod kinds;
mod pattern;
mod places;
mod rules;

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::assess::Build;
use crate::copies::Copies;
use crate::downloads::Downloads;
use crate::leftovers::replaced::{self, App};
use crate::leftovers::versions::{Placed, Tool, is_version};
use crate::platform::{Family, is_folder, is_hidden};
use kinds::Kind;
pub use pattern::Pattern;
pub(crate) use pattern::{Part, is_like};
pub use rules::RulesError;

/// What may happen to something, from the most to the least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Safe,
    /// Safe while no program uses it. A condition that only the user can judge makes it Review.
    SafeIf,
    Review,
    Keep,
    Protected,
}

impl Verdict {
    /// Then nothing cleans it.
    pub fn stays(self) -> bool {
        matches!(self, Self::Keep | Self::Protected)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Clean {
    #[default]
    Trash,
    /// The user has to run `tool_command`. purgd never does.
    Tool,
    /// It belongs to the system, whose own tool removes it for good.
    System(System),
    NeverWhole,
}

/// In the order in which they are cleaned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum System {
    /// These two first, as they don't always need the password. Each is an installation of its own.
    FlatpakUser,
    Flatpak,
    Apt,
    Dnf,
    Pacman,
    Log,
    Crashes,
    Kernel,
    Snap,
}

/// One known location: where it is, what it is and what may happen to it. A user's rule is one too.
/// It only needs a path, and a verdict or `protect`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
#[serde(rename_all(deserialize = "kebab-case"))]
pub struct Entry {
    pub name: String,
    /// In a list, those of the same one are in a group. `None` if this is never in one.
    pub kind: Option<String>,
    #[serde(skip_serializing)]
    pub path: Pattern,
    #[serde(skip_serializing)]
    verdict: Option<Verdict>,
    pub what: String,
    pub if_removed: String,
    pub comes_back: bool,
    pub condition: Option<String>,
    #[serde(skip_serializing)]
    pub clean: Clean,
    pub tool_command: Option<String>,
    /// Whether the app does well without any one of the things right inside, and people can read
    /// their names. Then each can go alone.
    #[serde(skip_serializing)]
    pub in_parts: bool,
    /// Whether the desktop itself keeps it open, so that nobody can do anything about that.
    #[serde(skip_serializing)]
    pub of_desktop: bool,
    #[serde(skip_serializing)]
    pub families: Option<Vec<Family>>,
    /// The name in `user-dirs.dirs` that says where it really is.
    #[serde(skip_serializing)]
    user_dir: Option<String>,
    /// What counts if a variable names the folder itself, and the user can keep more there.
    #[serde(skip_serializing)]
    known: Vec<Pattern>,
    /// Names the folders that this is about, if their own name is the one in `path`. Of those,
    /// only what is `known`, or else all.
    #[serde(skip_serializing)]
    variable: Option<String>,
    /// Only for user rules, like the two below. The first of those is also for old installers.
    #[serde(skip_serializing)]
    protect: bool,
    pub older_than_days: Option<Days>,
    pub larger_than: Option<Size>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String")]
pub struct Size(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "toml::Value")]
pub struct Days(pub u32);

/// Folders that are always protected and never listed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sensitive {
    r#in: Vec<Pattern>,
    #[serde(default)]
    names: Vec<String>,
    browsers: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Browser {
    pub apps: Vec<String>,
    folders: Vec<Pattern>,
}

/// All of these names in all of these places.
fn joined(places: &[Pattern], names: &[String]) -> impl Iterator<Item = Pattern> {
    let places = places.iter().filter(|_| !names.is_empty());
    places.map(|place| place.join(names))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuiltIn {
    #[serde(rename = "app-places")]
    app_places: Vec<Pattern>,
    #[serde(rename = "image-places")]
    image_places: Vec<Pattern>,
    kind: Vec<Kind>,
    sensitive: Vec<Sensitive>,
    browser: Vec<Browser>,
    pub entry: Vec<Entry>,
    pub build: Vec<Build>,
    pub leftover: Leftovers,
    pub version: Vec<Tool>,
    pub replaced: Vec<App>,
    pub downloads: Downloads,
    pub copies: Copies,
    pub app: OfApps,
}

/// What `purgd remove` shows.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfApps {
    pub itself: Entry,
    pub gone: Entry,
    pub file: Entry,
    pub folder: Entry,
    pub menu: Entry,
    pub data: Entry,
    pub profile: Entry,
    pub cache: Entry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Leftovers {
    pub snap: Entry,
    pub flatpak: Entry,
    pub kernel: Entry,
    pub apt: Entry,
    pub dnf: Entry,
    pub pacman: Entry,
    pub log: Entry,
    pub crashes: Entry,
}

pub(crate) static BUILT_IN: LazyLock<BuiltIn> = LazyLock::new(|| {
    BuiltIn::read(include_str!("../catalog.toml")).expect("tests check the built-in catalog")
});

/// The last part of each has the names.
pub(crate) static SENSITIVE: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let groups = BUILT_IN.sensitive.iter();
    let patterns =
        groups.flat_map(|group| joined(&group.r#in, &group.names).chain(profiles_of(group)));
    patterns.collect()
});

/// Where browsers have their profiles.
fn profiles_of(group: &Sensitive) -> impl Iterator<Item = Pattern> {
    joined(&group.r#in, &group.browsers)
}

pub(crate) static PRIVATE: LazyLock<Entry> = LazyLock::new(|| Entry {
    name: "Keys, passwords or a browser profile".into(),
    verdict: Some(Verdict::Protected),
    what: "Private data. purgd only looks at its size".into(),
    if_removed: "You may lose passwords, keys or access for good".into(),
    ..Entry::default()
});

/// All that is known about locations: what is built in, placed for this user, and their own rules.
#[derive(Clone)]
pub struct Catalog {
    pub(crate) home: PathBuf,
    pub(crate) app_places: Vec<PathBuf>,
    profiles: Vec<Pattern>,
    /// Folders of browsers, each with the names of the apps that it can be of.
    pub(crate) browsers: Vec<(PathBuf, &'static [String])>,
    image_places: Vec<PathBuf>,
    pub(crate) versions: Vec<Placed>,
    pub(crate) replaced: Vec<replaced::Placed>,
    built_in: Vec<Entry>,
    rules: Vec<Entry>,
    rules_path: Option<PathBuf>,
    rules_error: Option<RulesError>,
}

#[derive(Debug)]
pub struct Match<'a> {
    pub entry: &'a Entry,
    /// The path itself or one around it.
    pub folder: PathBuf,
    pub is_user_rule: bool,
}

impl Entry {
    pub fn verdict(&self) -> Verdict {
        let verdict = if self.protect { None } else { self.verdict };
        // Without a verdict it can only be a rule that protects.
        verdict.unwrap_or(Verdict::Protected)
    }

    /// Wherever the user has it, in any language.
    pub(crate) fn is_downloads(&self) -> bool {
        self.user_dir.as_deref() == Some("XDG_DOWNLOAD_DIR")
    }

    /// Documents, Videos and the like, wherever the user has them: they hold what the user keeps
    /// there, and never go themselves.
    pub(crate) fn is_main_folder(&self) -> bool {
        self.user_dir.is_some()
    }

    /// For what no other entry is about.
    pub(crate) fn unknown(name: String, is_folder: bool) -> Self {
        let what = if is_folder { "folder" } else { "file" };
        let lost = "You can bring it back until you empty the Trash. If it is synced, it goes on \
            your other devices too";
        Self {
            name,
            verdict: Some(Verdict::Review),
            what: format!("A {what} that purgd doesn't know"),
            if_removed: lost.into(),
            ..Self::default()
        }
    }

    /// How good a place this is to keep a file that is there twice, the best one first.
    pub(crate) fn copy_rank(&self) -> Option<usize> {
        BUILT_IN.copies.rank(self.user_dir.as_deref()?)
    }

    /// `App web cache` becomes `Slack web cache`, if only the path says which app it is.
    pub(crate) fn named_for(&self, path: &Path) -> Cow<'_, Self> {
        let place = self.path.parts.iter().position(|part| *part == Part::One);
        // The first part of a path is `/`.
        let app = place.and_then(|place| path.iter().nth(place + 1));
        let Some((app, kind)) = app.zip(self.name.strip_prefix("App ")) else {
            return Cow::Borrowed(self);
        };
        let app = app.to_string_lossy();
        let app = capital(&app);
        let condition = self.condition.as_ref();
        Cow::Owned(Self {
            name: format!("{app} {kind}"),
            condition: condition.map(|text| text.replace("the app", &app)),
            ..self.clone()
        })
    }
}

impl Catalog {
    pub(crate) fn rules(&self) -> &[Entry] {
        &self.rules
    }

    /// Another one if a rule, a place or purgd itself changed.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        env!("CARGO_PKG_VERSION").hash(&mut hasher);
        format!("{:?}", (&self.built_in, &self.rules)).hash(&mut hasher);
        hasher.finish()
    }

    /// Also if only something in it stays.
    pub(crate) fn user_keeps(&self, folder: &Path) -> bool {
        let at = Pattern::exactly(folder);
        self.rules.iter().any(|rule| {
            rule.verdict().stays() && (at.is_inside(&rule.path) || at.can_hold(&rule.path))
        })
    }

    /// `None` is unknown, and must never be offered for cleaning. In this order: what the user
    /// protects, what is built in as protected, with its exceptions, the user's rules, the built-in
    /// catalog. Of several, the most precise path wins, then the first in the file.
    pub fn find(&self, path: &Path) -> Option<Match<'_>> {
        self.find_if(path, &|_, _| true)
    }

    /// `test` also gets how far up the folder is that the entry is about.
    pub(crate) fn find_if<'a>(
        &'a self,
        path: &Path,
        test: &dyn Fn(&Entry, usize) -> bool,
    ) -> Option<Match<'a>> {
        // Such a path could lead out of the folder that it seems to be in.
        if path.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let at = Pattern::exactly(path);
        let best = |entries: &mut dyn Iterator<Item = &'a Entry>| {
            let covering = entries.filter_map(|entry| Some((entry, entry.path.covers(&at)?)));
            let covering = covering.filter(|(entry, up)| test(entry, *up));
            // Of equals, `min` picks the first.
            covering.min_by_key(|(entry, _)| Reverse(entry.path.precision()))
        };
        // Only an entry that is wholly inside a protected one can be an exception.
        let guards: Vec<_> = protected(&self.built_in)
            .filter(|e| e.path.covers(&at).is_some())
            .collect();
        let is_allowed = |e: &&Entry| guards.iter().all(|guard| e.path.is_inside(&guard.path));
        let built_in = best(&mut self.built_in.iter().filter(is_allowed));
        let built_in = built_in.or_else(|| best(&mut guards.iter().copied()));
        let rule = best(&mut protected(&self.rules));
        let rule = rule.or_else(|| best(&mut self.rules.iter().filter(|_| guards.is_empty())));
        let (entry, up) = rule.or(built_in)?;
        let folder = path.ancestors().nth(up)?.to_owned();

        let is_user_rule = self.is_rule(entry);
        Some(Match {
            entry,
            is_user_rule,
            folder,
        })
    }

    /// All that is protected, and what the user keeps with a more specific rule. With any of it
    /// inside, a folder can't be cleaned as a whole.
    pub fn kept_inside(&self, folder: &Path, entry: &Entry) -> Vec<&Entry> {
        let (at, precision) = (Pattern::exactly(folder), entry.path.precision());
        let is_kept =
            |rule: &&Entry| rule.verdict() == Verdict::Keep && rule.path.precision() > precision;
        let kept = self.rules.iter().filter(is_kept);
        let all = kept.chain(protected(self.rules.iter().chain(&self.built_in)));
        all.filter(|entry| at.can_hold(&entry.path)).collect()
    }

    /// What speaks against moving this, if the user picked it and no entry offers it: all that
    /// stays, here, around it or inside. A main folder doesn't, as it holds what the user puts
    /// there. See [`holds_main_folder`](Self::holds_main_folder).
    pub(crate) fn stays_with(&self, path: &Path) -> Option<&Entry> {
        let at = Pattern::exactly(path);
        let all = self.rules.iter().chain(&self.built_in);
        let mut stay = all.filter(|entry| entry.verdict().stays() && !entry.is_main_folder());
        stay.find(|entry| entry.path.covers(&at).is_some() || at.can_hold(&entry.path))
    }

    /// What speaks against moving this along with its app: that it is protected, or a rule of the
    /// user. What is only built in as something to keep was for the app.
    pub(crate) fn kept_of_app(&self, path: &Path) -> Option<&Entry> {
        let found = self.find(path)?;
        let verdict = found.entry.verdict();
        let has_to_stay = verdict == Verdict::Protected || found.is_user_rule && verdict.stays();
        has_to_stay.then_some(found.entry)
    }

    /// The same for an app that somebody put in the system by hand. That all of `/usr` and `/opt`
    /// is protected isn't about it, but everything more precise is. The catalog has paths as they
    /// are from `root` on.
    pub(crate) fn kept_in_system(&self, path: &Path, root: &Path) -> Option<&Entry> {
        let path = Path::new("/").join(path.strip_prefix(root).unwrap_or(path));
        let whole = ["/usr", "/opt"].map(|folder| Some(PathBuf::from(folder)));
        let found = self.find_if(&path, &|entry, _| !whole.contains(&entry.path.as_path()))?;
        (found.entry.verdict() == Verdict::Protected).then_some(found.entry)
    }

    /// The same for what goes to the Trash with its app. There the profile of a browser can go too,
    /// unless a rule of the user keeps it.
    pub(crate) fn kept_from_app(&self, path: &Path) -> Option<&Entry> {
        let kept = self.kept_of_app(path)?;
        let is_own_rule = self.find(path).is_some_and(|found| found.is_user_rule);
        (is_own_rule || !self.has_profile(path)).then_some(kept)
    }

    /// Whether this folder of an app is the profile of a browser, or has one inside, as with Flatpak.
    pub(crate) fn has_profile(&self, folder: &Path) -> bool {
        let mut paths = self.profiles.iter().flat_map(|one| one.paths_in(folder));
        paths.any(|path| is_folder(&path))
    }

    fn main_folders(&self) -> impl Iterator<Item = PathBuf> {
        let main = self.built_in.iter().filter(|entry| entry.is_main_folder());
        main.filter_map(|entry| entry.path.as_path())
    }

    pub(crate) fn is_main_folder(&self, path: &Path) -> bool {
        self.main_folders().any(|folder| folder == path)
    }

    /// Whether this is one, or has one inside.
    pub(crate) fn holds_main_folder(&self, path: &Path) -> bool {
        self.main_folders().any(|folder| folder.starts_with(path))
    }

    /// Whether purgd never lists what is in it.
    pub(crate) fn is_private(&self, path: &Path) -> bool {
        self.find(path).is_some_and(|found| {
            let is_protected = found.entry.verdict() == Verdict::Protected;
            is_protected && !found.is_user_rule && !found.entry.is_main_folder()
        })
    }

    /// Whether the Trash shows what was in this folder: nothing private, and otherwise as in a
    /// scan. `name` is what purgd called it, as a project is no longer there to tell.
    pub(crate) fn opens(&self, folder: &Path, name: Option<&str>) -> bool {
        let is_built = name.is_some_and(|name| {
            let mut builds = BUILT_IN.build.iter();
            builds.any(|build| name.starts_with(&build.entry.name))
        });
        let known = self.find(folder).filter(|found| {
            let entry = found.entry;
            !entry.verdict().stays() && !entry.is_main_folder()
        });
        let opens = known.is_none_or(|found| found.entry.in_parts && found.folder == folder);
        opens && !is_built && !is_version(self, folder) && !self.is_private(folder)
    }

    /// What was here, if that is known from where it was and what purgd called it then.
    pub(crate) fn what_was(&self, path: &Path, name: &str) -> Option<&str> {
        let place = self.find(path).filter(|found| found.folder == path);
        let place = place.map(|found| found.entry);
        let folder = path.file_name()?.to_str()?;
        let builds = BUILT_IN.build.iter();
        let builds = builds.filter(|build| build.folders.iter().any(|name| name == folder));
        let mut all = place.into_iter().chain(builds.map(|build| &build.entry));
        let entry = all.find(|entry| name.starts_with(&entry.name))?;
        Some(&*entry.what).filter(|what| !what.is_empty())
    }

    /// Where people keep AppImages.
    pub(crate) fn image_places(&self) -> impl Iterator<Item = PathBuf> {
        let downloads = self.known().filter(|(entry, _)| entry.is_downloads());
        let downloads = downloads.map(|(_, folder)| folder);
        self.image_places.iter().cloned().chain(downloads)
    }

    /// Where files can be copies of each other, with the rank of each.
    pub(crate) fn copy_places(&self) -> impl Iterator<Item = (usize, PathBuf)> {
        let places = self.built_in.iter();
        let places = places.filter_map(|entry| Some((entry.copy_rank()?, entry.path.as_path()?)));
        places.filter(|(_, path)| {
            let inside = path.strip_prefix(&self.home).ok();
            inside.is_some_and(|inside| {
                !inside.as_os_str().is_empty() && !inside.iter().any(is_hidden)
            })
        })
    }

    fn is_rule(&self, entry: &Entry) -> bool {
        self.rules.iter().any(|rule| std::ptr::eq(rule, entry))
    }

    /// The names of built-in entries that are meant, each once.
    pub(crate) fn names(&self, is_meant: impl Fn(&str) -> bool) -> BTreeSet<&str> {
        let left = &BUILT_IN.leftover;
        let of_system = [&left.apt, &left.dnf, &left.pacman, &left.log, &left.crashes];
        let all = self.built_in.iter().chain(of_system);
        let names = all.map(|entry| &*entry.name);
        names.filter(|name| is_meant(name)).collect()
    }

    /// The places that are the same for everyone, apart from where the user moved them.
    pub(crate) fn known(&self) -> impl Iterator<Item = (&Entry, PathBuf)> {
        let entries = self.built_in.iter();
        entries.filter_map(|entry| Some((entry, entry.path.as_path()?)))
    }

    /// What has to be looked at too, so that a look at only this path judges it like a whole scan.
    /// Without the files that it can be a copy of.
    pub(crate) fn around(&self, path: &Path) -> Option<PathBuf> {
        let has_condition =
            |entry: &&Entry| entry.older_than_days.is_some() || entry.larger_than.is_some();
        let rules: Vec<_> = self.rules.iter().filter(has_condition).collect();
        // Such a rule for a folder around it needs the age and size of all of that folder.
        let is_judged = |folder: &&Path| {
            let at = Pattern::exactly(folder);
            rules.iter().any(|rule| rule.path.covers(&at) == Some(0))
        };
        let outermost = path.ancestors().skip(1).filter(is_judged).last();
        outermost.map(PathBuf::from)
    }

    /// Where the same file can be, if one in this path can be a copy.
    pub(crate) fn copies_around(&self, path: &Path) -> Vec<PathBuf> {
        let is_near = |place: &PathBuf| place.starts_with(path) || path.starts_with(place);
        let places: Vec<_> = self.copy_places().map(|(_, place)| place).collect();
        match places.iter().any(is_near) {
            true => places,
            false => Vec::new(),
        }
    }

    /// The number of this entry among all, whatever its name is.
    pub(crate) fn number_of(&self, entry: &Entry) -> Option<usize> {
        let limits = |entry: &Entry| (entry.older_than_days, entry.larger_than);
        let mut all = self.rules.iter().chain(&self.built_in);
        all.position(|other| other.path == entry.path && limits(other) == limits(entry))
    }

    pub(crate) fn entry(&self, number: usize) -> Option<&Entry> {
        self.rules.iter().chain(&self.built_in).nth(number)
    }

    /// Whether `find` can say something else about a file in this folder than about the folder.
    pub(crate) fn names_files_in(&self, folder: &Path) -> bool {
        let mut entries = self.rules.iter().chain(&self.built_in);
        entries.any(|entry| entry.path.can_be_in(folder))
    }

    /// Much faster than `find`, which can then be left out for nearly everything on the disk.
    pub(crate) fn has_name(&self, name: &OsStr) -> bool {
        let name = Part::Names(vec![name.into()]);
        let entries = self.rules.iter().chain(&self.built_in);
        let mut last = entries.filter_map(|entry| entry.path.parts.last());
        last.any(|part| part.meets(&name))
    }
}

pub(crate) fn capital(name: &str) -> String {
    let mut letters = name.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters).collect()
}

fn protected<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> impl Iterator<Item = &'a Entry> {
    entries
        .into_iter()
        .filter(|entry| entry.verdict() == Verdict::Protected)
}

impl TryFrom<toml::Value> for Days {
    type Error = &'static str;

    fn try_from(value: toml::Value) -> Result<Self, Self::Error> {
        let days = value.as_integer().and_then(|days| days.try_into().ok());
        days.map(Self)
            .ok_or("older-than-days takes a number of days, like 30")
    }
}

impl TryFrom<String> for Size {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let digits = text.trim_end_matches(|c: char| !c.is_ascii_digit());
        let unit = match text[digits.len()..].trim() {
            "kB" => 1_000,
            "MB" => 1_000_000,
            "GB" => 1_000_000_000,
            _ => 0,
        };
        let size = digits.parse::<u64>().ok().and_then(|n| n.checked_mul(unit));
        let size = size.filter(|size| *size > 0).map(Self);
        size.ok_or_else(|| format!("“{text}” must be a size like 500 MB, in kB, MB or GB"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Home;

    #[test]
    fn only_all_of_usr_and_opt_is_no_reason_to_keep_an_app() {
        let home = Home::new("/opt/app/home".into());
        let catalog = Catalog::new(&home, Family::Apt);
        for root in ["/", "/a/root"] {
            let kept = |path: &str| {
                let kept = catalog.kept_in_system(&Path::new(root).join(path), Path::new(root));
                kept.map(|entry| &*entry.name)
            };
            assert_eq!(kept("usr/local/lib/app"), None);
            assert_eq!(kept("opt/app"), None);
            assert_eq!(kept("etc/app"), Some("System settings"));
            assert_eq!(kept("var/lib/docker/app"), Some("Docker data"));
            assert!(kept("opt/app/home/.ssh").is_some());
        }
    }
}
