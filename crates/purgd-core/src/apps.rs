//! Apps with an entry in the menu that a package tool can remove, and which folders in the home are
//! theirs. What isn't certain is left out.

mod apt;
mod flatpak;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::dpkg::Status;
use crate::failure::{Failure, Reason};
use crate::key_file::KeyFile;
use crate::platform::{Home, Mount, OpenFiles};
use crate::run::{Ended, in_terminal};

type Result<T, E = Failure> = std::result::Result<T, E>;

/// What installed an app, so it also removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    Apt,
    /// For everyone on this computer.
    Flatpak,
    /// Only for this user.
    FlatpakUser,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// As in the menu.
    pub name: String,
    pub tool: Tool,
    /// What the tool calls it: `slack-desktop` or `com.slack.Slack`.
    pub package: String,
    /// Empty if nobody says.
    pub version: String,
    /// In lower case. A folder with one of these can be its own.
    #[serde(skip)]
    names: BTreeSet<String>,
    /// All that the user can call it, in lower case.
    #[serde(skip)]
    called: BTreeSet<String>,
    /// Its entry in the menu, or the folder that Flatpak has it in.
    #[serde(skip)]
    pub(crate) place: PathBuf,
}

/// An app in the log, so that what it left can still be found later.
#[derive(Serialize, Deserialize)]
pub(crate) struct Logged {
    #[serde(flatten)]
    app: App,
    names: BTreeSet<String>,
}

/// An app that is about to go, or is gone already.
#[derive(Debug)]
pub struct Leaving {
    pub app: App,
    pub is_gone: bool,
    /// Other packages that need it, and apps in the same package.
    pub others: Vec<String>,
    pub(crate) bytes: u64,
    pub(crate) newest: i64,
    pub(crate) in_use: BTreeSet<String>,
    /// Exactly what the tool is told to remove.
    parts: Vec<String>,
}

/// A folder of an app, right in one of the places where apps keep their data.
pub(crate) struct Folder {
    pub path: PathBuf,
    pub is_cache: bool,
    /// Only its name says whose it is.
    pub is_by_name: bool,
}

/// Where to look.
#[derive(Clone, Copy)]
pub struct Computer<'c> {
    pub root: &'c Path,
    pub home: &'c Home,
    pub mounts: &'c [Mount],
}

/// All that is installed.
pub(crate) struct Installed {
    pub apps: Vec<App>,
    /// For each name, what has it: an id of an app or a package, or the path of an entry.
    owners: BTreeMap<String, BTreeSet<String>>,
    dpkg: Status,
}

/// What an entry in the menu says.
struct Entry {
    names: BTreeSet<String>,
    name: String,
    called: BTreeSet<String>,
    program: String,
    /// Not in the menu, such as one page of the settings.
    is_hidden: bool,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Flatpak | Self::FlatpakUser => "Flatpak",
        }
    }

    /// What the user can run instead.
    pub(crate) fn command(self, package: &str) -> String {
        match self {
            Self::Apt => format!("sudo apt remove {package}"),
            Self::Flatpak => format!("flatpak uninstall --system {package}"),
            Self::FlatpakUser => format!("flatpak uninstall --user {package}"),
        }
    }
}

impl From<App> for Logged {
    fn from(app: App) -> Self {
        let names = app.names.clone();
        Self { app, names }
    }
}

impl From<Logged> for App {
    fn from(Logged { app, names }: Logged) -> Self {
        Self { names, ..app }
    }
}

impl App {
    /// No other app has it: `apt:slack-desktop`.
    pub fn id(&self) -> String {
        let tool = match self.tool {
            Tool::Apt => "apt",
            Tool::Flatpak => "flatpak",
            Tool::FlatpakUser => "flatpak-user",
        };
        format!("{tool}:{}", self.package)
    }

    pub(crate) fn is_called(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.called.contains(&text) || self.id().to_lowercase() == text
    }

