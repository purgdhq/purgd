//! What a clean would do. What was ticked is looked at again first, and only what it is now counts.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::{Failure, Found, Group, Item, Reason, Result};
use crate::assess::{Finding, SameFiles, Source};
use crate::clean::{self, Checks, Plan, PlanItem, Watch};
use crate::platform::id_of;
use crate::trash::TrashError;
use crate::unknown::Show;

impl<'a> Found<'a> {
    /// What cleaning these would do. Leaves out what a program uses right now.
    /// Only if the user `is_asked` it can take more than what is Safe and the apps they named.
    pub fn plan(&self, items: &HashSet<usize>, is_asked: bool) -> Result<Plan> {
        self.plan_with_parts(items, &[], is_asked)
    }

    /// The same, and `parts` that the user ticked by hand. What goes whole takes all its parts
    /// along. After a stop the plan is worth nothing.
    pub fn plan_with_parts(
        &self,
        items: &HashSet<usize>,
        parts: &[&Finding],
        is_asked: bool,
    ) -> Result<Plan> {
        let findings = &self.assessment.findings;
        let paths = items.iter().map(|i| &findings[*i].path);
        let paths = paths.chain(parts.iter().map(|part| &part.path));
        let now = self.again(paths.cloned().collect())?;
        let (mut going, mut stay) = (HashSet::new(), Vec::new());
        for finding in items.iter().map(|i| &findings[*i]) {
            match now.still(&self.item(finding)) {
                Ok(i) => drop(going.insert(i)),
                Err(why) => stay.push(clean::refused(finding, why)),
            }
        }
        Ok(now.judge(&going, parts, is_asked, stay, &self.assessment.same))
    }

    /// The same without looking again, if this look is a new one.
    pub fn check(&self, items: &HashSet<usize>, is_asked: bool) -> Result<Plan> {
        match self.is_restored() {
            true => self.plan(items, is_asked),
            false => Ok(self.judge(items, &[], is_asked, Vec::new(), &[])),
        }
    }

    /// This item as it is now, with its number there. Fails with a reason if it isn't the same.
    pub fn look_again(&self, item: &Item) -> Result<(Found<'a>, usize)> {
        let now = self.again([item.finding.path.clone()].into())?;
        let at = now.still(item)?;
        Ok((now, at))
    }

    /// A new look at only these paths.
    pub(super) fn again(&self, paths: BTreeSet<PathBuf>) -> Result<Found<'a>> {
        if self.apps.is_empty() {
            let show = Show::Itself(&paths);
            let (paths, known) = (paths.clone(), Some(&self.assessment));
            return self.engine.look_at(paths, known, show, &|_| {});
        }
        let apps = self.apps.iter();
        let apps = apps.map(|leaver| (leaver.app.clone(), leaver.folders.clone()));
        self.engine.found_of(apps.collect())
    }

    /// The number of what was `shown` in this newer look, if it is still the same thing and no
    /// worse. Then the plan can judge it.
    pub(super) fn still(&self, shown: &Item) -> Result<usize, Reason> {
        let path = &shown.finding.path;
        let changed = || {
            let next = "Scan again to see what it is now.";
            Err(Failure::new("It changed since the scan.", next).into())
        };
        let findings = self.assessment.findings.iter().enumerate();
        let here = findings.filter(|(_, finding)| finding.path == *path);
        // The row that stands for all of an app has the same path as the app.
        let Some((i, finding)) = here.max_by_key(|(_, finding)| finding.clean.is_some()) else {
            let meta = fs::symlink_metadata(path).map_err(|_| Failure::from(TrashError::Gone))?;
            let programs = self.open.in_use.get(&id_of(&meta));
            return match Reason::in_use(programs.into_iter().flatten()) {
                Some(why) => Err(why),
                None => changed(),
            };
        };
        if let Some(why) = Reason::in_use(&finding.in_use).filter(|_| shown.group != Group::App) {
            return Err(why);
        }
        let is_same = clean::is_same(shown.finding, finding.id)
            && (!clean::is_by_itself(finding) || finding.last_change == shown.finding.last_change);
        match (shown.group, self.item(finding).group) {
            _ if !is_same => changed(),
            (Group::Safe, Group::Review) => Err(Reason::NeedsLook),
            (Group::Safe | Group::Review, Group::Unknown) => changed(),
            _ => match self.lock_of_disk(path, false) {
                Some(lock) => Err(Failure::new(lock.why, "").into()),
                None => Ok(i),
            },
        }
    }

    /// Judges what this look found. What has to `stay` is in the plan too. Of files that were the
    /// `same` before, one still stays.
    fn judge(
        &self,
        items: &HashSet<usize>,
        parts: &[&Finding],
        is_asked: bool,
        stay: Vec<PlanItem>,
        same: &[SameFiles],
    ) -> Plan {
        let stop = &self.engine.stop;
        let checks = Checks {
            catalog: &self.engine.catalog,
            open: &self.open,
            watch: Watch {
                stop,
                ..Watch::default()
            },
        };
        let mut plan = clean::plan(&self.assessment, checks, items, is_asked);
        plan.items.extend(stay);
        let mut parts = parts.to_vec();
        // Outer ones before those inside them.
        parts.sort_by_key(|part| &part.path);
        for part in parts {
            let going: HashSet<&Path> = plan.ready().map(|item| &*item.path).collect();
            if part.path.ancestors().any(|path| going.contains(path)) {
                continue;
            }
            let findings = self.assessment.findings.iter();
            let mut inside = findings.filter(|finding| {
                // This look has a row for the part too.
                let is_part = finding.source == Source::Unknown && finding.path == part.path;
                !is_part && finding.source != Source::Copy && finding.path.starts_with(&part.path)
            });
            let inner = inside.find(|finding| !going.contains(&*finding.path));
            let inner = inner.map(|finding| finding.path.clone());
            plan.add(part, checks, is_asked, inner.as_deref());
        }
        for same in [same, &self.assessment.same] {
            plan.keep_one_of(same, &self.engine.home.path);
        }
        plan.put_apps_first();
        plan
    }
}
