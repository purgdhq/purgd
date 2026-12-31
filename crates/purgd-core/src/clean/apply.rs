//! Moves what is in a plan. Each item is checked again right before that.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::look::{check_all, check_unused};
use super::{Plan, PlanItem, must_stay};
use crate::apps::Computer;
use crate::assess::Source;
use crate::builds;
use crate::catalog::Catalog;
use crate::copies;
use crate::failure::shown;
use crate::failure::{Failure, Reason};
use crate::leftovers::replaced::{programs_of, replaced};
use crate::leftovers::versions::{is_version, old_versions};
use crate::platform::{FileId, OpenFiles, id_of};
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
    // What purgd itself changed: folders that something moved out of, and files that moved, which
    // can have another name too.
    let mut touched: HashSet<FileId> = HashSet::new();
    let mut all = Vec::new();
    for item in plan
        .ready()
        .filter(|item| !item.is_app() && item.system().is_none())
    {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // Otherwise it would move along with the one around it.
        let inner = stayed.iter().find(|inner| inner.starts_with(&item.path));
        let checked = match inner {
            Some(inner) => {
                let error = format!("{} is inside and has to stay.", shown(inner, &catalog.home));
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
                    &item.entry.name,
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
                let folder = item.path.parent().map(fs::symlink_metadata);
                touched.extend(folder.and_then(Result::ok).map(|meta| id_of(&meta)));
                touched.extend(item.last_change.map(|_| item.id));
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
    touched: &HashSet<FileId>,
    stop: &AtomicBool,
) -> Result<(), Reason> {
    let path = &item.path;
    if let Some(error) = catalog.rules_error() {
        return Err(Reason::Other(error.into()));
    }
    if let Some(app) = &item.app
        && item.itself().is_none()
        && app.app.needs_files(computer)
    {
        let error = format!("{} is still there, so this stays.", app.app.name);
        return Err(Failure::new(error, "").into());
    }
    match item.source {
        Source::OfApp => {
            let is_beside = item.app.as_ref().is_some_and(|app| app.is_next_to_it(path));
            return check_of_app(path, is_beside, catalog, &open_files(computer)?, stop);
        }
        Source::AppFile => check_app_file(
            item,
            Computer {
                catalog,
                ..computer
            },
        )?,
        Source::Unknown => {
            if let Some(lock) = unknown::lock(path, catalog) {
                return Err(Failure::new(lock.why, "").into());
            }
        }
        Source::Build => {
            check_entry(item, catalog, pins)?;
            let made = builds::made_now(path, catalog);
            if !made.is_some_and(|entry| item.entry.name.starts_with(&entry.name)) {
                return Err(Failure::from(TrashError::ChangedSinceScan).into());
            }
        }
        _ => check_entry(item, catalog, pins)?,
    }
    match item.last_change {
        _ if item.source == Source::Copy => check_copy(path, &item.same, catalog, computer, stop),
        Some(last_change) => check_unchanged(item, last_change, touched, computer, stop),
        None => {
            let open = open_files(computer)?;
            let running = programs_of(catalog, path, &open);
            Reason::in_use(&running).map_or_else(|| check_unused(path, &open, stop), Err)
        }
    }
}

fn open_files(computer: Computer) -> Result<OpenFiles, Reason> {
    Ok((computer.open_files)().map_err(Failure::from)?)
}

/// An app that is one file or folder, or its entry in the menu.
fn check_app_file(item: &PlanItem, computer: Computer) -> Result<(), Reason> {
    let (path, open) = (&item.path, open_files(computer)?);
    if let Some(entry) = computer.catalog.kept_of_app(path) {
        return Err(must_stay(entry));
    } else if !item
        .app
        .as_ref()
        .is_some_and(|app| app.has_file(path, computer, &open))
    {
        return Err(Failure::from(TrashError::ChangedSinceScan).into());
    }
    Ok(())
}

/// Whether it is unused and as it was in the list.
fn check_unchanged(
    item: &PlanItem,
    last_change: i64,
    touched: &HashSet<FileId>,
    computer: Computer,
    stop: &AtomicBool,
) -> Result<(), Reason> {
    // In one go, as there can be millions of files in it.
    let mut newest = i64::MIN;
    check_all(&item.path, &open_files(computer)?, stop, &mut |_, meta| {
        if !touched.contains(&id_of(meta)) {
            newest = newest.max(walker::last_change(meta));
        }
    })?;
    // A clock that was set back since then hides what changed.
    match newest <= last_change && last_change <= walker::clock() {
        true => Ok(()),
        false if item.source != Source::Unknown => {
            Err(Failure::from(TrashError::ChangedSinceScan).into())
        }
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
        true if replaced(catalog).contains_key(path) => None,
        true if old_versions(catalog, pins).contains_key(path) => None,
        true => {
            let error = "Something needs this version now.";
            return Err(Failure::new(error, "Scan again.").into());
        }
        // It is in a folder of the user, which stays.
        false if item.source == Source::Copy && copies::place(path, catalog).is_some() => None,
        false => found.map(|found| found.entry),
    };
    let stays = entry.filter(|entry| entry.verdict().stays());
    let inside = catalog.kept_inside(path, entry.unwrap_or(&item.entry));
    match stays.or(inside.first().copied()) {
        Some(entry) => Err(must_stay(entry)),
        None => Ok(()),
    }
}

/// Whether one of the `others` is still the same, byte for byte. If not, says why the first isn't.
fn check_copy(
    path: &Path,
    others: &[PathBuf],
    catalog: &Catalog,
    computer: Computer,
    stop: &AtomicBool,
) -> Result<(), Reason> {
    let mut why = None;
    for other in others {
        match check_same(path, other, catalog, computer, stop) {
            Ok(()) => return Ok(()),
            Err(reason) => drop(why.get_or_insert(reason)),
        }
    }
    Err(why.unwrap_or_else(|| Failure::new("No other copy of it stays.", "").into()))
}

fn check_same(
    path: &Path,
    other: &Path,
    catalog: &Catalog,
    computer: Computer,
    stop: &AtomicBool,
) -> Result<(), Reason> {
    let compared = copies::compare(path, other, catalog, stop, &|_| {})?;
    let open = open_files(computer)?;
    check_unused(path, &open, stop)?;
    check_unused(other, &open, stop)?;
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
    stop: &AtomicBool,
) -> Result<(), Reason> {
    let mut places = catalog.app_places.iter();
    let is_place = places.any(|place| place.starts_with(path));
    let mut places = catalog.app_places.iter();
    let mut browsers = catalog.browsers.iter();
    let is_browser = browsers.any(|(folder, _)| folder == path);
    if is_place || !is_beside && !is_browser && !places.any(|place| path.starts_with(place)) {
        return Err(Failure::new("It isn't a folder of an app.", "").into());
    }
    let mut stays = catalog.kept_from_app(path).cloned();
    check_all(path, open, stop, &mut |inside, _| {
        let name = inside.file_name().unwrap_or_default();
        if stays.is_none() && catalog.has_name(name) {
            stays = catalog.kept_from_app(inside).cloned();
        }
    })?;
    stays.map_or(Ok(()), |entry| Err(must_stay(&entry)))
}
