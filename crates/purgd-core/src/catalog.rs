//! What is this folder? The built-in catalog, and the user's own rules.

mod pattern;

use std::cmp::Reverse;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::{env, fmt, fs};

use serde::Deserialize;
use toml::Spanned;

use crate::platform::Family;
pub(crate) use pattern::Part;
pub use pattern::Pattern;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Safe,
    /// Safe under the entry's condition.
    SafeIf,
    Review,
    Keep,
    Protected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Clean {
    #[default]
    Trash,
    /// The user has to run `tool_command`. purgd never does.
    Tool,
}

/// One known location. A user's rule only needs a path, and a verdict or
/// `protect`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields, default)]
pub struct Entry {
    pub name: String,
    pub path: Pattern,
    verdict: Option<Verdict>,
    pub what: String,
    pub if_removed: String,
    pub comes_back: bool,
    pub condition: Option<String>,
    pub clean: Clean,
    pub tool_command: Option<String>,
    pub families: Option<Vec<Family>>,
    /// The name in `user-dirs.dirs` that says where it really is.
    user_dir: Option<String>,
    /// Only for user rules, like the two below.
    protect: bool,
    pub older_than_days: Option<u32>,
    pub larger_than: Option<Size>,
}

/// A number of bytes, written like `500 MB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Size(pub u64);

/// Folders that are always protected and never listed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sensitive {
    r#in: Vec<Pattern>,
    names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltIn {
    sensitive: Vec<Sensitive>,
    entry: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    #[serde(default)]
    entry: Vec<Spanned<Entry>>,
}

static BUILT_IN: LazyLock<BuiltIn> = LazyLock::new(|| {
    toml::from_str(include_str!("../catalog.toml")).expect("tests check the built-in catalog")
});

/// The sensitive folders of any home. The last part has the names.
pub(crate) static SENSITIVE: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let groups = BUILT_IN.sensitive.iter();
    let patterns = groups.flat_map(|group| group.r#in.iter().map(|place| place.join(&group.names)));
    patterns.collect()
});

pub struct Catalog {
    home: PathBuf,
    built_in: Vec<Entry>,
    rules: Vec<Entry>,
    rules_error: Option<RulesError>,
}

#[derive(Debug)]
pub struct Match<'a> {
    pub entry: &'a Entry,
    /// The folder that the entry is about: the path itself or one around it.
    pub folder: PathBuf,
    pub is_user_rule: bool,
    /// A rule of the user calls this safe, but the built-in catalog doesn't, for
    /// all of it or for something inside.
    pub user_override: bool,
    /// Something inside may be protected, so it can't be cleaned as a whole.
    pub holds_protected: bool,
}

/// Why the user's rules can't be used.
#[derive(Debug)]
pub struct RulesError(String);

/// Whether `path` is itself a sensitive folder of this home.
pub(crate) fn is_sensitive(path: &Path, home: &Path) -> bool {
    let is_at = |inside: &Path| {
        let inside = Pattern::exactly(inside);
        let mut places = SENSITIVE.iter().map(|sensitive| sensitive.covers(&inside));
        places.any(|up| up == Some(0))
    };
    path.strip_prefix(home).is_ok_and(is_at)
}

impl Entry {
    pub fn verdict(&self) -> Verdict {
        let verdict = if self.protect { None } else { self.verdict };
        // Without a verdict it can only be a rule that protects.
        verdict.unwrap_or(Verdict::Protected)
    }
}

impl Catalog {
    /// The built-in catalog for one home folder on this kind of distro. `config` is
    /// that home's [`config_folder`].
    pub fn new(home: &Path, family: Family, config: &Path) -> Self {
        let user_dirs = fs::read(config.join("user-dirs.dirs")).ok();
        let user_dirs = user_dirs.map(|text| String::from_utf8_lossy(&text).into_owned());
        let applies = |e: &&Entry| e.families.as_ref().is_none_or(|f| f.contains(&family));
        let entries = BUILT_IN.entry.iter().filter(applies).cloned();
        let sensitive = SENSITIVE.iter().map(|path| Entry {
            name: "Keys, passwords or a browser profile".into(),
            path: path.clone(),
            verdict: Some(Verdict::Protected),
            what: "Private data. purgd only looks at its size".into(),
            if_removed: "You may lose passwords, keys or access for good".into(),
            ..Entry::default()
        });
        let built_in = entries.chain(sensitive).filter_map(|mut entry| {
            entry.path = match (&entry.user_dir, &user_dirs) {
                (Some(key), Some(text)) => {
                    // The home itself is how a user says that they don't want this folder.
                    let folder = user_dir(text, key, home).filter(|f| !home.starts_with(f))?;
                    Pattern::exactly(&folder)
                }
                _ => entry.path.resolve(home),
            };
            Some(entry)
        });
        Self {
            home: home.to_owned(),
            built_in: built_in.collect(),
            rules: Vec::new(),
            rules_error: None,
        }
    }

