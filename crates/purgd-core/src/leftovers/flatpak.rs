//! Follows the rules of `flatpak uninstall --unused`, as that is what the user runs. What isn't
//! clear counts as needed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{Inside, Places, filled, finding};
use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Verdict, capital};
use crate::platform::{Home, id_of};
use crate::walker::Scan;

#[derive(Default)]
struct Installation {
    folder: PathBuf,
    /// By names like `runtime/org.gnome.Platform/x86_64/50`.
    parts: HashMap<String, Part>,
    pinned: Vec<String>,
}

struct Part {
    folder: PathBuf,
    metadata: KeyFile,
}

/// Groups, keys and values. A group is also listed once without a key.
#[derive(Default)]
struct KeyFile(Vec<[String; 3]>);

/// One item for each installation, as one command removes all of them.
pub fn unused_runtimes(places: &Places, scan: &Scan, catalog: &Catalog) -> Vec<Finding<'static>> {
    // Apps in other installations could need any runtime, and flatpak doesn't look at them.
    let more = fs::symlink_metadata(places.root.join("etc/flatpak/installations.d"));
    if more.err().map(|error| error.kind()) != Some(ErrorKind::NotFound) {
        return Vec::new();
    }
    let of = |home: &Home| Installation::read(&home.data().join("flatpak"));
    let system = Installation::read(&places.root.join("var/lib/flatpak"));
    let (Ok(system), Ok(user)) = (system, of(places.home)) else {
        return Vec::new();
    };
    let (mut others, mut is_clear) = (Vec::new(), true);
    let homes = places.homes.iter();
    for home in homes.filter(|home| home.path != places.home.path) {
        match of(home) {
            Ok(installation) => others.push(installation),
            Err(_) => is_clear &= !is_of_a_person(home),
        }
    }

    let mut kept = system.needed();
    kept.extend(system.needed_by(&user));
    let needed = others.iter().flat_map(|other| system.needed_by(other));
    let mut for_all = system.unused("--system", &kept, &needed.collect(), scan, catalog);
    if let Some(found) = for_all.as_mut().filter(|_| !is_clear) {
        found.verdict = Verdict::Review;
        let why = "purgd can't see whether the apps of other people on this computer need these";
        found.reason = Some(why.to_owned());
    }
    let needed = user.needed_by(&system);
    let for_user = user.unused("--user", &user.needed(), &needed, scan, catalog);
    for_all.into_iter().chain(for_user).collect()
}

/// The folder of an app has its id as a name, such as `org.telegram.desktop`. People know another.
pub(crate) fn name_apps(places: &Places, findings: &mut [Finding]) {
    let apps = places.home.path.join(".var/app");
    let ours = findings
        .iter_mut()
        .filter(|found| found.source == Source::BuiltIn);
    for finding in ours {
        let inside = finding.path.strip_prefix(&apps).ok();
        let id = inside.and_then(|inside| inside.iter().next()?.to_str());
        let Some((id, name)) = id.and_then(|id| Some((capital(id), app_name(places, id)?))) else {
            continue;
        };
        // Known entries have the name already.
        if finding.entry.name.starts_with(&id) {
            let entry = finding.entry.to_mut();
            entry.name = entry.name.replace(&id, &name);
            entry.condition = entry
                .condition
                .as_ref()
                .map(|text| text.replace(&id, &name));
        }
    }
}

/// From its entry in the menu. `None` if it isn't installed any more.
fn app_name(places: &Places, id: &str) -> Option<String> {
    let user = places.home.data().join("flatpak");
    let installations = [user, places.root.join("var/lib/flatpak")];
    installations.iter().find_map(|folder| {
        let shared = folder
            .join("app")
            .join(id)
            .join("current/active/export/share");
        let entry = shared.join("applications").join(format!("{id}.desktop"));
        let entry = KeyFile::read(&entry).ok()?;
        let name = entry.get("Desktop Entry", "Name")?;
        (!name.is_empty()).then(|| name.to_owned())
    })
}

/// Not of the system, or of a service.
fn is_of_a_person(home: &Home) -> bool {
    fs::symlink_metadata(&home.path).is_ok_and(|meta| (1000..60000).contains(&meta.uid()))
}