    /// Whether the tool still has any of it.
    fn is_there(&self, computer: Computer) -> bool {
        match self.tool {
            Tool::Apt => apt::is_there(&self.package, &Status::read(computer.root)),
            _ => flatpak::is_there(self, computer),
        }
    }

    /// Whether its files in the home are still in use. Asked again right before they go.
    pub(crate) fn needs_files(&self, computer: Computer) -> bool {
        let is_elsewhere = self.tool != Tool::Apt && flatpak::is_elsewhere(self, computer);
        is_elsewhere || self.is_there(computer)
    }
}

impl Leaving {
    fn gone(app: App) -> Self {
        Self {
            app,
            is_gone: true,
            others: Vec::new(),
            bytes: 0,
            newest: 0,
            in_use: BTreeSet::new(),
            parts: Vec::new(),
        }
    }

    /// In a list, about the row of the app.
    pub fn about(&self) -> String {
        let App { tool, package, .. } = &self.app;
        let start = format!("{package} from {}", tool.name());
        match &self.others[..] {
            _ if self.is_gone => format!("{start}, removed already"),
            [] => format!("{start}, nothing else needs it"),
            others => format!("{start}, these go too: {}", others.join(", ")),
        }
    }

    /// If a program of it runs.
    pub fn why_not_now(&self) -> Option<Reason> {
        let programs: Vec<_> = self.in_use.iter().cloned().collect();
        (!programs.is_empty()).then_some(Reason::InUse(programs))
    }

    /// Asks the system for the password if that is needed, and removes exactly what was shown.
    /// The question can have been open for long, so everything is looked at again. `on_start` is
    /// called once it must not be stopped any more.
    pub(crate) fn remove(
        &self,
        computer: Computer,
        stop: &AtomicBool,
        on_start: &dyn Fn(),
    ) -> Result<()> {
        let App {
            name,
            tool,
            package,
            ..
        } = &self.app;
        // Another one can have taken it along.
        if !self.app.is_there(computer) {
            return Ok(());
        }
        let open = OpenFiles::current()?;
        let installed = Installed::read(computer);
        let now = installed.leaving(&self.app, computer, &open, &mut BTreeSet::new(), stop)?;
        if let Some(why) = now.why_not_now() {
            return Err(why.into());
        }
        // Also only those that another one took along may be missing.
        let shown = self.parts.iter().filter(|part| match tool {
            Tool::Apt => apt::is_there(apt::name_of(part), &installed.dpkg),
            _ => true,
        });
        if shown.collect::<BTreeSet<_>>() != now.parts.iter().collect() {
            let error = format!("What goes with {name} has changed since it was shown.");
            return Err(Failure::new(error, "Run purgd remove again."));
        }
        let ended = match tool {
            Tool::Apt => apt::remove(&now.parts, computer.root, on_start),
            _ => flatpak::remove(&now.parts, *tool, computer.root, on_start),
        };
        let ended = ended.map_err(|error| Failure::new(format!("{error}."), ""))?;
        let is_there = self.app.is_there(computer);
        match ended {
            Ended { code: Some(0), .. } if !is_there => Ok(()),
            // What pkexec says if the user cancels, or may not do this.
            Ended {
                code: Some(126),
                is_started: false,
                ..
            } => Err(Failure::new(
                "The question for the password was cancelled.",
                "",
            )),
            Ended {
                code: Some(127),
                is_started: false,
                ..
            } => Err(Failure::new("Your system didn't allow it.", "")),
            Ended { code: None, .. } => Err(Failure::new("It was stopped.", "")),
            Ended { complaint, .. } => {
                let error = format!("{} couldn't remove {name}.", tool.name());
                let next = match complaint.trim_end_matches('.') {
                    "" => "See what it says.".to_owned(),
                    complaint => format!("{complaint}. See all of it."),
                };
                Err(Failure::with_command(error, next, tool.command(package)))
            }
        }
    }
}

