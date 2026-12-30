//! Apps in one file, which no tool installed. purgd reads how such a file begins, and never starts
//! it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use super::{App, Computer, Entry, Folder, Installed, Leaving, Result, Tool, entries_in};
use super::{program, programs_in};
use crate::clean::open_quietly;
use crate::failure::Failure;
use crate::key_file::KeyFile;
use crate::platform::{Home, OpenFiles, modified, on_disk};

fn menu(home: &Home) -> Vec<PathBuf> {
    entries_in(&home.data().join("applications"))
}

/// Whether it is one by its own bytes, whatever it is called.
fn is_image(path: &Path) -> bool {
    let is_file = fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
    let mut start = [0; 11];
    let mut read = || open_quietly(path)?.read_exact_at(&mut start, 0);
    is_file
        && read().is_ok()
        && start.starts_with(b"\x7fELF")
        && matches!(start[8..], [b'A', b'I', 1 | 2])
}

/// The program that this entry starts, if all that it runs is about that.
fn target(entry: &Path) -> Option<PathBuf> {
    let file = KeyFile::read(entry).ok()?;
    let main = program(file.get("Desktop Entry", "Exec")?).replace("%%", "%");
    let mut lines = file.keys.iter().filter(|[_, key, _]| key == "Exec");
    let is_only = lines.all(|[_, _, line]| line.replace("%%", "%").contains(&main));
    (is_only && main.starts_with('/')).then(|| main.into())
}

/// Returns the files that are of these apps.
pub(super) fn add_all(installed: &mut Installed, computer: Computer) -> BTreeSet<PathBuf> {
    let mut images: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for folder in computer.catalog.image_places() {
        let files = fs::read_dir(folder).into_iter().flatten().flatten();
        images.extend(files.map(|file| (file.path(), Vec::new())));
    }
    for entry in menu(computer.home) {
        if let Some(image) = target(&entry) {
            images.entry(image).or_default().push(entry);
        }
    }
    let is_inside = |path: &Path| {
        let is_up = |part| part == Component::ParentDir;
        path.starts_with(&computer.home.path) && !path.components().any(is_up)
    };
    images.retain(|path, _| is_inside(path) && is_image(path));
    let mut own = BTreeSet::new();
    for (place, menu) in images {
        let (Some(path), Some(stem)) = (place.to_str(), place.file_stem()) else {
            continue;
        };
        let stem = stem.to_string_lossy().into_owned();
        let file = place.file_name().unwrap_or_default().to_string_lossy();
        let mut app = App {
            name: String::new(),
            tool: Tool::AppImage,
            package: path.to_owned(),
            version: String::new(),
            names: [stem.to_lowercase()].into(),
            called: [stem.to_lowercase(), file.to_lowercase()].into(),
            place: place.clone(),
        };
        for entry in menu.iter().filter_map(|path| Entry::read(path)) {
            app.names.extend(entry.names);
            app.called.extend(entry.called);
            if app.name.is_empty() {
                app.name = entry.name;
            }
        }
        if app.name.is_empty() {
            app.name = stem;
        }
        installed.own(app.names.clone(), &app.id());
        installed.apps.push(app);
        own.insert(place);
        own.extend(menu);
    }
    own
}

/// What can't be read counts as there.
pub(super) fn is_there(app: &App) -> bool {
    !matches!(fs::exists(&app.package), Ok(false))
}

/// Whether this is still the app, or only about it.
pub(super) fn is_of(app: &App, path: &Path) -> bool {
    match path == app.place {
        true => is_image(path),
        false => target(path).as_ref() == Some(&app.place),
    }
}

pub(super) fn leaving(app: &App, computer: Computer, open: &OpenFiles) -> Result<Leaving> {
    let App { name, place, .. } = app;
    if let Some(entry) = computer.catalog.kept_of_app(place) {
        let error = format!("{name} can't be removed. It has to stay: {}.", entry.name);
        return Err(Failure::new(error, ""));
    }
    let mut menu = menu(computer.home);
    menu.retain(|path| is_of(app, path) && computer.catalog.kept_of_app(path).is_none());
    menu.sort_unstable();
    let menu = menu
        .iter()
        .filter_map(|path| Some(path.to_str()?.to_owned()));
    Ok(Leaving {
        app: app.clone(),
        is_gone: false,
        others: Vec::new(),
        data: None,
        has_other_people: false,
        bytes: bytes(place),
        newest: modified(place),
        in_use: programs_in(place, open).into_iter().collect(),
        parts: [app.package.clone()].into_iter().chain(menu).collect(),
    })
}

/// With another name somewhere else, nothing is free afterwards.
pub(crate) fn bytes(file: &Path) -> u64 {
    let meta = fs::symlink_metadata(file).ok();
    meta.filter(|meta| meta.nlink() == 1)
        .map_or(0, |meta| on_disk(&meta))
}

/// If the user made these next to it, it keeps everything in there.
pub(super) fn folders(app: &App) -> impl Iterator<Item = Folder> {
    let paths = [".home", ".config"].map(|end| PathBuf::from(format!("{}{end}", app.package)));
    let is_folder = |path: &PathBuf| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    paths.into_iter().filter(is_folder).map(|path| Folder {
        path,
        is_cache: false,
        is_by_name: false,
    })
}
