//! Everything is checked again right before it moves, as the scan can be old by then.

mod fiemap;
mod look;

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use self::look::Watch;
use self::look::{check_all, shared};
pub(crate) use self::look::{check_unused, open_quietly, shares_all};
use crate::apps::{Computer, Leaving};
use crate::assess::{Assessment, Finding, Source};
use crate::catalog::{Catalog, Clean, Entry, Verdict};
use crate::copies;
use crate::failure::{Failure, Reason};
use crate::leftovers::versions::{is_version, old_versions};
use crate::platform::{FileId, OpenFiles};
use crate::store::{Action, Status, Store, What};
use crate::trash::{Trash, TrashError};
use crate::unknown;
use crate::walker;

/// What a plan is checked against.
#[derive(Clone, Copy)]
pub struct Checks<'c> {
    pub catalog: &'c Catalog,
    pub open: &'c OpenFiles,
    pub watch: Watch<'c>,
}

#[derive(Debug)]
pub struct Plan {
    /// The largest first, as in every list, but inner ones always before those around them.
    pub items: Vec<PlanItem>,
    /// Some of this shares space with other files, so more may be freed.
    pub may_free_more: bool,
    /// Of `Assessment::pins`.
    pins: BTreeSet<PathBuf>,
}

impl Plan {
    /// What moves, in this order.
    pub fn ready(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|item| item.step == Step::Ready)
    }

    /// Apps come first, as what belongs to them only goes once they are gone. If one stays, so does
    /// all that is its own.
    pub(crate) fn put_apps_first(&mut self) {
        let ready = self.items.iter().filter(|item| item.step == Step::Ready);
        let leaving: Vec<_> = ready.filter_map(|item| item.itself().cloned()).collect();
        for item in self.items.iter_mut().filter(|item| item.itself().is_none()) {
            if let Some(app) = &item.app
                && !app.is_gone
                && !leaving.iter().any(|other| Arc::ptr_eq(app, other))
            {
                let error = format!("{} stays, so this does too.", app.app.name);
                item.step = Step::Refused(Failure::new(error, "").into());
            }
        }
        // Those with a package tool are removed before anything moves.
        self.items
            .sort_by_key(|item| (!item.is_app(), item.itself().is_none()));
    }

    /// Puts one more in its place in the order, after all that is inside it. It must not be in
    /// another one. `inner` is inside and doesn't move on its own.
    pub(crate) fn add(
        &mut self,
        finding: &Finding,
        checks: Checks,
        is_confirmed: bool,
        inner: Option<&Path>,
    ) {
        let step = match next_step(finding, checks, is_confirmed) {
            Step::Ready => inner.map_or(Step::Ready, |inner| Step::Refused(would_move_too(inner))),
            step => step,
        };
        let mut item = plan_item(finding, step);
        if item.step == Step::Ready {
            self.items
                .retain(|copy| copy.copy_of.is_none() || !copy.path.starts_with(&item.path));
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
            let shared = shared([&item.path], &HashSet::new(), checks.watch);
            self.may_free_more |= shared > 0;
            item.bytes = item.bytes.saturating_sub(shared);
        }
        let items = || self.items.iter();
        let last = items().rposition(|other| other.path.starts_with(&item.path));
        let first = last.map_or(0, |last| last + 1);
        let at = items()
            .skip(first)
            .position(|other| other.bytes < item.bytes);
        let at = at.map_or(self.items.len(), |at| first + at);
        self.items.insert(at, item);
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
    /// For what purgd doesn't offer, only the user: when it was last changed. It only moves if
    /// that is still so.
    picked: Option<i64>,
    /// The app that this is, or that has to be gone before it goes.
    pub app: Option<Arc<Leaving>>,
    source: Source,
    pub step: Step,
}

impl PlanItem {
    /// Then its package tool removes it, and it can't come back from the Trash.
    pub fn is_app(&self) -> bool {
        self.source == Source::App
    }

    /// The app that this is, however it goes.
    fn itself(&self) -> Option<&Arc<Leaving>> {
        let is_file = |app: &&Arc<Leaving>| {
            self.source == Source::AppFile && app.files().next() == Some(&*self.path)
        };
        self.app
            .as_ref()
            .filter(|app| self.is_app() || is_file(app))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Ready,
    /// The user can run this command. purgd doesn't.
    Run(String),
    Refused(Reason),
}

/// Of `Finding::place`.
type Place<'f> = (Reverse<u64>, &'f Path);

