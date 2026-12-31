//! Apps in a folder of their own, which no package tool installed. One in the home goes to the
//! Trash. One in the system is deleted for good, by root, so there everything has to be certain.

mod starts;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use self::starts::{Starts, own};
use super::package::{MOST_TIME, on_disk};
use super::{App, Computer, Entry, Installed, Leaving, Result, Tool, entries_in, program};
use super::{program_name, run_as_root};
use crate::catalog::{self, BUILT_IN};
use crate::clean::check_all;
use crate::failure::{Failure, Reason};
use crate::platform::{self, OpenFiles, entries, id_of};
use crate::run::{Ended, Output, output};
use crate::walker::{NEVER, last_change};

const PLACES: [&str; 3] = ["opt", "usr/local/lib", "usr/local/share"];
const PROGRAMS: &str = "usr/local/bin";
const MENU: &str = "usr/local/share/applications";
/// Linux only keeps so much of the name of a program.
const NAME: usize = 15;
/// What package tools have where people and scripts install things by hand.
#[derive(Default)]
pub(super) struct Packaged {
    paths: BTreeSet<PathBuf>,
    is_known: bool,
    is_unclear: bool,
}

impl Packaged {
    /// All paths of one package. `None` if they can't be read.
    pub fn add<'p>(&mut self, paths: Option<impl IntoIterator<Item = &'p str>>) {
        self.is_known |= paths.is_some();
        self.is_unclear |= paths.is_none();
        let paths = paths.into_iter().flatten();
        let paths =
            paths.filter(|path| ["/opt/", "/usr/local/"].iter().any(|p| path.starts_with(p)));
        self.paths.extend(paths.map(PathBuf::from));
    }

    /// Whether a package has one of these, or anything in them. `None` if nobody can say.
    fn has_any(&self, paths: &[PathBuf], root: &Path) -> Option<bool> {
        let inside = paths.iter().filter_map(|path| path.strip_prefix(root).ok());
        let inside: Vec<_> = inside.map(|path| Path::new("/").join(path)).collect();
        if inside
            .iter()
            .any(|path| self.paths.iter().any(|of| of.starts_with(path)))
        {
            return Some(true);
        }
        let rpm = root.join("usr/bin/rpm");
        let mut is_known = self.is_known;
        if rpm.exists() {
            for paths in inside.chunks(1000) {
                if is_of_rpm(&rpm, paths)? {
                    return Some(true);
                }
            }
            is_known = true;
        }
        (is_known && !self.is_unclear).then_some(false)
    }
}

/// It says something about each path, in English.
fn is_of_rpm(rpm: &Path, paths: &[PathBuf]) -> Option<bool> {
    let words = ["-qf", "--qf", "%{NAME}\\n", "--"].map(OsStr::new);
    let words: Vec<_> = words
        .into_iter()
        .chain(paths.iter().map(|path| path.as_os_str()))
        .collect();
    let text = match output(rpm, &words, MOST_TIME, &NEVER) {
        Output::Whole(text) | Output::Failed(text) => String::from_utf8(text).ok()?,
        _ => return None,
    };
    let free = text
        .lines()
        .filter(|line| line.ends_with(" is not owned by any package"))
        .count();
    match text.lines().count() {
        all if all > free => Some(true),
        all => (all == paths.len()).then_some(false),
    }
}

/// The real file, without links on the way.
fn real(path: &Path, computer: Computer) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    // The home itself can be behind a link.
    let home = fs::canonicalize(&computer.home.path).ok()?;
    match path.strip_prefix(home) {
        Ok(inside) => Some(computer.home.path.join(inside)),
        Err(_) => Some(path),
    }
}

fn links(computer: Computer) -> [PathBuf; 2] {
    [
        computer.home.path.join(".local/bin"),
        computer.root.join(PROGRAMS),
    ]
}