impl Installation {
    /// An error if anything in it isn't as flatpak leaves it, or can't be read.
    fn read(folder: &Path) -> io::Result<Self> {
        let mut parts = HashMap::new();
        for kind in ["app", "runtime"] {
            let mut found = vec![(kind.to_owned(), folder.join(kind))];
            // The id, the architecture and the branch.
            for _ in 0..3 {
                let mut inside = Vec::new();
                for (name, path) in &found {
                    let folders = folders(path)?.into_iter();
                    inside.extend(folders.map(|(end, path)| (format!("{name}/{end}"), path)));
                }
                found = inside;
            }
            for (name, folder) in found {
                let active = match fs::read_link(folder.join("active")) {
                    // Only an empty folder is left.
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    active => active?,
                };
                // Only a name, so that it stays in this folder.
                if active.file_name() != Some(active.as_os_str()) {
                    return Err(ErrorKind::InvalidData.into());
                }
                let metadata = KeyFile::read(&folder.join(active).join("metadata"))?;
                parts.insert(name, Part { folder, metadata });
            }
        }
        let config = match parts.is_empty() {
            true => KeyFile::default(),
            false => KeyFile::read(&folder.join("repo/config"))?,
        };
        let pinned = config.list("core", "xa.pinned");
        Ok(Self {
            folder: folder.to_owned(),
            pinned: pinned.map(str::to_owned).collect(),
            parts,
        })
    }

    /// What its own apps need, and what the user pinned.
    fn needed(&self) -> HashSet<String> {
        let names = self.parts.keys();
        let starts = names.filter(|name| name.starts_with("app/") || self.is_pinned(name));
        follow(starts, &[self])
    }

    /// What anything in the other one needs from here.
    fn needed_by(&self, other: &Self) -> HashSet<String> {
        let mut needed = follow(other.parts.keys(), &[other, self]);
        needed.retain(|name| !other.parts.contains_key(name));
        needed
    }

    /// `None` if there are none, or if flatpak would also remove something in `needed`, which it
    /// doesn't know of.
    fn unused(
        &self,
        option: &str,
        kept: &HashSet<String>,
        needed: &HashSet<String>,
        scan: &Scan,
        catalog: &Catalog,
    ) -> Option<Finding<'static>> {
        let parts = self.parts.iter();
        let unused =
            parts.filter(|(name, _)| name.starts_with("runtime/") && !kept.contains(*name));
        let unused: BTreeMap<_, _> = unused.collect();
        let has_to_stay = |(name, part): (&&String, &&Part)| {
            needed.contains(*name) || catalog.user_keeps(&part.folder)
        };
        if unused.is_empty() || unused.iter().any(has_to_stay) {
            return None;
        }
        let folders = unused.values().map(|part| part.folder.clone()).collect();
        let inside = Inside::of(&folders, scan)?;
        let store = self.folder.join("repo/objects");
        let shared = Inside::of(&HashSet::from([store.clone()]), scan)?;
        let names = unused.keys().map(|name| {
            let [_, id, _, branch] = split(name);
            format!("{id} {branch}")
        });
        let mut names: Vec<_> = names.collect();
        if names.len() > 6 {
            let more = names.split_off(5).len();
            names.push(format!("{more} more"));
        }
        let names = names.join(", ");
        let texts = [("<installation>", option), ("<runtimes>", &names)];
        let entry = filled(&BUILT_IN.leftover.flatpak, &texts);
        let path = self.folder.join("runtime");
        let id = id_of(&fs::symlink_metadata(&path).ok()?);
        let freed = inside.alone_with(&shared, scan);
        Some(Finding {
            elsewhere: vec![store],
            ..finding(entry, path, id, freed, inside.newest)
        })
    }

    /// Patterns can leave out parts at the end, and have `*` in each.
    fn is_pinned(&self, name: &str) -> bool {
        self.pinned.iter().any(|pattern| {
            let pattern = pattern.trim_start_matches("runtime/").split('/');
            let mut parts = pattern.zip(name.split('/').skip(1));
            // Everything after a `*` fits, so rather too much is pinned.
            parts.all(|(pattern, part)| match pattern.split_once('*') {
                Some((start, _)) => part.starts_with(start),
                None => pattern.is_empty() || pattern == part,
            })
        })
    }
}