/// `confirmed` are those that the user opened and agreed to, which Review needs.
pub fn plan(
    assessment: &Assessment,
    checks: Checks,
    selection: &HashSet<usize>,
    confirmed: &HashSet<usize>,
) -> Plan {
    let findings = &assessment.findings;
    let steps = selection.iter().map(|i| {
        let is_confirmed = confirmed.contains(i);
        (*i, next_step(&findings[*i], checks, is_confirmed))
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
        // A folder can go with all copies in it.
        let has_to_go_first = finding.source != Source::Copy && step != Some(Step::Ready);
        if let Some(outer) = finding.outer.filter(|_| has_to_go_first) {
            stays[outer] = Some(&finding.path);
        }
        items.extend(step.map(|step| (i, plan_item(finding, step))));
    }
    let order = order(findings, selection);
    items.sort_by_key(|(i, _)| order[*i]);
    let mut items: Vec<_> = items.into_iter().map(|(_, item)| item).collect();
    leave_out_inside(&mut items);
    let is_ready = |item: &&mut PlanItem| item.step == Step::Ready && !item.is_app();
    let paths = items
        .iter_mut()
        .filter(is_ready)
        .map(|item| item.path.clone());
    let paths: HashSet<_> = paths.collect();
    for item in items.iter_mut().filter(is_ready) {
        item.bytes = item
            .bytes
            .saturating_sub(shared([&item.path], &paths, checks.watch));
    }
    Plan {
        items,
        may_free_more: shared(&paths, &paths, checks.watch) > 0,
        pins: assessment.pins.clone(),
    }
}

/// A copy in a folder that goes isn't one to move on its own.
fn leave_out_inside(items: &mut Vec<PlanItem>) {
    let going = items.iter().filter(|item| item.step == Step::Ready);
    let going: HashSet<_> = going.map(|item| item.path.clone()).collect();
    items.retain(|item| {
        let mut around = item.path.ancestors().skip(1);
        item.copy_of.is_none() || !around.any(|folder| going.contains(folder))
    });
}

/// Refuses what is ready if something else in the plan speaks against it: `inner` is inside it and
/// doesn't move on its own.
fn alone(finding: &Finding, inner: Option<&Path>, may_move: &HashSet<&Path>) -> Step {
    let other = finding.may_be_duplicate_of.as_deref();
    if let Some(inner) = inner {
        return Step::Refused(would_move_too(inner));
    } else if let Some(other) = other.filter(|other| {
        let mut around = other.ancestors();
        around.any(|path| may_move.contains(path))
    }) {
        return Step::Refused(both_would_move(other));
    }
    Step::Ready
}

fn would_move_too(inner: &Path) -> Reason {
    let error = format!("{} is inside and would move too.", inner.display());
    Failure::new(error, "Select both.").into()
}

fn both_would_move(other: &Path) -> Reason {
    let error = format!(
        "{} would move too, and then both are gone.",
        other.display()
    );
    Failure::new(error, "Choose only one.").into()
}

/// Goes down the list in as few rounds as possible: only an inner one that is listed below the
/// one around it needs a round before that.
fn order<'f>(
    findings: &'f [Finding],
    selection: &HashSet<usize>,
) -> Vec<(Reverse<usize>, Place<'f>)> {
    let places: Vec<_> = findings.iter().map(Finding::place).collect();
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
        copy_of: finding.may_be_duplicate_of.clone(),
        picked: (finding.source == Source::Unknown).then_some(finding.last_change),
        app: finding.app.clone(),
        source: finding.source,
        step,
    }
}

pub(crate) const NEVER_WHOLE: &str =
    "purgd never cleans all of it, as only you know what you need in there.";
pub(crate) const OUTSIDE: &str = "It's outside your home folder, and purgd can't clean there yet.";
pub(crate) const CANNOT_READ: &str =
    "purgd can't read all of it, so it can't tell whether it is in use.";

fn next_step(finding: &Finding, checks: Checks, is_confirmed: bool) -> Step {
    let Checks {
        catalog,
        open,
        watch,
    } = checks;
    let error = if let Some(error) = catalog.rules_error() {
        return Step::Refused(Reason::Other(error.into()));
    } else if let Some(app) = finding
        .app
        .as_ref()
        .filter(|_| finding.source == Source::App)
    {
        return app.why_not_now().map_or(Step::Ready, Step::Refused);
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
        OUTSIDE
    } else if finding.size_incomplete {
        CANNOT_READ
    } else if let Err(reason) = check_unused(&finding.path, open, watch) {
        return Step::Refused(reason);
    } else if finding.verdict == Verdict::Review
        && !is_confirmed
        // The user named the app.
        && finding.source != Source::AppFile
    {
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
