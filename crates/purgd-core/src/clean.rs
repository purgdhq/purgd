//! Everything is checked again right before it moves, as the scan can be old by then.

mod fiemap;

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{FsWord, OFlags};

use crate::assess::{Assessment, Finding};
use crate::catalog::{Catalog, Clean, Entry, Verdict};
use crate::downloads::copies;
use crate::failure::{Failure, Reason};
use crate::platform::{FileId, OpenFiles, id_of, on_disk};
use crate::store::{Action, Status, Store, What};
use crate::trash::{Trash, TrashError};

#[derive(Debug)]
pub struct Plan {
    /// In the order of a list with Safe before Review and the largest first, but inner ones
    /// always before those around them.
    pub items: Vec<PlanItem>,
    /// Some of this shares space with other files, so more may be freed.
    pub may_free_more: bool,
}

impl Plan {
    /// What moves, in this order.
    pub fn ready(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|item| item.step == Step::Ready)
    }

    /// Puts one more in its place in the order. It must not be in or around another one.
    pub(crate) fn add(
        &mut self,
        finding: &Finding,
        catalog: &Catalog,
        open: &OpenFiles,
        is_confirmed: bool,
        seen: Option<Seen>,
    ) {
        let step = next_step(finding, catalog, open, is_confirmed);
        let mut item = PlanItem {
            seen,
            ..plan_item(finding, step)
        };
        if item.step == Step::Ready {
            for copy in self
                .items
                .iter_mut()
                .filter(|other| other.step == Step::Ready)
            {
                if let Some(other) = &copy.copy_of
                    && other.starts_with(&item.path)
                {
                    copy.step = Step::Refused(both_would_move(other));
                }
            }
            let shared = shared([&item.path], &HashSet::new());
            self.may_free_more |= shared > 0;
            item.bytes = item.bytes.saturating_sub(shared);
        }
        let place = |item: &PlanItem| {
            let needs_look = item.entry.verdict() == Verdict::Review;
            (needs_look, Reverse(item.bytes))
        };
        let mut items = self.items.iter();
        let at = items.position(|other| place(other) > place(&item));
        self.items.insert(at.unwrap_or(self.items.len()), item);
    }
}

#[derive(Debug)]
pub struct PlanItem {
    pub path: PathBuf,
    pub id: FileId,
    pub bytes: u64,
    pub entry: Entry,
    /// What it is called once it was checked.
    name: String,
    /// It only moves if this one is still the same.
    pub copy_of: Option<PathBuf>,
    /// It only moves if it still looks like this.
    seen: Option<Seen>,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Ready,
    /// The user can run this command. purgd doesn't.
    Run(String),
    Refused(Reason),
}

/// Of `Finding::place_in_plan`.
type Place<'f> = (bool, (Reverse<u64>, &'f Path));

/// `confirmed` are those that the user opened and agreed to, which Review needs.
pub fn plan(
    assessment: &Assessment,
    catalog: &Catalog,
    open: &OpenFiles,
    selection: &HashSet<usize>,
    confirmed: &HashSet<usize>,
) -> Plan {
    let findings = &assessment.findings;
    let steps = selection.iter().map(|i| {
        let is_confirmed = confirmed.contains(i);
        (*i, next_step(&findings[*i], catalog, open, is_confirmed))
    });
    let mut steps: HashMap<_, _> = steps.collect();
    let is_used = |i: &usize| matches!(steps[i], Step::Refused(Reason::InUse(_)));
    let may_move = selection.iter().filter(|i| !is_used(i));
    let may_move: HashSet<_> = may_move.map(|i| &*findings[*i].path).collect();
    // For each finding, one inside it that doesn't move on its own.
    let mut stays: Vec<Option<&Path>> = vec![None; findings.len()];
    let mut items = Vec::new();
    for (i, finding) in findings.iter().enumerate().rev() {
        let step = steps.remove(&i).map(|step| match step {
            Step::Ready => alone(finding, stays[i], &may_move),
            step => step,
        });
        if let Some(outer) = finding.outer.filter(|_| step != Some(Step::Ready)) {
            stays[outer] = Some(&finding.path);
        }
        items.extend(step.map(|step| (i, plan_item(finding, step))));
    }
    let order = order(findings, selection);
    items.sort_by_key(|(i, _)| order[*i]);
    let mut items: Vec<_> = items.into_iter().map(|(_, item)| item).collect();
    let is_ready = |item: &&mut PlanItem| item.step == Step::Ready;
    let paths = items
        .iter_mut()
        .filter(is_ready)
        .map(|item| item.path.clone());
    let paths: HashSet<_> = paths.collect();
    for item in items.iter_mut().filter(is_ready) {
        item.bytes = item.bytes.saturating_sub(shared([&item.path], &paths));
    }
    Plan {
        items,
        may_free_more: shared(&paths, &paths) > 0,
    }
}