impl Installed {
    pub fn read(computer: Computer) -> Self {
        let mut installed = Self {
            apps: Vec::new(),
            owners: BTreeMap::new(),
            dpkg: Status::read(computer.root),
        };
        apt::add_all(&mut installed, computer.root);
        flatpak::add_all(&mut installed, computer);
        installed.add_others(computer);
        installed.apps.sort_by_cached_key(App::id);
        installed
    }

    fn own(&mut self, names: impl IntoIterator<Item = String>, owner: &str) {
        for name in names {
            let owners = self.owners.entry(name).or_default();
            owners.insert(owner.to_owned());
        }
    }

    /// Entries and programs that belong to no package. Such an app can have a folder with the same
    /// name.
    fn add_others(&mut self, computer: Computer) {
        let folders = [
            computer.home.data().join("applications"),
            computer.root.join("usr/local/share/applications"),
        ];
        let known: BTreeSet<_> = self.apps.iter().map(|app| app.place.clone()).collect();
        let known: BTreeSet<_> = known.iter().filter_map(|place| place.file_name()).collect();
        let mut others = Vec::new();
        for path in folders.iter().flat_map(|folder| entries_in(folder)) {
            // With the same name it is the user's own version of that entry.
            if !path.file_name().is_some_and(|name| known.contains(name))
                && let Some(mut entry) = Entry::read(&path)
            {
                // A shortcut to something in a package says nothing about that.
                if entry.program.starts_with('/') && !entry.program.starts_with("/usr/bin/") {
                    entry.names.extend(program_name(&entry.program));
                }
                others.push((entry.names, path.display().to_string()));
            }
        }
        let home = &computer.home.path;
        let programs = [".local/bin", ".cargo/bin", "bin"].map(|folder| home.join(folder));
        let more = ["usr/local/bin", "snap/bin"].map(|folder| computer.root.join(folder));
        for path in programs
            .iter()
            .chain(&more)
            .filter_map(|folder| fs::read_dir(folder).ok())
        {
            others.extend(path.flatten().map(|file| {
                let name = file.file_name().to_string_lossy().to_lowercase();
                ([name].into(), file.path().display().to_string())
            }));
        }
        for (names, path) in others {
            self.own(names, &path);
        }
    }

    /// Fails with a reason if the app has to stay. What several take along only counts once, so
    /// packages that are `counted` already add no bytes.
    pub fn leaving(
        &self,
        app: &App,
        computer: Computer,
        open: &OpenFiles,
        counted: &mut BTreeSet<String>,
        stop: &AtomicBool,
    ) -> Result<Leaving> {
        match app.tool {
            Tool::Apt => apt::leaving(app, self, computer.root, open, counted, stop),
            _ => flatpak::leaving(app, computer, open),
        }
    }

    /// The package with this name, if apt or dpkg stopped halfway. Then it is in no menu.
    pub fn is_partly_there(&self, package: &str) -> bool {
        let is_whole = self.dpkg.installed().any(|one| one.package.name == package);
        let mut names = self.dpkg.states().map(|(name, _)| name);
        !is_whole && names.any(|name| name == package) && apt::is_there(package, &self.dpkg)
    }

    /// Those that left something behind, as far as there is proof that they were here: the package
    /// database, a folder that only Flatpak makes, and what purgd removed itself.
    pub fn gone(&self, removed: Vec<App>, computer: Computer) -> Vec<Leaving> {
        let known = removed.into_iter();
        let left = apt::left(&self.dpkg).chain(flatpak::left(computer));
        let mut seen = BTreeSet::new();
        let gone = known.chain(left).filter(|app| {
            // The one from the log comes first, as it has the real name.
            let is_new = seen.insert((app.tool.name(), app.package.clone()));
            is_new && !app.needs_files(computer)
        });
        gone.map(Leaving::gone).collect()
    }

