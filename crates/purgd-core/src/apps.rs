//! Apps with an entry in the menu that a package tool can remove, and which folders in the home are
//! theirs. What isn't certain is left out.

pub(crate) mod appimage;
mod apt;
mod dnf;
mod flatpak;
mod package;
mod pacman;
mod snap;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rustix::process::geteuid;
use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::clean::{Watch, check_unused};
use crate::dpkg::Status;
use crate::failure::{Failure, Reason, quote};
use crate::key_file::KeyFile;
use crate::platform::{Home, Mount, OpenFiles};
use crate::run::{Ended, as_root, in_terminal};
use crate::walker::{Scan, Walk};

type Result<T, E = Failure> = std::result::Result<T, E>;

/// What installed an app, so it also removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tool {
    /// None: it is a file that the user has.
    AppImage,
    Apt,
    Dnf,
    /// For everyone on this computer.
    Flatpak,
    /// Only for this user.
    FlatpakUser,
    Pacman,
    Snap,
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
    /// What the tool deletes of its data. `None` if it leaves that.
    pub data: Option<Data>,
    /// Other people have a home here, and the tool deletes their data of it too.
    pub has_other_people: bool,
    pub(crate) bytes: u64,
    pub(crate) newest: i64,
    pub(crate) in_use: BTreeSet<String>,
    /// Exactly what the tool is told to remove.
    parts: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct Data {
    pub bytes: u64,
    /// purgd can't read some of it, so there is more.
    pub has_unseen: bool,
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
    pub catalog: &'c Catalog,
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
    /// The snap that it is of. Mostly empty.
    snap: String,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Self::AppImage => "AppImage",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Flatpak | Self::FlatpakUser => "Flatpak",
            Self::Pacman => "pacman",
            Self::Snap => "Snap",
        }
    }

    /// What the user can run instead.
    pub(crate) fn command(self, package: &str) -> String {
        match self {
            Self::AppImage => format!("gio trash {}", quote(package)),
            Self::Apt => format!("sudo apt remove {package}"),
            Self::Dnf => format!("sudo dnf remove {package}"),
            Self::Flatpak => format!("flatpak uninstall --system {package}"),
            Self::FlatpakUser => format!("flatpak uninstall --user {package}"),
            Self::Pacman => format!("sudo pacman -R {package}"),
            Self::Snap => format!("sudo snap remove {package}"),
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
    fn new(tool: Tool, package: impl Into<String>) -> Self {
        Self {
            name: String::new(),
            tool,
            package: package.into(),
            version: String::new(),
            names: BTreeSet::new(),
            called: BTreeSet::new(),
            place: PathBuf::new(),
        }
    }

    /// No other app has it: `apt:slack-desktop`.
    pub fn id(&self) -> String {
        let tool = match self.tool {
            Tool::AppImage => "appimage",
            Tool::Apt => "apt",
            Tool::Dnf => "dnf",
            Tool::Flatpak => "flatpak",
            Tool::FlatpakUser => "flatpak-user",
            Tool::Pacman => "pacman",
            Tool::Snap => "snap",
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
            Tool::AppImage => appimage::is_there(self),
            Tool::Apt => apt::is_there(&self.package, &Status::read(computer.root)),
            Tool::Dnf => dnf::is_there(&self.package, computer.root),
            Tool::Pacman => pacman::is_there(&self.package, computer.root),
            Tool::Snap => snap::is_there(&self.package, computer.root),
            _ => flatpak::is_there(self, computer),
        }
    }

    /// Whether its files in the home are still in use. Asked again right before they go.
    pub(crate) fn needs_files(&self, computer: Computer) -> bool {
        let is_flatpak = matches!(self.tool, Tool::Flatpak | Tool::FlatpakUser);
        let is_elsewhere = is_flatpak && flatpak::is_elsewhere(self, computer);
        is_elsewhere || self.is_there(computer)
    }
}

impl Leaving {
    /// Nothing else goes, and it takes no space.
    fn new(app: App) -> Self {
        Self {
            app,
            is_gone: false,
            others: Vec::new(),
            data: None,
            has_other_people: false,
            bytes: 0,
            newest: 0,
            in_use: BTreeSet::new(),
            parts: Vec::new(),
        }
    }

    /// Then it goes to the Trash like every other file.
    pub fn is_file(&self) -> bool {
        self.app.tool == Tool::AppImage
    }

    /// The app itself first, then its entries in the menu.
    pub(crate) fn files(&self) -> impl Iterator<Item = &Path> {
        let files = self.parts.iter().filter(|_| self.is_file());
        files.map(Path::new)
    }

    /// Whether this is still one of its files.
    pub(crate) fn has_file(&self, path: &Path) -> bool {
        appimage::is_of(&self.app, path)
    }

    /// Whether it is in a folder that the user made for all that the app keeps.
    pub(crate) fn is_next_to_it(&self, path: &Path) -> bool {
        self.is_file() && appimage::folders(&self.app).any(|folder| path.starts_with(folder.path))
    }

    /// In a list, about the row of the app.
    pub fn about(&self) -> String {
        let App { tool, package, .. } = &self.app;
        let start = match tool {
            Tool::AppImage => package.clone(),
            _ => format!("{package} from {}", tool.name()),
        };
        match &self.others[..] {
            _ if self.is_gone => format!("{start}, removed already"),
            // Snap would refuse if anything needed it.
            [] if self.data.is_some() || self.is_file() => start,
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
    /// called once it must not be stopped any more. Returns the number of the copy that snapd kept.
    pub(crate) fn remove(
        &self,
        computer: Computer,
        stop: &AtomicBool,
        on_start: &dyn Fn(),
    ) -> Result<Option<u64>> {
        let App {
            name,
            tool,
            package,
            ..
        } = &self.app;
        if self.is_file() {
            return Err(Failure::new("It goes to the Trash.", ""));
        }
        // Another one can have taken it along.
        if !self.app.is_there(computer) {
            return Ok(None);
        }
        if let Some(error) = computer.catalog.rules_error() {
            return Err(error.into());
        }
        let open = OpenFiles::current()?;
        let installed = Installed::read(computer);
        let now = installed.leaving(&self.app, computer, &open, &mut BTreeSet::new(), stop)?;
        if let Some(why) = now.why_not_now() {
            return Err(why.into());
        }
        // Also only those that another one took along may be missing.
        let shown = self.parts.iter().filter(|part| match tool {
            Tool::Apt => apt::is_there(package::name_of(part), &installed.dpkg),
            Tool::Dnf => dnf::is_there(part, computer.root),
            Tool::Pacman => pacman::is_there(part, computer.root),
            _ => true,
        });
        if shown.collect::<BTreeSet<_>>() != now.parts.iter().collect() {
            let error = format!("What goes with {name} has changed since it was shown.");
            return Err(Failure::new(error, "Run purgd remove again."));
        }
        let copies = || match tool {
            Tool::Snap => snap::copies(package, computer.root),
            _ => BTreeSet::new(),
        };
        let before = copies();
        let ended = match tool {
            Tool::Apt => apt::remove(&now.parts, computer.root, on_start),
            Tool::Dnf => dnf::remove(&now.parts, computer.root, on_start),
            Tool::Pacman => pacman::remove(&now.parts, computer.root, on_start),
            Tool::Snap => snap::remove(package, computer.root, on_start),
            _ => flatpak::remove(&now.parts, *tool, computer.root, on_start),
        };
        let ended = ended.map_err(|error| Failure::new(format!("{error}."), ""))?;
        let is_there = self.app.is_there(computer);
        let refused =
            |error| Failure::with_command(error, "Remove it yourself.", tool.command(package));
        match ended {
            Ended { code: Some(0), .. } if !is_there => {
                Ok(copies().difference(&before).max().copied())
            }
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
                has_no_agent: true, ..
            } => Err(refused("Nothing here can ask for the password.")),
            Ended {
                code: Some(127),
                is_started: false,
                ..
            } => Err(refused("Your system didn't allow it.")),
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
        let files = appimage::add_all(&mut installed, computer);
        apt::add_all(&mut installed, computer.root);
        dnf::add_all(&mut installed, computer.root);
        flatpak::add_all(&mut installed, computer);
        pacman::add_all(&mut installed, computer.root);
        snap::add_all(&mut installed, computer.root);
        installed.add_others(computer, &files);
        installed.apps.sort_by_cached_key(App::id);
        installed
    }

    fn own(&mut self, names: impl IntoIterator<Item = String>, owner: &str) {
        for name in names {
            let owners = self.owners.entry(name).or_default();
            owners.insert(owner.to_owned());
        }
    }

    /// Entries and programs that belong to no app, so they aren't in `files`. Such an app can have a
    /// folder with the same name.
    fn add_others(&mut self, computer: Computer, files: &BTreeSet<PathBuf>) {
        let folders = [
            computer.home.data().join("applications"),
            computer.root.join("usr/local/share/applications"),
        ];
        let known: BTreeSet<_> = self.apps.iter().map(|app| app.place.clone()).collect();
        let known: BTreeSet<_> = known.iter().filter_map(|place| place.file_name()).collect();
        let mut others = Vec::new();
        for path in folders.iter().flat_map(|folder| entries_in(folder)) {
            // With the same name it is the user's own version of that entry.
            if !files.contains(&path)
                && !path.file_name().is_some_and(|name| known.contains(name))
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
        let more = [computer.root.join("usr/local/bin")];
        for path in programs
            .iter()
            .chain(&more)
            .filter_map(|folder| fs::read_dir(folder).ok())
        {
            let programs = path.flatten().filter(|file| !files.contains(&file.path()));
            others.extend(programs.map(|file| {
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
        let place = (self, computer.root, open);
        match app.tool {
            Tool::AppImage => appimage::leaving(app, computer, open),
            Tool::Apt => apt::leaving(app, place, counted, stop),
            Tool::Dnf => dnf::leaving(app, place, counted, stop),
            Tool::Pacman => pacman::leaving(app, place, counted, stop),
            Tool::Snap => snap::leaving(app, self, computer, open),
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
        let gone = gone.map(|app| Leaving {
            is_gone: true,
            ..Leaving::new(app)
        });
        gone.collect()
    }

    /// The folders in the home that are of this app and of no other.
    pub fn folders(&self, app: &App, computer: Computer) -> Vec<Folder> {
        let home = computer.home;
        if matches!(app.tool, Tool::Flatpak | Tool::FlatpakUser) {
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
        let places = computer.catalog.app_places.iter();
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
        let beside = (app.tool == Tool::AppImage).then(|| appimage::folders(app));
        folders.chain(beside.into_iter().flatten()).collect()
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
            snap: get("X-SnapInstanceName").to_owned(),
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

fn names_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let folders = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    let mut names: Vec<_> = folders
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    names
}

/// With how much it takes.
fn scan(folder: &Path, computer: Computer, open: &OpenFiles) -> (Scan, u64) {
    let scan = Walk {
        roots: &[folder.to_owned()],
        only: None,
        mounts: computer.mounts,
        homes: &[],
        noted: &[],
        open: &open.in_use,
        stop: &AtomicBool::new(false),
        progress: &|_| {},
    }
    .run();
    let bytes = scan.folders.first().map_or(0, |folder| folder.totals.disk);
    (scan, bytes)
}

/// Those that have something in it open.
fn programs_in(folder: &Path, open: &OpenFiles) -> Vec<String> {
    let watch = Watch {
        stop: &AtomicBool::new(false),
        on_file: &|| {},
    };
    match check_unused(folder, open, watch) {
        Err(Reason::InUse(programs)) => programs,
        _ => Vec::new(),
    }
}

/// Fails if purgd couldn't become root to remove it.
fn can_ask(app: &App, root: &Path) -> Result<()> {
    if geteuid().is_root() || root.join("usr/bin/pkexec").exists() {
        return Ok(());
    }
    let error = format!("purgd can't ask for the password, so {} stays.", app.name);
    let command = app.tool.command(&app.package);
    Err(Failure::with_command(error, "Remove it yourself.", command))
}

fn run_as_root(
    root: &Path,
    program: &str,
    words: &[&str],
    parts: &[String],
    on_start: &dyn Fn(),
) -> io::Result<Ended> {
    let words = words.iter().map(AsRef::as_ref);
    let words: Vec<&OsStr> = words.chain(parts.iter().map(AsRef::as_ref)).collect();
    as_root(&root.join("usr/bin"), program, &words, on_start)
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
