//! Remove it safely: what cleaning would do, and doing it. Everything is checked again
//! right before it moves, as the scan can be old by then.

mod fiemap;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{FsWord, OFlags};

use crate::assess::{Assessment, Finding};
use crate::catalog::{Catalog, Clean, Entry, Verdict};
use crate::platform::{FileId, OpenFiles, id_of};
use crate::store::{Action, Store};
use crate::trash::{Trash, TrashError};

#[derive(Debug)]
pub struct Plan {
    /// Inner ones before those around them.
    pub items: Vec<PlanItem>,
    /// Space that is free again for certain, once everything that is ready was cleaned
    /// and then deleted from the Trash.
    pub bytes: u64,
    /// Some of this shares space with other files, so more may be freed.
    pub may_free_more: bool,
    /// Programs of this user that can't be checked, so they may use some of this.
    pub unchecked: BTreeSet<String>,
}

#[derive(Debug)]
pub struct PlanItem {
    pub path: PathBuf,
    pub id: FileId,
    /// The same for this one alone.
    pub bytes: u64,
    pub files: u64,
    /// Explains it, with the condition.
    pub entry: Entry,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Ready,
    /// The user can run this command. purgd doesn't.
    Run(String),
    Refused(String),
}

/// What cleaning these findings would do. `confirmed` are those that the user opened
/// and agreed to, which Review needs. Changes nothing.
pub fn plan(
    assessment: &Assessment,
    catalog: &Catalog,
    selection: &HashSet<usize>,
    confirmed: &HashSet<usize>,
) -> Plan {
    let findings = &assessment.findings;
    // For each finding, one inside it that doesn't move on its own.
    let mut stays: Vec<Option<&Path>> = vec![None; findings.len()];
    let (mut items, mut ready) = (Vec::new(), Vec::new());
    for (i, finding) in findings.iter().enumerate().rev() {
        let is_selected = selection.contains(&i);
        let mut step = next_step(finding, catalog, confirmed.contains(&i));
        if let (Step::Ready, Some(inner)) = (&step, stays[i]) {
            let inner = inner.display();
            step = Step::Refused(format!(
                "{inner} is inside and would move too. Select both."
            ));
        }
        if is_selected && step == Step::Ready {
            ready.push(i);
        } else if let Some(outer) = finding.outer {
            stays[outer] = Some(&finding.path);
        }
        if is_selected {
            items.push(plan_item(finding, step));
        }
    }
    let is_ready = |item: &&mut PlanItem| item.step == Step::Ready;
    let paths = items
        .iter_mut()
        .filter(is_ready)
        .map(|item| item.path.clone());
    let paths: HashSet<_> = paths.collect();
    for item in items.iter_mut().filter(is_ready) {
        item.bytes = item.bytes.saturating_sub(shared([&item.path], &paths));
    }
    let all = shared(&paths, &paths);
    Plan {
        items,
        bytes: assessment.freed(ready).saturating_sub(all),
        may_free_more: all > 0,
        unchecked: assessment.unchecked.clone(),
    }
}

pub(crate) fn plan_item(finding: &Finding, step: Step) -> PlanItem {
    PlanItem {
        path: finding.path.clone(),
        id: finding.id,
        bytes: finding.freed,
        files: finding.files,
        entry: finding.entry.clone().into_owned(),
        step,
    }
}

/// Space in these that other files share without having the same inode. Everything, if
/// that can't be found out. Leaves out what is in `others`, but not in `paths`.
fn shared<'p>(paths: impl IntoIterator<Item = &'p PathBuf>, others: &HashSet<PathBuf>) -> u64 {
    const BTRFS: FsWord = 0x9123_683e;
    const XFS: FsWord = 0x5846_5342;
    let mut shared = 0;
    let mut names = HashMap::new();
    for path in paths {
        let is_sharing = |fs: rustix::fs::StatFs| [BTRFS, XFS].contains(&fs.f_type);
        if !rustix::fs::statfs(path).is_ok_and(is_sharing) {
            continue;
        }
        let mut look = |path: &Path, meta: &Metadata| {
            let found: &mut u64 = names.entry(id_of(meta)).or_default();
            *found += 1;
            // With names elsewhere it isn't in the size to begin with.
            if meta.is_file() && *found == meta.nlink() {
                let bytes = open_quietly(path).and_then(|file| Ok(fiemap::shared_bytes(&file)?));
                shared += bytes.unwrap_or(meta.blocks() * 512);
            }
        };
        let meta = fs::symlink_metadata(path);
        if meta
            .and_then(|meta| each(path, &meta, others, &mut look))
            .is_err()
        {
            return u64::MAX;
        }
    }
    shared
}

/// Without changing when it was last read, where that is allowed.
fn open_quietly(path: &Path) -> io::Result<File> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)
    };
    open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))
}

