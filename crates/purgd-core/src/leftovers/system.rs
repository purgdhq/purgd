//! What belongs to the system: package files, its log and crash reports. Each by the rules of the
//! tool that removes it, so that a size is what goes.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::process::{geteuid, getuid};

use super::kernels::files as files_of_kernel;
use super::{Places, filled, finding, is_plain};
use crate::apps::pacman;
use crate::assess::Finding;
use crate::catalog::{BUILT_IN, Entry, System};
use crate::clean::PlanItem;
use crate::failure::Failure;
use crate::platform::{entries, folders_in, id_of, on_disk};

/// Where snapd listens.
pub(crate) const SNAPD: &str = "run/snapd.socket";
/// What the log keeps.
const LOG: u64 = LOG_MB * 1024 * 1024;
const LOG_MB: u64 = 500;
/// With more, the paths could be too long for one command. The largest go first.
const MOST_REPORTS: usize = 1000;
/// Where crash reports are, and how their names start and end.
const REPORTS: [(&str, &str, &str); 3] = [
    ("var/crash", "", ".crash"),
    ("var/lib/systemd/coredump", "core.", ""),
    ("var/lib/apport/coredump", "core.", ""),
];

type Files = Vec<(PathBuf, Metadata)>;

impl System {
    /// In `/usr/bin`. purgd asks snapd itself.
    pub(crate) fn program(self, root: &Path) -> &'static str {
        match self {
            Self::Apt => "apt-get",
            Self::Dnf if root.join("usr/bin/dnf5").exists() => "dnf5",
            Self::Dnf => "dnf",
            Self::Pacman => "pacman",
            Self::Log => "journalctl",
            Self::Crashes => "rm",
            Self::Kernel => "dpkg",
            Self::Flatpak | Self::FlatpakUser => "flatpak",
            Self::Snap => "snap",
        }
    }

    /// What the user sees of the tool.
    pub(crate) fn tool(self, root: &Path) -> &'static str {
        match self {
            Self::Flatpak | Self::FlatpakUser => "Flatpak",
            Self::Snap => "snapd",
            _ => self.program(root),
        }
    }

    /// What the program is told. snapd and Flatpak have ways of their own.
    pub(crate) fn words(self, parts: &[String]) -> Vec<String> {
        let words = match self {
            Self::Apt => "clean",
            Self::Dnf => "clean packages",
            Self::Pacman => "-Sc --noconfirm",
            Self::Log => &format!("--vacuum-size={LOG_MB}M"),
            Self::Crashes => "-f --",
            Self::Kernel => "--purge --",
            Self::Snap | Self::Flatpak | Self::FlatpakUser => "",
        };
        let words = words.split_whitespace().map(str::to_owned);
        words.chain(parts.iter().cloned()).collect()
    }

    /// flatpak only asks if the system wants it.
    pub fn needs_password(self) -> bool {
        !matches!(self, Self::Flatpak | Self::FlatpakUser) && !geteuid().is_root()
    }

    pub(super) fn why_not(self, root: &Path) -> Option<Failure> {
        if self == Self::Snap {
            let is_there = root.join(SNAPD).exists();
            return (!is_there)
                .then(|| Failure::new("snapd isn't running, so nothing can remove it.", ""));
        }
        let tools = root.join("usr/bin");
        let program = self.program(root);
        if !tools.join(program).exists() {
            return Some(Failure::new(format!("{program} isn't there to do it."), ""));
        }
        let can_ask = !self.needs_password() || tools.join("pkexec").exists();
        (!can_ask).then(|| Failure::new("Nothing here can ask for the password.", ""))
    }
}

/// All places that the tool can make smaller, so that what is really freed can be measured.
pub(crate) fn places_of(item: &PlanItem) -> Vec<PathBuf> {
    let path = &item.path;
    let around = path.parent().unwrap_or(path);
    match item.system() {
        Some(System::Crashes) => item.parts.iter().map(PathBuf::from).collect(),
        // Also the store, where the files have names too.
        Some(System::Flatpak | System::FlatpakUser) => vec![around.to_owned()],
        Some(System::Kernel) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let version = name.trim_start_matches("vmlinuz-");
            let files = files_of_kernel(around, version).into_iter();
            files.chain(item.elsewhere.iter().cloned()).collect()
        }
        _ => [vec![path.clone()], item.elsewhere.clone()].concat(),
    }
}

pub(crate) fn all(places: &Places) -> impl Iterator<Item = Finding<'static>> {
    let (root, texts) = (places.root, &BUILT_IN.leftover);
    let of =
        |entry: &Entry, folder: &str, files| of_files(entry.clone(), &root.join(folder), files);
    let dnf = match System::Dnf.program(root) {
        "dnf5" => "var/cache/libdnf5",
        _ => "var/cache/dnf",
    };
    let found = [
        of(&texts.apt, "var/cache/apt/archives", apt(root)),
        of(&texts.dnf, dnf, packages_of_dnf(&root.join(dnf))),
        of(&texts.pacman, "var/cache/pacman/pkg", pacman(root)),
        of(&texts.log, "var/log/journal", log(root)),
        crashes(root),
    ];
    found.into_iter().flatten()
}

