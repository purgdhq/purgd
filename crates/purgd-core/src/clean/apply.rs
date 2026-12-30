//! Moves what is in a plan. Each item is checked again right before that.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::look::{Watch, check_all, check_unused};
use super::{Plan, PlanItem, must_stay};
use crate::apps::Computer;
use crate::assess::Source;
use crate::catalog::Catalog;
use crate::copies;
use crate::failure::{Failure, Reason};
use crate::leftovers::versions::{is_version, old_versions};
use crate::platform::OpenFiles;
use crate::store::{Action, Status, Store, What};
use crate::trash::{Trash, TrashError};
use crate::unknown;
use crate::walker;

/// An item that fails a check stays where it is. Once `stop` is set, so does the rest. Returns what
/// was tried.
pub fn apply(
    plan: &Plan,
    catalog: &Catalog,
    computer: Computer,
    trash: &Trash,
    store: &Store,
    stop: &AtomicBool,
    on_item: &mut dyn FnMut(&Action),
) -> Vec<Action> {
    let mut stayed: Vec<&Path> = Vec::new();
    // Folders that something moved out of, so purgd itself changed them.
    let mut touched: HashSet<PathBuf> = HashSet::new();
    let mut all = Vec::new();
    for item in plan.ready().filter(|item| !item.is_app()) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // Otherwise it would move along with the one around it.
        let inner = stayed.iter().find(|inner| inner.starts_with(&item.path));
        let checked = match inner {
            Some(inner) => {
                let error = format!("{} is inside and has to stay.", inner.display());
                Err(Failure::new(error, "").into())
            }
            None => check(
                item,
                &catalog.reloaded(),
                computer,
                &plan.pins,
                &touched,
                stop,
            ),
        };
        // A check can take long, so it stops halfway.
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let action = match checked {
            Ok(()) => trash
                .trash(
                    store,
                    &item.path,
                    item.id,
                    &item.name,
                    item.itself().map(|app| &app.app),
                )
                .unwrap_or_else(|error| failed(item, error.into())),
            Err(reason) => {
                let action = failed(item, reason.into());
                // It stays either way, so it doesn't matter if this can't be logged.
                let _ = store.log(None, &action);
                action
            }
        };
        match action.result {
            Status::Failed(_) => stayed.push(&item.path),
            _ => {
                touched.extend(item.path.parent().map(PathBuf::from));
                // One that stays behind only matters if the same comes back unchanged.
                drop(store.remove_reviewed(&item.path));
            }
        }
        on_item(&action);
        all.push(action);
    }
    all
}

fn failed(item: &PlanItem, why: Failure) -> Action {
    let mut action = Action::new(What::Clean, &item.path, item.bytes, Status::Failed(why));
    action.item = Some(item.entry.name.clone());
    action
}

/// The Trash itself refuses symlinks, other drives, and anything else that is at this path now.
fn check(
    item: &PlanItem,
    catalog: &Catalog,
    computer: Computer,
    pins: &BTreeSet<PathBuf>,
    touched: &HashSet<PathBuf>,
    stop: &AtomicBool,
) -> Result<(), Reason> {
    let path = &item.path;
    if let Some(error) = catalog.rules_error() {
        return Err(Reason::Other(error.into()));
    }
    let on_file = &|| {};
    let watch = Watch { stop, on_file };
    if let Some(app) = &item.app
        && item.itself().is_none()
        && app.app.needs_files(computer)
    {
        let error = format!("{} is still there, so this stays.", app.app.name);
        return Err(Failure::new(error, "").into());
    }
    if item.source == Source::AppFile {
        return check_app_file(item, catalog, watch);
    }
    if item.source == Source::OfApp {
        let is_beside = item.app.as_ref().is_some_and(|app| app.is_next_to_it(path));
        return check_of_app(path, is_beside, catalog, &open_files()?, watch);
    }
    if let Some(last_change) = item.picked {
        return check_picked(path, last_change, catalog, touched, watch);
    }
    check_entry(item, catalog, pins)?;
    match &item.copy_of {
        Some(other) => check_copy(path, other, catalog, watch),
        None => check_unused(path, &open_files()?, watch),
    }
}