    /// Reads the user's rules. It is fine if there is no file. If there is an error,
    /// none of them are used: see [`rules_error`](Self::rules_error).
    pub fn load_rules(&mut self, path: &Path) {
        let result = self.read_rules(path);
        (self.rules, self.rules_error) = match result {
            Ok(rules) => (rules, None),
            Err(error) => (Vec::new(), Some(error)),
        };
    }

    /// While there is one, scanning is fine but nothing may be cleaned: the rules
    /// that aren't used could protect it.
    pub fn rules_error(&self) -> Option<&RulesError> {
        self.rules_error.as_ref()
    }

    fn read_rules(&self, path: &Path) -> Result<Vec<Entry>, RulesError> {
        let error = |line: Option<usize>, message: &str| {
            let line = line.map_or(String::new(), |line| format!(", line {line}"));
            RulesError(format!("{}{line}: {message}.", path.display()))
        };
        let text = match fs::read_to_string(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            result => result.map_err(|e| error(None, &e.to_string()))?,
        };
        let line = |start: usize| Some(text[..start].matches('\n').count() + 1);
        let rules: Rules = toml::from_str(&text)
            .map_err(|e| error(e.span().and_then(|span| line(span.start)), e.message()))?;
        let checked = rules.entry.into_iter().map(|rule| {
            let start = rule.span().start;
            let rule = self.check(rule.into_inner());
            rule.map_err(|message| error(line(start), &message))
        });
        checked.collect()
    }

    /// Checks a user's rule, and fills in the home folder.
    fn check(&self, mut rule: Entry) -> Result<Entry, String> {
        rule.path = rule.path.resolve(&self.home);
        if !rule.path.is_inside(&Pattern::exactly(&self.home)) {
            return Err("the path must be inside your home folder".into());
        }
        if rule.clean == Clean::Tool || rule.tool_command.is_some() || rule.user_dir.is_some() {
            return Err("a rule can't have clean, tool-command or user-dir".into());
        }
        if rule.protect == rule.verdict.is_some() {
            return Err("a rule needs either a verdict or protect = true".into());
        }
        if rule.verdict == Some(Verdict::SafeIf) && rule.condition.is_none() {
            return Err("a rule with the verdict safe-if needs a condition".into());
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

    /// The entry for a path. `None` if it is unknown, and then it must never be
    /// offered for cleaning. In this order: anything that protects it, the user's
    /// rules, the built-in catalog. Of several, the one with the most names in its
    /// path wins, then the most parts of names, the fewest `**`, and the first in the
    /// file.
    pub fn find<'a>(&'a self, path: &Path) -> Option<Match<'a>> {
        // Such a path could lead out of the folder that it seems to be in.
        if path.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let at = Pattern::exactly(path);
        let best = |entries: &mut dyn Iterator<Item = &'a Entry>| {
            let covering = entries.filter_map(|entry| Some((entry, entry.path.covers(&at)?)));
            // Of equals, `min` picks the first.
            covering.min_by_key(|(entry, _)| Reverse(entry.path.precision()))
        };
        let all = || self.rules.iter().chain(&self.built_in);
        let built_in = best(&mut self.built_in.iter());
        let found = best(&mut protected(all())).or_else(|| best(&mut self.rules.iter()));
        let (entry, up) = found.or(built_in)?;
        let folder = path.ancestors().nth(up)?.to_owned();

        let at = Pattern::exactly(&folder);
        let reaches = |entry: &&Entry| at.can_hold(&entry.path);
        let is_safe = |entry: &Entry| matches!(entry.verdict(), Verdict::Safe | Verdict::SafeIf);
        let is_user_rule = self.rules.iter().any(|rule| std::ptr::eq(rule, entry));
        let inside = self.built_in.iter().filter(reaches);
        let mut doubts = inside.chain(built_in.map(|(entry, _)| entry));
        Some(Match {
            entry,
            folder,
            is_user_rule,
            user_override: is_user_rule && is_safe(entry) && doubts.any(|entry| !is_safe(entry)),
            holds_protected: protected(all()).any(|entry| reaches(&entry)),
        })
    }
}

/// Where the programs of the user running purgd keep their settings.
pub fn config_folder(home: &Path) -> PathBuf {
    let folder = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    // The spec says to ignore relative paths.
    let folder = folder.filter(|folder| folder.is_absolute());
    folder.unwrap_or_else(|| home.join(".config"))
}

/// Finds a line like `XDG_MUSIC_DIR="$HOME/Musik"`.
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

impl fmt::Display for RulesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Your rules can't be used, so nothing is cleaned until this is fixed. ")?;
        f.write_str(&self.0)
    }
}

impl std::error::Error for RulesError {}
