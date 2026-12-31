//! What starts something in the folder of an app: entries in the menu, services, links and scripts.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use super::super::{App, Computer, Result, Tool, program};
use super::{PROGRAMS, has_to_stay, is_called_so, kept, links, menus, real, started};
use crate::key_file::KeyFile;
use crate::platform::entries;

/// What an install script adds. All other units are of packages or of the user.
const OWN_UNITS: [&str; 2] = ["usr/local/lib/systemd/system", "usr/local/lib/systemd/user"];
const UNITS: [&str; 5] = [
    "etc/systemd/system",
    "etc/systemd/user",
    "lib/systemd/system",
    "usr/lib/systemd/system",
    "usr/lib/systemd/user",
];
/// Where the running services of the system are.
const RUNNING: &str = "sys/fs/cgroup/system.slice";
/// Scripts that start something are short.
const MOST_OF_SCRIPT: u64 = 100_000;

/// What starts something in the folder of an app. An error says what doesn't belong to the app.
pub(super) struct Starts<'c> {
    app: &'c App,
    computer: Computer<'c>,
    own_links: Vec<PathBuf>,
    pub(super) links: Vec<PathBuf>,
    /// How texts name the folder and all links to it, or the end of that.
    names: Vec<String>,
}

impl<'c> Starts<'c> {
    pub(super) fn new(app: &'c App, computer: Computer<'c>) -> Self {
        let mut starts = Self {
            app,
            computer,
            own_links: Vec::new(),
            links: Vec::new(),
            names: Vec::new(),
        };
        let links = links(computer);
        let links = links.iter().flat_map(|folder| entries(folder));
        let links = links.map(|link| link.path()).filter(|link| {
            link.is_symlink() && real(link, computer).is_some_and(|path| starts.is_inside(&path))
        });
        let programs = computer.root.join(PROGRAMS);
        let is_own = |link: &PathBuf| starts.is_system() && link.starts_with(&programs);
        (starts.own_links, starts.links) = links.partition(is_own);
        let places = [&app.place].into_iter();
        let places = places.chain(&starts.own_links).chain(&starts.links);
        // From the home on, as units and scripts also say `%h` and `$HOME`.
        let names = places.map(|path| {
            let inside = path.strip_prefix(&computer.home.path);
            let inside = inside.or_else(|_| path.strip_prefix(computer.root));
            format!("/{}", inside.unwrap_or(path).display())
        });
        starts.names = names.collect();
        starts
    }

    fn is_system(&self) -> bool {
        self.app.tool == Tool::SystemFolder
    }

    fn is_inside(&self, path: &Path) -> bool {
        path.starts_with(&self.app.place)
    }

    fn is_named_in(&self, text: &str) -> bool {
        let is_end =
            |rest: &str| !rest.starts_with(|c: char| c.is_alphanumeric() || "-_".contains(c));
        self.names.iter().any(|name| {
            let mut found = text.match_indices(&**name);
            found.any(|(at, _)| is_end(&text[at + name.len()..]))
        })
    }

    fn starts_inside(&self, line: &str) -> bool {
        started(line, self.computer).is_some_and(|path| self.is_inside(&path))
    }

    /// What can't be read could start it, and root deletes for good. What isn't there can't.
    fn unread(&self, path: &Path, error: &io::Error) -> Result<(), String> {
        let is_gone = matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
        match self.is_system() && !is_gone {
            true => Err(format!("purgd can't read {}.", path.display())),
            false => Ok(()),
        }
    }

    fn list(&self, folder: &Path) -> Result<Vec<PathBuf>, String> {
        let paths = fs::read_dir(folder).and_then(|all| {
            all.map(|entry| Ok(entry?.path()))
                .collect::<io::Result<_>>()
        });
        paths.or_else(|error| self.unread(folder, &error).map(|()| Vec::new()))
    }

    /// Nothing if it isn't a file or a link to one.
    fn text(&self, path: &Path, most: u64) -> Result<String, String> {
        let read = || {
            let mut text = Vec::new();
            if fs::metadata(path)?.is_file() {
                File::open(path)?.take(most).read_to_end(&mut text)?;
            }
            Ok(String::from_utf8_lossy(&text).into_owned())
        };
        read().or_else(|error| self.unread(path, &error).map(|()| String::new()))
    }

    /// Fails if a script of the user starts it.
    fn check_scripts(&self) -> Result<(), String> {
        for folder in links(self.computer) {
            for path in self.list(&folder)? {
                let is_link = self.own_links.contains(&path) || self.links.contains(&path);
                if is_link {
                    continue;
                }
                let text = self.text(&path, MOST_OF_SCRIPT)?;
                if text.starts_with("#!") && self.is_named_in(&text) {
                    return Err(starts_too(&path));
                }
            }
        }
        Ok(())
    }