/// Refuses what is ready if something else in the plan speaks against it: `inner` is inside it and
/// doesn't move on its own.
fn alone(finding: &Finding, inner: Option<&Path>, may_move: &HashSet<&Path>) -> Step {
    let other = finding.may_be_copy_of.as_deref();
    let why = if let Some(inner) = inner {
        let error = format!("{} is inside and would move too.", inner.display());
        Failure::new(error, "Select both.")
    } else if let Some(other) = other.filter(|other| may_move.contains(other)) {
        return Step::Refused(both_would_move(other));
    } else {
        return Step::Ready;
    };
    Step::Refused(why.into())
}

fn both_would_move(other: &Path) -> Reason {
    let error = format!("{} would move too, and one has to stay.", other.display());
    Failure::new(error, "Choose only one.").into()
}

/// Goes down the list in as few rounds as possible: only an inner one that is listed below the
/// one around it needs a round before that.
fn order<'f>(
    findings: &'f [Finding],
    selection: &HashSet<usize>,
) -> Vec<(Reverse<usize>, Place<'f>)> {
    let places: Vec<Place> = findings.iter().map(Finding::place_in_plan).collect();
    // How many rounds come after the one of each.
    let mut rounds = vec![0; findings.len()];
    // Those around others come first in the findings. If one isn't selected, then the ones
    // around it can't move.
    for i in (0..findings.len()).filter(|i| selection.contains(i)) {
        if let Some(outer) = findings[i].outer.filter(|outer| selection.contains(outer)) {
            rounds[i] = rounds[outer] + usize::from(places[i] > places[outer]);
        }
    }
    rounds.into_iter().map(Reverse).zip(places).collect()
}

fn plan_item(finding: &Finding, step: Step) -> PlanItem {
    PlanItem {
        path: finding.path.clone(),
        id: finding.id,
        bytes: finding.freed,
        entry: finding.entry.clone().into_owned(),
        name: finding.exact_name().to_owned(),
        copy_of: finding.may_be_copy_of.clone(),
        seen: None,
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
                shared += bytes.unwrap_or(on_disk(meta));
            }
        };
        let meta = fs::symlink_metadata(path);
        if meta
            .and_then(|meta| look_at_all(path, &meta, others, &mut look))
            .is_err()
        {
            return u64::MAX;
        }
    }
    shared
}

/// Then removing it frees nothing.
pub(crate) fn shares_all(file: &Path, meta: &Metadata) -> bool {
    shared([&file.to_owned()], &HashSet::new()) >= on_disk(meta)
}

/// Without changing when it was last read, where that is allowed.
pub(crate) fn open_quietly(path: &Path) -> io::Result<File> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)
    };
    open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))
}

pub const NEVER_WHOLE: &str =
    "purgd never cleans all of it, as only you know what you need in there.";
pub const CANNOT_READ: &str = "purgd can't read all of it, so it can't tell whether it is in use.";

fn next_step(finding: &Finding, catalog: &Catalog, open: &OpenFiles, is_confirmed: bool) -> Step {
    let error = if let Some(error) = catalog.rules_error() {
        return Step::Refused(Reason::Other(error.into()));
    } else if let Some(reason) = &finding.reason {
        reason
    } else if finding.clean.is_none() {
        return Step::Refused(must_stay(&finding.entry));
    } else if finding.clean == Some(Clean::Tool) {
        return Step::Run(finding.entry.tool_command.clone().unwrap_or_default());
    } else if finding.clean == Some(Clean::NeverWhole) {
        let next = "Remove what you don't need yourself.";
        return Step::Refused(Failure::new(NEVER_WHOLE, next).into());
    } else if !finding.path.starts_with(&catalog.home) {
        "It's outside your home folder, and purgd can't clean there yet."
    } else if finding.size_incomplete {
        CANNOT_READ
    } else if let Err(reason) = check_unused(&finding.path, open) {
        return Step::Refused(reason);
    } else if finding.verdict == Verdict::Review && !is_confirmed {
        return Step::Refused(Reason::NeedsLook);
    } else {
        return Step::Ready;
    };
    Step::Refused(Failure::new(error, "").into())
}

