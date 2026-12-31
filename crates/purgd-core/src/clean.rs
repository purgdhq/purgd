//! Everything is checked again right before it moves, as the scan can be old by then.

mod apply;
mod fiemap;
mod look;

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use self::apply::apply;
pub(crate) use self::look::check_all;
use self::look::shared;
pub(crate) use self::look::{check_unused, open_quietly, shares_all};
use crate::apps::Leaving;
use crate::assess::{Assessment, Finding, SameFiles, Source};
use crate::catalog::{Catalog, Clean, Entry, System, Verdict};
use crate::failure::shown;
use crate::failure::{Failure, Reason};
use crate::platform::{FileId, OpenFiles};

/// What a plan is checked against.
#[derive(Clone, Copy)]
pub struct Checks<'c> {
    pub catalog: &'c Catalog,
    pub open: &'c OpenFiles,
    pub stop: &'c AtomicBool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// The largest first, as in every list, but inner ones always before those around them.
    pub items: Vec<PlanItem>,
    /// Some of this shares space with other files, so more may be freed.
    pub may_free_more: bool,
    /// Of `Assessment::pins`.
    pins: BTreeSet<PathBuf>,
    /// The space of files with a name in each of these items, and nowhere else.
    shared: Vec<(Vec<PathBuf>, u64)>,
}

impl Plan {
    /// What moves, in this order.
    pub fn ready(&self) -> impl Iterator<Item = &PlanItem> {
        self.items.iter().filter(|item| item.step == Step::Ready)
    }

    /// The space that is free again if only those of [`ready`](Self::ready) move that this says yes
    /// to.
    pub fn freed(&self, moves: impl Fn(usize) -> bool) -> u64 {
        let going = self.ready().enumerate().filter(|(i, _)| moves(*i));
        let going: HashMap<_, _> = going.map(|(_, item)| (&item.path, item.bytes)).collect();
        let shared = self.shared.iter();
        let shared = shared.filter(|(names, _)| names.iter().all(|name| going.contains_key(name)));
        going.values().sum::<u64>() + shared.map(|(_, bytes)| bytes).sum::<u64>()
    }

    /// What belongs to the system. Each of these asks for the password on its own.
    pub fn of_system(&self) -> Vec<Vec<&PlanItem>> {
        let items: Vec<_> = self
            .ready()
            .filter(|item| item.system().is_some())
            .collect();
        let is_with = |one: &&PlanItem, other: &&PlanItem| one.system() == other.system();
        items.chunk_by(is_with).map(<[_]>::to_vec).collect()
    }

    /// Apps come first, as what belongs to them only goes once they are gone. If one stays, so does
    /// all that is its own.
    /// What belongs to the system comes last, by its tools.
    pub(crate) fn put_in_order(&mut self) {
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
            .sort_by_key(|item| (item.system(), !item.is_app(), item.itself().is_none()));
    }

    /// Safety rule 3: of files that are the same, one always stays, whatever a list has ticked. If
    /// only folders around them go, those are folders like any other.
    pub(crate) fn keep_one_of(&mut self, same: &[SameFiles], home: &Path) {
        let places = self.items.iter().enumerate();
        let ready = places.filter(|(_, item)| item.step == Step::Ready);
        let going: HashMap<_, _> = ready.map(|(i, item)| (item.path.clone(), i)).collect();
        for same in same {
            let goes = |path: &&Path| path.ancestors().any(|around| going.contains_key(around));
            let stay: Vec<_> = same.paths().filter(|path| !goes(path)).collect();
            let stay: Vec<_> = stay.into_iter().map(Path::to_owned).collect();
            let error = stay.is_empty().then(|| {
                // The folder that takes the last other one along.
                let mut folders = same.paths().flat_map(|path| path.ancestors().skip(1));
                match folders.find(|folder| going.contains_key(*folder)) {
                    Some(folder) => {
                        let folder = shown(folder, home);
                        format!("{folder} goes with its last other copy, and one has to stay.")
                    }
                    None => "All copies of it would go, and one has to stay.".to_owned(),
                }
            });
            for i in same.paths().filter_map(|path| going.get(path)) {
                let item = &mut self.items[*i];
                if let Some(error) = &error {
                    let why = Failure::new(error.clone(), "Untick one.");
                    item.step = Step::Refused(why.into());
                }
                item.same.clone_from(&stay);
            }
        }
    }

