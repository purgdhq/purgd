mod pattern;

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use toml::Spanned;

use crate::assess::Build;
use crate::copies::Copies;
use crate::downloads::Downloads;
use crate::failure::{BAD_RULES, Failure};
use crate::leftovers::versions::{self, Placed, Tool};
use crate::platform::{Family, Home, is_hidden};
pub use pattern::Pattern;
pub(crate) use pattern::{Part, is_like};

/// What may happen to something, from the most to the least.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Clean {
    #[default]
    Trash,
    /// The user has to run `tool_command`. purgd never does.
    Tool,
    NeverWhole,
}

/// One known location: where it is, what it is and what may happen to it. A user's rule is one too.
/// It only needs a path, and a verdict or `protect`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
#[serde(rename_all(deserialize = "kebab-case"))]
pub struct Entry {
    pub name: String,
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
    /// Whether the app does well without any one of the things right inside. Then each can go alone.
    #[serde(skip_serializing)]
    pub in_parts: bool,
    /// Build output that can be made again. A tick in the list is enough, although it is Review.
    #[serde(skip_serializing)]
    pub tick_in_list: bool,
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
    names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuiltIn {
    #[serde(rename = "app-places")]
    app_places: Vec<Pattern>,
    #[serde(rename = "image-places")]
    image_places: Vec<Pattern>,
    sensitive: Vec<Sensitive>,
    pub entry: Vec<Entry>,
    pub build: Vec<Build>,
    pub leftover: Leftovers,
    pub version: Vec<Tool>,
    pub downloads: Downloads,
    pub copies: Copies,
    pub app: OfApps,
}

/// What `purgd remove` shows.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfApps {
    pub itself: Entry,
    pub file: Entry,
    pub menu: Entry,
    pub data: Entry,
    pub cache: Entry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Leftovers {
    pub snap: Entry,
    pub flatpak: Entry,
    pub kernel: Entry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    #[serde(default)]
    entry: Vec<Spanned<Entry>>,
}

pub(crate) static BUILT_IN: LazyLock<BuiltIn> = LazyLock::new(|| {
    toml::from_str(include_str!("../catalog.toml")).expect("tests check the built-in catalog")
});

/// The last part of each has the names.
pub(crate) static SENSITIVE: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let groups = BUILT_IN.sensitive.iter();
    let patterns = groups.flat_map(|group| group.r#in.iter().map(|place| place.join(&group.names)));
    patterns.collect()
});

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
    image_places: Vec<PathBuf>,
    pub(crate) versions: Vec<Placed>,
    built_in: Vec<Entry>,
    rules: Vec<Entry>,
    rules_path: Option<PathBuf>,
    rules_error: Option<RulesError>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RulesError {
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    pub line: Option<usize>,
    /// That line, and which bytes of it are wrong.
    pub text: String,
    pub wrong: Range<usize>,
    pub message: String,
}