fn next_step(finding: &Finding, catalog: &Catalog, is_confirmed: bool) -> Step {
    let reason = if let Some(error) = catalog.rules_error() {
        &error.to_string()
    } else if let Some(reason) = &finding.reason {
        reason
    } else if finding.clean.is_none() {
        return Step::Refused(must_stay(&finding.entry));
    } else if finding.clean == Some(Clean::Tool) {
        return Step::Run(finding.entry.tool_command.clone().unwrap_or_default());
    } else if finding.clean == Some(Clean::NeverWhole) {
        "purgd never cleans all of it, as only you know what you need in there. Remove what you don't need yourself."
    } else if !finding.path.starts_with(&catalog.home) {
        "It's outside your home folder, and purgd can't clean there yet."
    } else if finding.size_incomplete {
        "purgd can't read all of it, so it can't tell whether it is in use."
    } else if finding.verdict == Verdict::Review && !is_confirmed {
        "Look at it first and confirm it: only you know whether you still need it."
    } else {
        return Step::Ready;
    };
    Step::Refused(reason.to_owned())
}

fn must_stay(entry: &Entry) -> String {
    format!("It has to stay: {}.", entry.name)
}

/// Moves everything that is ready to the Trash, and calls `on_item` after each. An item
/// that fails a check stays where it is. Once `stop` is set, so does the rest.
pub fn apply(
    plan: &Plan,
    catalog: &Catalog,
    trash: &Trash,
    store: &Store,
    stop: &AtomicBool,
    on_item: &mut dyn FnMut(&PlanItem, &Result<Action, String>),
) -> Vec<Result<Action, String>> {
    let mut stayed: Vec<&Path> = Vec::new();
    let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
    let ready = ready.take_while(|_| !stop.load(Ordering::Relaxed));
    let results = ready.map(|item| {
        let refuse = |error: String| {
            // It stays either way, so it doesn't matter if this can't be logged.
            let mut action = Action::new("clean", &item.path, item.bytes, &error);
            action.item = Some(item.entry.name.clone());
            let _ = store.log(None, &action);
            error
        };
        // Otherwise it would move along with the one around it.
        let inner = stayed.iter().find(|inner| inner.starts_with(&item.path));
        let result = match inner {
            Some(inner) => Err(format!("{} is inside and has to stay.", inner.display())),
            None => check(item, &catalog.reloaded()),
        };
        let result = result.map_err(refuse).and_then(|()| {
            let moved = trash.trash(store, &item.path, item.id, &item.entry.name);
            moved.map_err(|error| error.to_string())
        });
        if result.is_err() {
            stayed.push(&item.path);
        } else {
            // One that stays behind only matters if the same comes back unchanged.
            let _ = store.remove_reviewed(&item.path);
        }
        on_item(item, &result);
        result
    });
    results.collect()
}

/// What can have changed since the plan. The Trash itself refuses symlinks, other
/// drives, and anything else that is at this path now.
fn check(item: &PlanItem, catalog: &Catalog) -> Result<(), String> {
    let path = &item.path;
    if let Some(error) = catalog.rules_error() {
        return Err(error.to_string());
    }
    let entry = catalog.find(path).map(|found| found.entry);
    let stays = entry.filter(|e| matches!(e.verdict(), Verdict::Keep | Verdict::Protected));
    let inside = catalog.kept_inside(path, entry.unwrap_or(&item.entry));
    if let Some(entry) = stays.or(inside.first().copied()) {
        return Err(must_stay(entry));
    }

    check_unused(
        path,
        &OpenFiles::current().map_err(|error| error.to_string())?,
    )
}

/// Whether no program has this or something inside it open.
pub(crate) fn check_unused(path: &Path, open: &OpenFiles) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|_| TrashError::Gone.to_string())?;
    let mut programs = BTreeSet::new();
    let mut look = |_: &Path, meta: &Metadata| {
        programs.extend(open.in_use.get(&id_of(meta)).into_iter().flatten())
    };
    each(path, &meta, &HashSet::new(), &mut look)
        .map_err(|error| format!("It can't be checked: {error}."))?;
    if programs.is_empty() {
        return Ok(());
    }
    let them = if programs.len() > 1 { "them" } else { "it" };
    let names: Vec<_> = programs.into_iter().map(String::as_str).collect();
    let names = names.join(", ");
    Err(format!("In use by {names}. Close {them}, then run again."))
}

/// Looks at something and all that is in it. Never follows symlinks,
/// and leaves out what is in `others`.
fn each(
    path: &Path,
    meta: &Metadata,
    others: &HashSet<PathBuf>,
    look: &mut dyn FnMut(&Path, &Metadata),
) -> io::Result<()> {
    look(path, meta);
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let inner = entry.metadata()?;
            if inner.dev() != meta.dev() {
                return Err(io::Error::other("another drive or subvolume is inside it"));
            }
            let path = entry.path();
            if !others.contains(&path) {
                each(&path, &inner, others, look)?;
            }
        }
    }
    Ok(())
}