/// What these need, and what that needs in turn.
fn follow<'a>(
    starts: impl Iterator<Item = &'a String>,
    installations: &[&Installation],
) -> HashSet<String> {
    let all = installations.iter().flat_map(|of| of.parts.keys());
    let all: Vec<_> = all.collect();
    let (mut queue, mut needed) = (starts.cloned().collect::<Vec<_>>(), HashSet::new());
    while let Some(name) = queue.pop() {
        if needed.insert(name.clone()) {
            let parts = installations.iter().filter_map(|of| of.parts.get(&name));
            queue.extend(parts.flat_map(|part| part.metadata.needs(&name, &all)));
        }
    }
    needed
}

/// `runtime/org.gnome.Platform/x86_64/50` in its parts.
fn split(name: &str) -> [&str; 4] {
    let mut parts = name.splitn(4, '/');
    [(); 4].map(|()| parts.next().unwrap_or_default())
}

impl KeyFile {
    fn read(path: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(ErrorKind::InvalidData.into());
        }
        let (mut keys, mut group) = (Vec::new(), "");
        let text = fs::read_to_string(path)?;
        for line in text.lines().map(str::trim) {
            let title = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'));
            group = title.unwrap_or(group);
            let (key, value) = match title {
                Some(_) => ("", ""),
                None => match line.split_once('=') {
                    Some(pair) => pair,
                    None => continue,
                },
            };
            keys.push([group, key.trim(), value.trim()].map(str::to_owned));
        }
        Ok(Self(keys))
    }

    fn get(&self, group: &str, key: &str) -> Option<&str> {
        let mut keys = self.0.iter();
        let found = keys.find(|[in_group, name, _]| in_group == group && name == key);
        found.map(|[_, _, value]| &**value)
    }

    fn list(&self, group: &str, key: &str) -> impl Iterator<Item = &str> {
        let values = self.get(group, key).unwrap_or_default().split(';');
        values.map(str::trim).filter(|value| !value.is_empty())
    }

    /// Its runtime, its SDK and all extensions that it can use.
    fn needs(&self, name: &str, all: &[&String]) -> Vec<String> {
        let [kind, _, arch, own_branch] = split(name);
        let (own, runtime) = match kind {
            "app" => ("Application", self.get("Application", "runtime")),
            _ => ("Runtime", self.get("ExtensionOf", "runtime")),
        };
        // An extension only needs its runtime if it downloads its own data.
        let has_data = kind == "app" || self.get("Extra Data", "").is_some();
        let runtime = runtime.filter(|_| has_data);
        let needed = [runtime, self.get(own, "sdk")].into_iter().flatten();
        let needed = needed.map(|name| format!("runtime/{}", name.trim_start_matches("runtime/")));
        let mut needed: Vec<_> = needed.collect();
        for [group, key, _] in &self.0 {
            let Some(point) = group.strip_prefix("Extension ").filter(|_| key.is_empty()) else {
                continue;
            };
            // What follows the `@` only tells two of the same name apart.
            let point = point.split('@').next().unwrap_or_default();
            let has_more = matches!(self.get(group, "subdirectories"), Some("true" | "1"));
            let mut branches: Vec<_> = self.list(group, "versions").collect();
            if branches.is_empty() {
                branches.push(self.get(group, "version").unwrap_or(own_branch));
            }
            let fits = all.iter().filter(|other| {
                let [kind, id, other_arch, branch] = split(other);
                let end = id.strip_prefix(point);
                let is_named = |end: &str| end.is_empty() || has_more && end.starts_with('.');
                kind == "runtime"
                    && other_arch == arch
                    && branches.contains(&branch)
                    && end.is_some_and(is_named)
            });
            needed.extend(fits.map(|other| (*other).clone()));
        }
        needed
    }
}

/// The folders in a folder, without following symlinks. None if it doesn't exist.
fn folders(path: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let meta = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        meta => meta?,
    };
    if !meta.is_dir() {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut folders = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let name = entry.file_name().into_string();
            folders.push((name.map_err(|_| ErrorKind::InvalidData)?, entry.path()));
        }
    }
    Ok(folders)
}