    /// Its entries in the menu, and the one program that they all start.
    fn menu(&self) -> Result<(Vec<PathBuf>, PathBuf), String> {
        let root = self.computer.root;
        let menus = menus(self.computer);
        let own_menu = &menus[usize::from(self.is_system())];
        let (mut own, mut main) = (Vec::new(), None);
        let mut entries = Vec::new();
        for menu in menus.iter().chain([&root.join("usr/share/applications")]) {
            entries.extend(self.list(menu)?);
        }
        entries.retain(|path| path.extension().is_some_and(|end| end == "desktop"));
        for path in entries {
            let file = KeyFile::parse(&self.text(&path, u64::MAX)?);
            let lines = file.keys.iter().filter(|[_, key, _]| key == "Exec");
            let lines: Vec<_> = lines.map(|[_, _, line]| line).collect();
            if !lines
                .iter()
                .any(|line| self.starts_inside(line) || self.is_named_in(line))
            {
                continue;
            }
            let mut programs = lines.iter().map(|line| started(line, self.computer));
            let is_own = path.parent() == Some(own_menu)
                && !path.is_symlink()
                && programs.all(|program| {
                    program.is_some() && *main.get_or_insert_with(|| program.clone()) == program
                });
            if !is_own {
                return Err(starts_too(&path));
            } else if let Some(entry) = kept(self.app, &path, self.computer) {
                return Err(has_to_stay(entry));
            }
            own.push(path);
        }
        own.sort_unstable();
        let main = main.flatten().filter(|main| self.is_inside(main));
        Ok((own, main.ok_or_else(|| starts_too(&self.app.place))?))
    }

    /// Its services.
    fn units(&self, main: &Path) -> Result<Vec<PathBuf>, String> {
        let Computer { root, home, .. } = self.computer;
        let of_system = OWN_UNITS
            .iter()
            .chain(&UNITS)
            .map(|folder| root.join(folder));
        let of_user = [home.path.join(".config"), home.data()];
        let of_user = of_user.map(|folder| folder.join("systemd/user"));
        let mut files = Vec::new();
        for folder in of_system.chain(of_user) {
            for path in self.list(&folder)? {
                if path.extension().is_some_and(|end| end == "d") {
                    files.extend(self.list(&path)?);
                }
                files.push(path);
            }
        }
        let (mut own, mut others) = (Vec::new(), Vec::new());
        for path in files {
            let text = self.text(&path, u64::MAX)?;
            if !self.is_named_in(&text) && !commands(&text).any(|line| self.starts_inside(line)) {
                continue;
            }
            match self.is_own_unit(&path, &text, main) {
                true => own.push(path),
                false => others.push(path),
            }
        }
        // What the user set for exactly these units is nothing without them.
        let is_about_own = |path: &PathBuf| {
            let around = path.parent().and_then(Path::file_name).unwrap_or_default();
            let around = around.to_string_lossy();
            own.iter().any(|unit| {
                let name = unit.file_name().and_then(OsStr::to_str);
                name.is_some() && around.strip_suffix(".d") == name
                    || path.is_symlink() && real(path, self.computer).as_ref() == Some(unit)
            })
        };
        match others.into_iter().find(|path| !is_about_own(path)) {
            Some(other) => Err(starts_too(&other)),
            None => Ok(own),
        }
    }

    fn is_own_unit(&self, path: &Path, text: &str, main: &Path) -> bool {
        let root = self.computer.root;
        let is_kill = |line: &str| ["/bin/kill", "/usr/bin/kill"].contains(&program(line));
        let is_own = |line: &str| {
            let is_one = !line.contains(" ; ") && !line.ends_with('\\');
            is_one && (is_kill(line) || self.starts_inside(line))
        };
        self.is_system()
            && OWN_UNITS
                .iter()
                .any(|folder| path.parent() == Some(&root.join(folder)))
            && path.extension().is_some_and(|end| end == "service")
            && !path.is_symlink()
            && is_called_so(path.file_stem().unwrap_or_default(), &self.app.name, main)
            && commands(text).all(is_own)
    }
}

fn starts_too(path: &Path) -> String {
    format!("{} starts something in its folder too.", path.display())
}

/// What a unit of systemd runs.
fn commands(text: &str) -> impl Iterator<Item = &str> {
    let lines = text.lines().filter_map(|line| line.trim().split_once('='));
    let lines = lines.filter(|(key, _)| key.starts_with("Exec"));
    let lines = lines.map(|(_, line)| {
        line.trim()
            .trim_start_matches(['-', '@', ':', '+', '!', '|'])
    });
    lines.filter(|line| !line.is_empty())
}

/// All that goes with the app itself, and its services that run.
pub(super) fn own(starts: &Starts) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    let (menu, main) = starts.menu()?;
    let units = starts.units(&main)?;
    let folder = vec![starts.app.place.clone()];
    if !starts.is_system() {
        return Ok(([folder, menu].concat(), Vec::new()));
    }
    starts.check_scripts()?;
    let root = starts.computer.root;
    let of_system = units
        .iter()
        .filter(|unit| unit.starts_with(root.join(OWN_UNITS[0])));
    let running = of_system.filter_map(|unit| unit.file_name()?.to_str());
    let running = running.filter(|name| root.join(RUNNING).join(name).exists());
    let running = running.map(str::to_owned).collect();
    // If it stops halfway, nothing is left that starts what isn't there.
    Ok((
        [units, menu, starts.own_links.clone(), folder].concat(),
        running,
    ))
}