/// `None` without any.
fn of_files(entry: Entry, folder: &Path, files: Files) -> Option<Finding<'static>> {
    let newest = files.iter().map(|(_, meta)| meta.mtime()).max()?;
    let bytes = files.iter().map(|(_, meta)| on_disk(meta)).sum();
    let id = id_of(&fs::symlink_metadata(folder).ok()?);
    Some(finding(entry, folder.to_owned(), id, bytes, newest))
}

/// Right in this folder, no links.
fn files(folder: &Path, is_wanted: impl Fn(&str) -> bool) -> Files {
    let files = entries(folder).filter_map(|entry| {
        let meta = entry.metadata().ok().filter(Metadata::is_file)?;
        is_wanted(entry.file_name().to_str()?).then(|| (entry.path(), meta))
    });
    files.collect()
}

fn apt(root: &Path) -> Files {
    let folder = root.join("var/cache/apt/archives");
    files(&folder, |name| name.ends_with(".deb"))
}

fn packages_of_dnf(cache: &Path) -> Files {
    let folders = folders_in(cache).into_iter();
    let folders = folders.map(|name| cache.join(name).join("packages"));
    let files = folders.flat_map(|folder| files(&folder, |name| name.ends_with(".rpm")));
    files.collect()
}

/// `pacman -Sc` keeps the versions that are installed. None if the user has set another folder or
/// way, as the size would be wrong then.
fn pacman(root: &Path) -> Files {
    if !is_as_usual(&root.join("etc/pacman.conf"), root, 0) {
        return Vec::new();
    }
    let installed: HashSet<_> = pacman::versions(root).collect();
    files(&root.join("var/cache/pacman/pkg"), |name| {
        // "name-version-architecture.pkg.tar.zst", and the same with ".sig".
        let package = name.split_once(".pkg.tar").map(|(package, _)| package);
        let version = package.and_then(|package| package.rsplit_once('-'));
        version.is_some_and(|(version, _)| !installed.contains(version))
    })
}

fn is_as_usual(config: &Path, root: &Path, depth: usize) -> bool {
    let Ok(text) = fs::read_to_string(config) else {
        return false;
    };
    let mut settings = text.lines().map(|line| {
        let (name, value) = line.split_once('=').unwrap_or((line, ""));
        (name.trim(), value.trim())
    });
    settings.all(|(name, value)| match name {
        "CacheDir" | "CleanMethod" => false,
        "Include" => {
            let path = root.join(value.trim_start_matches('/'));
            let is_pattern = |part: &str| part.contains(['*', '?', '[']);
            let (folder, name) = (
                path.parent(),
                path.file_name().and_then(|name| name.to_str()),
            );
            // What a pattern means isn't worked out: all files next to it count.
            let all = match (folder, name) {
                (Some(folder), Some(name)) if is_pattern(name) => files(folder, |_| true)
                    .into_iter()
                    .map(|(path, _)| path)
                    .collect(),
                _ => vec![path],
            };
            depth < 5 && all.iter().all(|path| is_as_usual(path, root, depth + 1))
        }
        _ => true,
    })
}

/// journald cleans the folder of each computer on its own: the oldest finished files, until it is
/// small enough. The files in use count, but stay.
fn log(root: &Path) -> Files {
    let folder = root.join("var/log/journal");
    let is_id = |name: &String| name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit());
    let logs = folders_in(&folder).into_iter().filter(is_id);
    let goes = logs.flat_map(|id| {
        let is_log = |name: &str| name.ends_with(".journal") || name.ends_with(".journal~");
        let mut files = files(&folder.join(id), is_log);
        let mut size: u64 = files.iter().map(|(_, meta)| on_disk(meta)).sum();
        files.retain(|(path, _)| written(path).is_some());
        files.sort_by_cached_key(|(path, _)| written(path));
        let goes = files.into_iter().take_while(move |(_, meta)| {
            let is_too_much = size > LOG;
            size = size.saturating_sub(on_disk(meta));
            is_too_much
        });
        goes.collect::<Vec<_>>()
    });
    goes.collect()
}

/// When a finished one was begun: "system@<id>-<number>-<time>.journal", or
/// "system@<time>-<id>.journal~" after a crash. `None` for those in use.
fn written(path: &Path) -> Option<u64> {
    let (_, name) = path.file_name()?.to_str()?.split_once('@')?;
    let mut parts = name.split(['-', '.']);
    let time = match name.ends_with('~') {
        true => parts.next(),
        false => parts.nth(2),
    };
    u64::from_str_radix(time?, 16).ok()
}