fn must_stay(entry: &Entry) -> Reason {
    Failure::new(format!("It has to stay: {}.", entry.name), "").into()
}

/// An item that fails a check stays where it is. Once `stop` is set, so does the rest. Returns what
/// was tried.
pub fn apply(
    plan: &Plan,
    catalog: &Catalog,
    trash: &Trash,
    store: &Store,
    stop: &AtomicBool,
    on_item: &mut dyn FnMut(&Action),
) -> Vec<Action> {
    let mut stayed: Vec<&Path> = Vec::new();
    let mut all = Vec::new();
    for item in plan.ready() {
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
            None => check(item, &catalog.reloaded(), stop),
        };
        // Comparing takes long, so it stops halfway.
        if item.copy_of.is_some() && stop.load(Ordering::Relaxed) {
            break;
        }
        let action = match checked {
            Ok(()) => trash
                .trash(store, &item.path, item.id, &item.name)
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
            // One that stays behind only matters if the same comes back unchanged.
            _ => drop(store.remove_reviewed(&item.path)),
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
fn check(item: &PlanItem, catalog: &Catalog, stop: &AtomicBool) -> Result<(), Reason> {
    let path = &item.path;
    if let Some(error) = catalog.rules_error() {
        return Err(Reason::Other(error.into()));
    }
    let entry = catalog.find(path).map(|found| found.entry);
    let stays = entry.filter(|entry| entry.verdict().stays());
    let inside = catalog.kept_inside(path, entry.unwrap_or(&item.entry));
    if let Some(entry) = stays.or(inside.first().copied()) {
        return Err(must_stay(entry));
    }

    let look = || Ok::<_, Reason>(OpenFiles::current().map_err(Failure::from)?);
    let Some(other) = &item.copy_of else {
        check_unused(path, &look()?)?;
        return match item.seen {
            Some(before) if seen(path)? != before => {
                let error = "It changed since you saw it in the list.";
                Err(Failure::new(error, "Look at it again.").into())
            }
            _ => Ok(()),
        };
    };
    let compared = copies::compare(path, other, catalog, stop, &|_| {})?;
    let open = look()?;
    check_unused(path, &open)?;
    check_unused(other, &open)?;
    // Nothing slow comes between this and the move.
    match copies::states(path, other).is_ok_and(|now| now == compared) {
        true => Ok(()),
        false => Err(copies::changed().into()),
    }
}

pub(crate) fn check_unused(path: &Path, open: &OpenFiles) -> Result<(), Reason> {
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::from(TrashError::Gone))?;
    let mut programs = BTreeSet::new();
    let mut look = |_: &Path, meta: &Metadata| {
        programs.extend(open.in_use.get(&id_of(meta)).into_iter().flatten())
    };
    look_at_all(path, &meta, &HashSet::new(), &mut look)
        .map_err(|error| Failure::new(format!("It can't be checked: {error}."), ""))?;
    if programs.is_empty() {
        return Ok(());
    }
    Err(Reason::InUse(programs.into_iter().cloned().collect()))
}

/// How something looked, with all that is in it. Any change, also of a name or inside a file, makes
/// the newest one newer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    newest: (i64, i64),
    count: usize,
}

pub(crate) fn seen(path: &Path) -> Result<Seen, Reason> {
    let mut seen = Seen {
        newest: (i64::MIN, 0),
        count: 0,
    };
    let mut look = |_: &Path, meta: &Metadata| {
        seen.newest = seen.newest.max((meta.ctime(), meta.ctime_nsec()));
        seen.count += 1;
    };
    let meta = fs::symlink_metadata(path).map_err(|_| Failure::from(TrashError::Gone))?;
    look_at_all(path, &meta, &HashSet::new(), &mut look)
        .map_err(|error| Failure::new(format!("It can't be checked: {error}."), ""))?;
    Ok(seen)
}

/// Never follows symlinks, and leaves out what is in `others`.
fn look_at_all(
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
                look_at_all(&path, &inner, others, look)?;
            }
        }
    }
    Ok(())
}