impl std::fmt::Display for RulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl From<&RulesError> for Failure {
    fn from(error: &RulesError) -> Self {
        let line = error.line.map(|line| format!(", line {line}"));
        let (path, line) = (error.path.display(), line.unwrap_or_default());
        Self::new(BAD_RULES, format!("{path}{line}: {}.", error.message))
    }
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
            app_places: exact(&BUILT_IN.app_places, home)
                // With settings right in the home, everything there would be of an app.
                .filter(|place| !home.path.starts_with(place))
                .collect(),
            image_places: exact(&BUILT_IN.image_places, home).collect(),
            versions: versions::placed(&trusted),
            built_in,
            rules: Vec::new(),
            rules_path: None,
            rules_error: None,
        }
    }

    /// If there is an error, no rules are used: see [`rules_error`](Self::rules_error).
    pub fn load_rules(&mut self, path: &Path) {
        self.rules_path = Some(path.to_owned());
        let result = self.read_rules(path);
        (self.rules, self.rules_error) = match result {
            Ok(rules) => (rules, None),
            Err(error) => (Vec::new(), Some(error)),
        };
    }

    pub(crate) fn reloaded(&self) -> Self {
        let mut catalog = self.clone();
        if let Some(path) = &self.rules_path {
            catalog.load_rules(path);
        }
        catalog
    }

    /// While there is one, nothing may be cleaned: the rules that aren't used could protect it.
    pub fn rules_error(&self) -> Option<&RulesError> {
        self.rules_error.as_ref()
    }

    fn read_rules(&self, path: &Path) -> Result<Vec<Entry>, RulesError> {
        let unreadable = |e: std::io::Error| RulesError {
            path: path.to_owned(),
            line: None,
            text: String::new(),
            wrong: 0..0,
            message: e.to_string(),
        };
        let text = match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            result => result.map_err(unreadable)?,
        };
        let line = |at: usize| text[..at].matches('\n').count() + 1;
        let error = |span: Range<usize>, message: &str| {
            let start = text[..span.start].rfind('\n').map_or(0, |at| at + 1);
            let shown = text[start..].lines().next().unwrap_or_default();
            let end = |at: usize| (at - start).min(shown.len());
            RulesError {
                path: path.to_owned(),
                line: Some(line(span.start)),
                text: shown.to_owned(),
                wrong: end(span.start)..end(span.end),
                message: message.to_owned(),
            }
        };
        let rules: Rules = toml::from_str(&text)
            .map_err(|e| error(e.span().unwrap_or(text.len()..text.len()), e.message()))?;
        let checked = rules.entry.into_iter().map(|rule| {
            let span = rule.span();
            let mut rule = self.check(rule.into_inner());
            if let Ok(rule) = &mut rule
                && rule.name.is_empty()
            {
                rule.name = format!("Your rule on line {}", line(span.start));
            }
            rule.map_err(|message| error(span, &message))
        });
        checked.collect()
    }

    fn check(&self, mut rule: Entry) -> Result<Entry, String> {
        rule.path = rule.path.resolve(&self.home);
        if !rule.path.is_inside(&Pattern::exactly(&self.home)) {
            return Err("the path must be inside your home folder".into());
        }
        let is_built_in = rule.user_dir.is_some()
            || !rule.known.is_empty()
            || rule.variable.is_some()
            || rule.families.is_some()
            || rule.in_parts
            || rule.tick_in_list;
        if rule.clean == Clean::Tool || rule.tool_command.is_some() || is_built_in {
            return Err(
                "a rule can't have clean, tool-command, user-dir, known, variable, families, \
                 in-parts or tick-in-list"
                    .into(),
            );
        }
        if rule.protect == rule.verdict.is_some() {
            return Err("a rule needs either a verdict or protect = true".into());
        }
        if rule.verdict == Some(Verdict::SafeIf) {
            if rule.condition.is_none() {
                return Err("a rule with the verdict safe-if needs a condition".into());
            }
            // purgd can't check what the user wrote there.
            rule.verdict = Some(Verdict::Review);
        }
        let clash = protected(&self.built_in)
            .find(|entry| rule.path.is_inside(&entry.path) || rule.path.can_hold(&entry.path));
        match clash.filter(|_| rule.verdict() != Verdict::Protected) {
            Some(entry) => Err(format!(
                "this is or includes “{}”, which is always protected",
                entry.name
            )),
            None => Ok(rule),
        }
    }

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

    fn main_folders(&self) -> impl Iterator<Item = PathBuf> {
        let main = self.known().filter(|(entry, _)| entry.is_main_folder());
        main.map(|(_, folder)| folder)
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

    /// Whether a file is right in Downloads, where its name says what it is. See safety rule 3.
    pub(crate) fn is_explained_by_name(&self, file: &Path) -> bool {
        let mut downloads = self.known().filter(|(entry, _)| entry.is_downloads());
        downloads.any(|(_, folder)| file.parent() == Some(&*folder))
    }

    /// Where people keep AppImages.
    pub(crate) fn image_places(&self) -> impl Iterator<Item = PathBuf> {
        let downloads = self.known().filter(|(entry, _)| entry.is_downloads());
        let downloads = downloads.map(|(_, folder)| folder);
        self.image_places.iter().cloned().chain(downloads)
    }

    /// Where files can be copies of each other, with the rank of each.
    pub(crate) fn copy_places(&self) -> impl Iterator<Item = (usize, PathBuf)> {
        let places = self.known();
        let places = places.filter_map(|(entry, path)| Some((entry.copy_rank()?, path)));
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
        let names = self.built_in.iter().map(|entry| &*entry.name);
        names.filter(|name| is_meant(name)).collect()
    }

    /// The places that are the same for everyone, apart from where the user moved them.
    pub(crate) fn known(&self) -> impl Iterator<Item = (&Entry, PathBuf)> {
        let entries = self.built_in.iter();
        entries.filter_map(|entry| Some((entry, entry.path.as_path()?)))
    }

    /// What has to be looked at too, so that a look at only this path judges it like a whole scan.
    pub(crate) fn around(&self, path: &Path) -> Vec<PathBuf> {
        let has_condition =
            |entry: &&Entry| entry.older_than_days.is_some() || entry.larger_than.is_some();
        let rules: Vec<_> = self.rules.iter().filter(has_condition).collect();
        // Such a rule for a folder around it needs the age and size of all of that folder.
        let is_judged = |folder: &&Path| {
            let at = Pattern::exactly(folder);
            rules.iter().any(|rule| rule.path.covers(&at) == Some(0))
        };
        let outermost = path.ancestors().skip(1).filter(is_judged).last();
        let mut around: Vec<_> = outermost.map(PathBuf::from).into_iter().collect();
        // What is in these is compared with each other.
        let is_near = |place: &Path| place.starts_with(path) || path.starts_with(place);
        let places: Vec<_> = self.copy_places().map(|(_, place)| place).collect();
        if places.iter().any(|place| is_near(place)) {
            around.extend(places);
        }
        around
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