fn menus(computer: Computer) -> [PathBuf; 2] {
    [
        computer.home.data().join("applications"),
        computer.root.join(MENU),
    ]
}

/// The file that this line of an entry or a unit starts.
fn started(line: &str, computer: Computer) -> Option<PathBuf> {
    let program = program(line).replace("%%", "%");
    let path = match program.contains('/') {
        true if program.starts_with(&*computer.root.to_string_lossy()) => program.into(),
        true if program.starts_with('/') => on_disk(computer.root, &program),
        true => return None,
        false if program.is_empty() => return None,
        false => {
            let mut paths = links(computer)
                .into_iter()
                .map(|folder| folder.join(&program));
            paths.find(|path| path.exists())?
        }
    };
    real(&path, computer).filter(|path| path.is_file())
}

/// Whether a folder or a unit is called like this app or its program: `zed.app`, `idea-IU-243`.
fn is_called_so(name: &OsStr, app: &str, program: &Path) -> bool {
    let name = name.to_string_lossy().to_lowercase();
    let program = [program.file_name(), program.file_stem()]
        .into_iter()
        .flatten();
    let program = program.map(|name| name.to_string_lossy().to_lowercase());
    let mut names = program.chain([app.to_lowercase()]);
    names.any(|own| {
        let rest = name
            .strip_prefix(&own)
            .filter(|_| !own.is_empty() && !own.starts_with('.'));
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-', '_']))
    })
}

/// The folder of the app with this program, if it has one of its own.
fn folder_of(app: &str, program: &Path, computer: Computer) -> Option<(PathBuf, Tool)> {
    let is_own = |folder: &&Path| {
        folder
            .file_name()
            .is_some_and(|name| is_called_so(name, app, program))
    };
    let around = |place: &Path| {
        let around = program
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != place);
        around.collect::<Vec<_>>()
    };
    let home = &computer.home.path;
    if program.starts_with(home) {
        // The outermost, as the others are only a part of it.
        let folder = around(home).into_iter().rev().find(is_own)?;
        return Some((folder.to_owned(), Tool::Folder));
    }
    let places = PLACES.map(|place| computer.root.join(place));
    let place = places.iter().find(|place| program.starts_with(place))?;
    let folder = around(place).pop().filter(is_own)?;
    Some((folder.to_owned(), Tool::SystemFolder))
}

/// Returns the entries and links that are of these apps.
pub(super) fn add_all(
    installed: &mut Installed,
    computer: Computer,
    files: &BTreeSet<PathBuf>,
) -> BTreeSet<PathBuf> {
    let known = installed
        .apps
        .iter()
        .filter_map(|app| app.place.file_name());
    let known: BTreeSet<_> = known.map(OsStr::to_owned).collect();
    let menu: Vec<_> = menus(computer)
        .iter()
        .flat_map(|menu| entries_in(menu))
        .collect();
    let mut found: BTreeMap<PathBuf, App> = BTreeMap::new();
    for path in menu.iter().filter(|path| !files.contains(*path)) {
        // With the same name it is the user's own version of that entry.
        let is_known = path.file_name().is_some_and(|name| known.contains(name));
        let entry = Entry::read(path).filter(|entry| !entry.is_hidden && !is_known);
        let Some(entry) = entry else { continue };
        let Some(program) = started(&entry.program, computer) else {
            continue;
        };
        let Some((folder, tool)) = folder_of(&entry.name, &program, computer) else {
            continue;
        };
        let Some(package) = folder.to_str() else {
            continue;
        };
        let paths = [folder.clone()];
        if tool == Tool::SystemFolder
            && installed.packaged.has_any(&paths, computer.root) == Some(true)
        {
            continue;
        }
        let app = found.entry(folder.clone()).or_insert_with(|| App {
            name: entry.name,
            place: folder.clone(),
            ..App::new(tool, package)
        });
        let programs = [
            program_name(&entry.program),
            program_name(&program.to_string_lossy()),
        ];
        app.names.extend(
            entry
                .names
                .into_iter()
                .chain(programs.into_iter().flatten()),
        );
        app.called
            .extend(entry.called.into_iter().chain(app.names.clone()));
    }
    let is_of_one = |path: &Path| found.keys().any(|folder| path.starts_with(folder));
    let mut own = BTreeSet::new();
    if !found.is_empty() {
        own.extend(menu.into_iter().filter(|path| {
            let program = Entry::read(path).and_then(|entry| started(&entry.program, computer));
            program.is_some_and(|program| is_of_one(&program))
        }));
        let links = links(computer);
        let links = links
            .iter()
            .flat_map(|folder| entries(folder))
            .map(|link| link.path());
        own.extend(links.filter(|link| real(link, computer).is_some_and(|path| is_of_one(&path))));
    }
    for app in found.into_values() {
        installed.own(app.names.clone(), &app.id());
        installed.apps.push(app);
    }
    own
}