fn open_files() -> Result<OpenFiles, Reason> {
    Ok(OpenFiles::current().map_err(Failure::from)?)
}

/// An app that is one file, or its entry in the menu.
fn check_app_file(item: &PlanItem, catalog: &Catalog, watch: Watch) -> Result<(), Reason> {
    let path = &item.path;
    if let Some(entry) = catalog.kept_of_app(path) {
        return Err(must_stay(entry));
    } else if !item.app.as_ref().is_some_and(|app| app.has_file(path)) {
        return Err(Failure::from(TrashError::ChangedSinceScan).into());
    }
    check_unused(path, &open_files()?, watch)
}

/// What purgd doesn't know, and the user picked. It has to be as it was in the list.
fn check_picked(
    path: &Path,
    last_change: i64,
    catalog: &Catalog,
    touched: &HashSet<PathBuf>,
    watch: Watch,
) -> Result<(), Reason> {
    if let Some(lock) = unknown::lock(path, catalog) {
        return Err(Failure::new(lock.why, "").into());
    }
    // In one go, as there can be millions of files in it.
    let mut newest = i64::MIN;
    check_all(path, &open_files()?, watch, &mut |path, meta| {
        if !touched.contains(path) {
            newest = newest.max(walker::last_change(meta));
        }
    })?;
    // A clock that was set back since then hides what changed.
    match newest <= last_change && last_change <= walker::clock() {
        true => Ok(()),
        false => {
            let error = "It changed since you saw it in the list.";
            Err(Failure::new(error, "Scan again.").into())
        }
    }
}

/// Whether nothing says that it has to stay, or that something inside does.
fn check_entry(item: &PlanItem, catalog: &Catalog, pins: &BTreeSet<PathBuf>) -> Result<(), Reason> {
    let path = &item.path;
    let found = catalog.find(path);
    let is_of_tool = is_version(catalog, path) && found.as_ref().is_some_and(|f| !f.is_user_rule);
    let entry = match is_of_tool {
        true if old_versions(catalog, pins).contains_key(path) => None,
        true => {
            let error = "Something needs this version now.";
            return Err(Failure::new(error, "Scan again.").into());
        }
        // It is in a folder of the user, which stays.
        false if item.copy_of.is_some() && copies::place(path, catalog).is_some() => None,
        false => found.map(|found| found.entry),
    };
    let stays = entry.filter(|entry| entry.verdict().stays());
    let inside = catalog.kept_inside(path, entry.unwrap_or(&item.entry));
    match stays.or(inside.first().copied()) {
        Some(entry) => Err(must_stay(entry)),
        None => Ok(()),
    }
}

/// Whether the `other` one is still the same, byte for byte.
fn check_copy(path: &Path, other: &Path, catalog: &Catalog, watch: Watch) -> Result<(), Reason> {
    let compared = copies::compare(path, other, catalog, watch.stop, &|_| {})?;
    let open = open_files()?;
    check_unused(path, &open, watch)?;
    check_unused(other, &open, watch)?;
    // Nothing slow comes between this and the move.
    match copies::states(path, other).is_ok_and(|now| now == compared) {
        true => Ok(()),
        false => Err(copies::changed().into()),
    }
}

/// What belongs to an app can go although it is in a hidden folder, but nothing that is protected
/// or that the user keeps. See safety rule 3.
fn check_of_app(
    path: &Path,
    is_beside: bool,
    catalog: &Catalog,
    open: &OpenFiles,
    watch: Watch,
) -> Result<(), Reason> {
    let mut places = catalog.app_places.iter();
    let is_place = places.any(|place| place.starts_with(path));
    let mut places = catalog.app_places.iter();
    if is_place || !is_beside && !places.any(|place| path.starts_with(place)) {
        return Err(Failure::new("It isn't a folder of an app.", "").into());
    }
    let mut stays = catalog.kept_of_app(path).cloned();
    check_all(path, open, watch, &mut |inside, _| {
        let name = inside.file_name().unwrap_or_default();
        if stays.is_none() && catalog.has_name(name) {
            stays = catalog.kept_of_app(inside).cloned();
        }
    })?;
    stays.map_or(Ok(()), |entry| Err(must_stay(&entry)))
}