    /// The folders in the home that are of this app and of no other.
    pub fn folders(&self, app: &App, computer: Computer, catalog: &Catalog) -> Vec<Folder> {
        let home = computer.home;
        if app.tool != Tool::Apt {
            return flatpak::folder(app, computer).into_iter().collect();
        }
        let id = app.id();
        let is_own = |name: &OsStr| {
            let name = name.to_string_lossy().to_lowercase();
            let owners = self.owners.get(&name).into_iter().flatten();
            app.names.contains(&name) && owners.into_iter().all(|owner| *owner == id)
        };
        // In these, Flatpak and Snap say whose a folder is.
        let others = [".var/app", "snap"].map(|place| home.path.join(place));
        let places = catalog.app_places.iter();
        let places = places.filter(|place| !others.contains(place));
        let folders = places.flat_map(|place| {
            let entries = fs::read_dir(place).into_iter().flatten().flatten();
            let own = entries.filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_dir()) && is_own(&entry.file_name())
            });
            own.map(|entry| Folder {
                path: entry.path(),
                is_cache: *place == home.cache(),
                is_by_name: true,
            })
        });
        folders.collect()
    }
}

impl Entry {
    /// `None` if it isn't about an app.
    fn read(path: &Path) -> Option<Self> {
        // It can be a link. A pipe must not block.
        fs::metadata(path).ok().filter(|meta| meta.is_file())?;
        let text = fs::read(path).ok()?;
        let file = KeyFile::parse(&String::from_utf8_lossy(&text));
        let get = |key| file.get("Desktop Entry", key).unwrap_or_default();
        if get("Type") != "Application" {
            return None;
        }
        let id = path.file_stem()?.to_string_lossy().to_lowercase();
        let window = get("StartupWMClass").to_lowercase();
        let names = [id, window].into_iter().filter(|name| !name.is_empty());
        let names: BTreeSet<_> = names.collect();
        // In every language.
        let titles = file.keys.iter().filter(|[group, key, _]| {
            group == "Desktop Entry" && (key == "Name" || key.starts_with("Name["))
        });
        let titles = titles.map(|[_, _, name]| name.to_lowercase());
        let is_true = |key| get(key) == "true";
        Some(Self {
            called: titles.chain(names.clone()).collect(),
            names,
            name: get("Name").to_owned(),
            program: program(get("Exec")).to_owned(),
            is_hidden: is_true("NoDisplay") || is_true("Hidden") || get("Name").is_empty(),
        })
    }
}

/// The program in an `Exec` line, also after `env A=b`.
fn program(line: &str) -> &str {
    let mut rest = line.trim();
    loop {
        let (word, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => rest.split_once(' ').unwrap_or((rest, "")),
        };
        let is_before = word == "env" || word == "/usr/bin/env" || word.contains('=');
        if !is_before || after.is_empty() {
            return word;
        }
        rest = after.trim_start();
    }
}

fn program_name(program: &str) -> Option<String> {
    let name = Path::new(program).file_name()?;
    Some(name.to_string_lossy().to_lowercase())
}

fn entries_in(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let paths = entries.map(|entry| entry.path());
    let is_entry = |path: &PathBuf| path.extension().is_some_and(|end| end == "desktop");
    paths.filter(is_entry).collect()
}

/// Runs the tool, with the parts at the end of the words.
fn run(
    program: &Path,
    words: &[&str],
    parts: &[String],
    real: Option<&str>,
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    let words = words.iter().map(AsRef::as_ref);
    let words: Vec<&OsStr> = words.chain(parts.iter().map(AsRef::as_ref)).collect();
    in_terminal(program, &words, real, on_start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_of_an_entry() {
        for (line, name) in [
            ("slack %U", "slack"),
            ("/usr/bin/slack --a=b", "/usr/bin/slack"),
            ("env A=b C=d slack %U", "slack"),
            ("/usr/bin/env A=b slack", "slack"),
            ("\"/opt/My App/app\" %U", "/opt/My App/app"),
            ("", ""),
        ] {
            assert_eq!(program(line), name, "{line}");
        }
    }
}