/// Why this folder is more than an app, if it is in the home.
fn why_not_in_home(folder: &Path, computer: Computer) -> Option<&'static str> {
    let Computer { home, catalog, .. } = computer;
    if catalog
        .app_places
        .iter()
        .any(|place| folder.starts_with(place))
    {
        return Some("Its folder is where apps keep their data, so that would go too.");
    } else if catalog.holds_main_folder(folder) {
        return Some("Its folder has more than the app in it.");
    }
    let mut around = folder.ancestors().take_while(|folder| *folder != home.path);
    let is_project = around.any(|folder| {
        let mut markers = BUILT_IN
            .build
            .iter()
            .flat_map(|build| &build.markers)
            .map(|marker| &**marker)
            .chain([".git"]);
        markers.any(|marker| !platform::is_missing(&folder.join(marker)))
    });
    is_project.then_some("It is in a project.")
}

/// Whether nobody but root can change it. Root is who has `/`.
fn is_only_of(owner: u32, meta: &Metadata) -> bool {
    meta.uid() == owner && (meta.is_symlink() || meta.mode() & 0o022 == 0)
}

fn has_to_stay(entry: &catalog::Entry) -> String {
    format!("It has to stay: {}.", entry.name)
}

/// What speaks against removing this with its app.
fn kept<'c>(app: &App, path: &Path, computer: Computer<'c>) -> Option<&'c catalog::Entry> {
    match app.tool {
        Tool::SystemFolder => computer.catalog.kept_in_system(path, computer.root),
        _ => computer.catalog.kept_of_app(path),
    }
}