/// Everybody can write in `/var/crash`. But `rm` gets paths of files right in these folders, and
/// never `-r`. As no one but root can put a link in the place of the folders, nothing outside of
/// them can go.
fn crashes(root: &Path) -> Option<Finding<'static>> {
    let mut all: Vec<_> = REPORTS
        .iter()
        .map(|(folder, start, end)| (root.join(folder), start, end))
        .filter(|(folder, ..)| is_of_the_system(folder, root))
        .flat_map(|(folder, start, end)| {
            let is_fine = |c: char| c.is_ascii_alphanumeric() || "._-+:@%~\\".contains(c);
            let mut files = files(&folder, |name| {
                name.starts_with(start) && name.ends_with(end) && name.chars().all(is_fine)
            });
            files.retain(|(_, meta)| meta.nlink() == 1);
            files
        })
        .collect();
    all.sort_by_cached_key(|(path, meta)| (std::cmp::Reverse(on_disk(meta)), path.clone()));
    all.truncate(MOST_REPORTS);
    let me = getuid().as_raw();
    let of_others = all.iter().filter(|(_, meta)| meta.uid() != me).count();
    let whose = match of_others {
        0 => String::new(),
        1 => ". One of them isn't yours, but of the system or another user".to_owned(),
        many => format!(". {many} of them aren't yours, but of the system or other users"),
    };
    let folders: BTreeMap<_, _> = all
        .iter()
        .filter_map(|(path, _)| path.parent())
        .map(|folder| (folder, days(folder, root)))
        .collect();
    let days: Option<Vec<u32>> = folders.values().copied().collect();
    let days = days.unwrap_or_default();
    let when = match (days.iter().min(), days.iter().max()) {
        (Some(least), Some(most)) if least == most => {
            format!(". The system deletes them itself after {most} days")
        }
        (Some(least), Some(most)) => {
            format!(". The system deletes them itself after {least} to {most} days")
        }
        _ => String::new(),
    };
    let texts = [("<whose>", &*whose), ("<when>", &*when)];
    let entry = filled(&BUILT_IN.leftover.crashes, &texts);
    let size_in = |folder: &&Path| {
        let files = all.iter().filter(|(path, _)| path.parent() == Some(folder));
        files.map(|(_, meta)| on_disk(meta)).sum::<u64>()
    };
    let largest = folders.keys().copied().max_by_key(size_in)?.to_path_buf();
    let parts = all.iter().map(|(path, _)| path.to_str().map(str::to_owned));
    let parts = parts.collect::<Option<_>>()?;
    Some(Finding {
        parts,
        is_of_others: of_others > 0,
        ..of_files(entry, &largest, all)?
    })
}

/// Whether only the system can put something else in the place of this folder.
fn is_of_the_system(folder: &Path, root: &Path) -> bool {
    let Ok(system) = fs::symlink_metadata(root) else {
        return false;
    };
    let mut around = folder.ancestors().take_while(|path| path.starts_with(root));
    around.all(|path| {
        fs::symlink_metadata(path).is_ok_and(|meta| {
            let is_closed = path == folder || meta.mode() & 0o022 == 0;
            meta.is_dir() && meta.uid() == system.uid() && is_closed
        })
    })
}

/// After how many days the system itself deletes what is in this folder, by its own rules.
fn days(folder: &Path, root: &Path) -> Option<u32> {
    let folder = Path::new("/").join(folder.strip_prefix(root).ok()?);
    let folder = folder.to_str()?;
    if folder == "/var/crash" {
        let text = fs::read_to_string(root.join("etc/cron.daily/apport")).ok()?;
        let line = text
            .lines()
            .find(|line| line.starts_with("find /var/crash"))?;
        return line
            .split_once("-mtime +")?
            .1
            .split(' ')
            .next()?
            .parse()
            .ok();
    }
    // A file in the first folder replaces one with the same name in the others.
    let mut rules = BTreeMap::new();
    for place in ["etc/tmpfiles.d", "run/tmpfiles.d", "usr/lib/tmpfiles.d"] {
        for entry in entries(&root.join(place)) {
            rules.entry(entry.file_name()).or_insert(entry.path());
        }
    }
    rules.values().find_map(|path| {
        let text = fs::read_to_string(path).ok()?;
        let age = text.lines().find_map(|line| {
            let words: Vec<_> = line.split_whitespace().collect();
            let is_rule = words.first()?.starts_with('d') && *words.get(1)? == folder;
            is_rule.then(|| words.get(5).copied().unwrap_or("-").to_owned())
        })?;
        let days = |unit, each: u32| Some(age.strip_suffix(unit)?.parse::<u32>().ok()? * each);
        days('d', 1).or_else(|| days('w', 7))
    })
}

/// Its packages, such as `linux-image-7.0.0-1-generic`.
pub(super) fn packages_of_kernel<'n>(
    version: &str,
    installed: impl Iterator<Item = &'n str>,
) -> Vec<String> {
    let end = format!("-{version}");
    let names = installed.filter(|name| name.starts_with("linux-") && name.ends_with(&end));
    names
        .filter(|name| is_plain(name))
        .map(str::to_owned)
        .collect()
}