    /// Puts one more in its place in the order, after all that is inside it. It must not be in
    /// another one. `inner` is inside and doesn't move on its own.
    pub(crate) fn add(
        &mut self,
        finding: &Finding,
        checks: Checks,
        is_asked: bool,
        inner: Option<&Path>,
    ) {
        let home = &checks.catalog.home;
        let step = match next_step(finding, checks, is_asked) {
            Step::Ready => alone(inner, home),
            step => step,
        };
        let mut item = plan_item(finding, step);
        if item.step == Step::Ready {
            self.items
                .retain(|copy| copy.source != Source::Copy || !copy.path.starts_with(&item.path));
            let shared = shared([&item.path], &HashSet::new(), checks.stop);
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
    /// Files that are the same and not in the plan. A copy only moves if one of them still is.
    same: Vec<PathBuf>,
    /// When it was last changed, for what is judged by itself and not by its place. It only moves
    /// if that is still so.
    last_change: Option<i64>,
    /// The app that this is, or that has to be gone before it goes.
    pub app: Option<Arc<Leaving>>,
    source: Source,
    /// See [`Finding::parts`].
    pub(crate) parts: Vec<String>,
    pub(crate) elsewhere: Vec<PathBuf>,
    pub step: Step,
}

impl PlanItem {
    /// Its tool removes it for good.
    pub fn system(&self) -> Option<System> {
        match self.entry.clean {
            Clean::System(system) => Some(system),
            _ => None,
        }
    }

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

/// Safety rule 3: only if the user `is_asked`, what needs a look or is Unknown can go.
pub fn plan(
    assessment: &Assessment,
    checks: Checks,
    selection: &HashSet<usize>,
    is_asked: bool,
) -> Plan {
    let findings = &assessment.findings;
    let steps = selection
        .iter()
        .map(|i| (*i, next_step(&findings[*i], checks, is_asked)));
    let mut steps: HashMap<_, _> = steps.collect();
    // For each finding, one inside it that doesn't move on its own.
    let mut stays: Vec<Option<&Path>> = vec![None; findings.len()];
    let mut items = Vec::new();
    for (i, finding) in findings.iter().enumerate().rev() {
        let step = steps.remove(&i).map(|step| match step {
            Step::Ready => alone(stays[i], &checks.catalog.home),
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
    let is_ready = |item: &&mut PlanItem| {
        item.step == Step::Ready && !item.is_app() && item.system().is_none()
    };
    let paths = items
        .iter_mut()
        .filter(is_ready)
        .map(|item| item.path.clone());
    let paths: HashSet<_> = paths.collect();
    for item in items.iter_mut().filter(is_ready) {
        item.bytes = item
            .bytes
            .saturating_sub(shared([&item.path], &paths, checks.stop));
    }
    Plan {
        items,
        may_free_more: shared(&paths, &paths, checks.stop) > 0,
        pins: assessment.pins.clone(),
        shared: assessment
            .shared()
            .filter_map(|(names, bytes)| {
                let names = names
                    .iter()
                    .map(|name| Some(findings[(*name)?].path.clone()));
                Some((names.collect::<Option<_>>()?, bytes))
            })
            .collect(),
    }
}

/// What can't go, for a reason that only the caller knows.
pub(crate) fn refused(finding: &Finding, why: Reason) -> PlanItem {
    plan_item(finding, Step::Refused(why))
}

/// Whether this is still the same thing. What is only judged by its place can be made again by its
/// app. The number of a drive can be another one after a restart.
pub(crate) fn is_same(finding: &Finding, id: FileId) -> bool {
    let is_one = is_by_itself(finding) || finding.source == Source::Copy;
    !is_one || finding.id.1 == id.1
}

/// What is judged by itself and not by its place.
pub(crate) fn is_by_itself(finding: &Finding) -> bool {
    let source = finding.source;
    matches!(source, Source::Unknown | Source::Download | Source::AppFile)
}

/// The look at the folders saw it already. What it doesn't tell of is small.
pub(crate) fn in_use(finding: &Finding, open: &OpenFiles, stop: &AtomicBool) -> Option<Reason> {
    match finding.about {
        Some(_) => Reason::in_use(&finding.in_use),
        None => check_unused(&finding.path, open, stop).err(),
    }
}

/// A copy in a folder that goes isn't one to move on its own.
fn leave_out_inside(items: &mut Vec<PlanItem>) {
    let going = items.iter().filter(|item| item.step == Step::Ready);
    let going: HashSet<_> = going.map(|item| item.path.clone()).collect();
    items.retain(|item| {
        let mut around = item.path.ancestors().skip(1);
        item.source != Source::Copy || !around.any(|folder| going.contains(folder))
    });
}

/// Refuses what is ready if `inner` is inside it and doesn't move on its own.
fn alone(inner: Option<&Path>, home: &Path) -> Step {
    inner.map_or(Step::Ready, |inner| {
        let error = format!("{} is inside and would move too.", shown(inner, home));
        Step::Refused(Failure::new(error, "Select both.").into())
    })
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
        same: Vec::new(),
        last_change: is_by_itself(finding).then_some(finding.last_change),
        app: finding.app.clone(),
        source: finding.source,
        parts: finding.parts.clone(),
        elsewhere: finding.elsewhere.clone(),
        step,
    }
}

pub(crate) const NEVER_WHOLE: &str =
    "purgd never cleans all of it, as only you know what you need in there.";
pub(crate) const OUTSIDE: &str = "It's outside your home folder, and purgd can't clean there yet.";
pub(crate) const CANNOT_READ: &str =
    "purgd can't read all of it, so it can't tell whether it is in use.";

fn next_step(finding: &Finding, checks: Checks, is_asked: bool) -> Step {
    let Checks {
        catalog,
        open,
        stop,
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
    } else if finding.goes_for_good() {
        return match Reason::in_use(&finding.in_use) {
            Some(why) => Step::Refused(why),
            None if is_asked => Step::Ready,
            None => Step::Refused(Reason::NeedsLook),
        };
    } else if finding.clean == Some(Clean::NeverWhole) {
        let next = "Remove what you don't need yourself.";
        return Step::Refused(Failure::new(NEVER_WHOLE, next).into());
    } else if !finding.path.starts_with(&catalog.home) {
        OUTSIDE
    } else if finding.size_incomplete {
        CANNOT_READ
    } else if let Some(reason) = in_use(finding, open, stop) {
        return Step::Refused(reason);
    } else if finding.verdict == Verdict::Review
        && !is_asked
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