pub(super) fn leaving(
    app: &App,
    packaged: &Packaged,
    computer: Computer,
    open: &OpenFiles,
    stop: &AtomicBool,
) -> Result<Leaving> {
    let App {
        name, place, tool, ..
    } = app;
    let is_system = *tool == Tool::SystemFolder;
    let stays = |why: &str| Failure::new(format!("{name} can't be removed. {why}"), "");
    let about = |path: &Path| path.display().to_string();
    if !platform::is_folder(place) {
        return Err(stays("Its folder isn't there any more."));
    }
    if let Some(why) = why_not_in_home(place, computer).filter(|_| !is_system) {
        return Err(stays(why));
    }
    let starts = Starts::new(app, computer);
    let (parts, running) = own(&starts).map_err(|why| stays(&why))?;

    let owner = fs::metadata(computer.root).map_or(0, |meta| meta.uid());
    let (mut all, mut seen, mut names) = (parts.clone(), BTreeSet::new(), BTreeSet::new());
    let (mut bytes, mut newest, mut changed) = (0, 0, 0);
    let mut stays_in_it = kept(app, place, computer);
    let mut open_to_others = None;
    let checked = check_all(place, open, stop, &mut |path, meta| {
        if seen.insert(id_of(meta)) {
            bytes += platform::on_disk(meta);
        }
        newest = newest.max(meta.mtime());
        changed = changed.max(last_change(meta));
        let file = path.file_name().unwrap_or_default();
        if stays_in_it.is_none() && computer.catalog.has_name(file) {
            stays_in_it = kept(app, path, computer);
        }
        if is_system {
            if !is_only_of(owner, meta) {
                open_to_others.get_or_insert_with(|| path.to_owned());
            }
            if meta.is_file() && meta.mode() & 0o111 != 0 {
                names.insert(short(&file.to_string_lossy()));
            }
            all.push(path.to_owned());
        }
    });
    let mut in_use: BTreeSet<_> = running.into_iter().collect();
    match checked {
        Err(Reason::InUse(programs)) => in_use.extend(programs),
        Err(why) => return Err(stays(&why.to_string())),
        Ok(()) => {}
    }
    if let Some(entry) = stays_in_it {
        return Err(stays(&has_to_stay(entry)));
    }
    if computer
        .mounts
        .iter()
        .any(|mount| mount.mount_point.starts_with(place))
    {
        return Err(stays("Another drive is in its folder."));
    }
    if is_system {
        let around = parts.iter().flat_map(|part| part.ancestors());
        let around: BTreeSet<_> = around
            .filter(|path| path.starts_with(computer.root))
            .collect();
        let is_safe = |path: &&Path| {
            let is_part = parts.iter().any(|part| part == path);
            let meta = fs::symlink_metadata(path);
            meta.is_ok_and(|meta| is_only_of(owner, &meta) && (is_part || meta.is_dir()))
        };
        let around = around.into_iter().find(|path| !is_safe(path));
        if let Some(path) = open_to_others.or(around.map(Path::to_owned)) {
            let why = format!("Not only the system can change {}.", about(&path));
            return Err(stays(&why));
        }
        match packaged.has_any(&all, computer.root) {
            Some(false) => {}
            Some(true) => return Err(stays("Something in it is of a package.")),
            None => return Err(stays("purgd can't tell whether a package has it.")),
        }
        // Root deletes it for good, so what can't be read counts as in use.
        let unread = open.unchecked.iter().chain(&open.of_others);
        in_use.extend(unread.filter(|name| names.contains(&short(name))).cloned());
    }
    let part = |path: &PathBuf| path.to_str().map(str::to_owned);
    let parts = parts.iter().map(part).collect::<Option<_>>();
    Ok(Leaving {
        bytes,
        newest,
        changed,
        in_use,
        parts: parts.ok_or_else(|| stays("Its files have names that purgd can't read."))?,
        links: starts.links,
        ..Leaving::new(app.clone())
    })
}

fn short(name: &str) -> String {
    let bytes = name.as_bytes();
    String::from_utf8_lossy(&bytes[..bytes.len().min(NAME)]).into_owned()
}

/// Exactly these paths.
pub(super) fn remove(parts: &[String], root: &Path, on_start: &dyn Fn()) -> io::Result<Ended> {
    let words = ["-r", "--one-file-system", "--"];
    run_as_root(root, "rm", &words, parts, on_start)
}

/// The file of an app that has no folder of its own.
pub(crate) fn lone_file(name: &str, computer: Computer) -> Option<PathBuf> {
    let menu = menus(computer);
    let menu = menu.iter().flat_map(|menu| entries_in(menu));
    let entries = menu.filter_map(|path| Entry::read(&path).filter(|entry| !entry.is_hidden));
    let mut entries = entries.filter(|entry| entry.called.contains(&name.to_lowercase()));
    let program = entries.find_map(|entry| started(&entry.program, computer));
    let program = program.or_else(|| {
        let is_name = !name.contains('/') && !name.is_empty();
        is_name.then(|| started(name, computer)).flatten()
    })?;
    let is_by_hand = links(computer)
        .iter()
        .any(|folder| program.starts_with(folder));
    is_by_hand.then_some(program)
}
