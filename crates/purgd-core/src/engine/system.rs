//! Deletes what belongs to the system for good, with its own tools.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::{Engine, Failure, Found, Reason, Result};
use crate::apps::{Tool, flatpak};
use crate::catalog::{Catalog, System};
use crate::clean::PlanItem;
use crate::leftovers::{SNAPD, places_of};
use crate::platform::space_of;
use crate::run::{Agent, as_root};
use crate::snapd::{self, Refused};
use crate::store::{Action, Status, Store, What};
use crate::unknown::Show;

#[derive(Default)]
pub struct Cleaned {
    /// Fewer than there are items if the others weren't tried.
    pub actions: Vec<Action>,
    /// Why they weren't: mostly as nobody entered the password.
    pub refusal: Option<Failure>,
}

impl Engine {
    /// How people call what deletes this.
    pub fn tool_for(&self, item: &PlanItem) -> &'static str {
        item.system().map_or("", |system| system.tool(&self.root))
    }

    /// One of [`Plan::of_system`](crate::clean::Plan::of_system). `on_start` is called once it must
    /// not be stopped any more.
    pub fn clean_system(&self, items: &[&PlanItem], on_start: &dyn Fn()) -> Cleaned {
        let mut cleaned = Cleaned::default();
        let Some(system) = items.first().and_then(|item| item.system()) else {
            return cleaned;
        };
        // One for all of them, as polkit then asks only once.
        let is_snap = system == System::Snap;
        let _agent = is_snap.then(|| Agent::for_service(&self.root.join("usr/bin")));
        let at_once = if is_snap { 1 } else { items.len() };
        for items in items.chunks(at_once) {
            match self.delete_with(system, items, on_start) {
                Ok(actions) => cleaned.actions.extend(actions),
                Err(why) => {
                    cleaned.refusal = Some(why);
                    break;
                }
            }
        }
        cleaned
    }

    /// Fails if nothing was tried, and the others needn't be tried either.
    fn delete_with(
        &self,
        system: System,
        items: &[&PlanItem],
        on_start: &dyn Fn(),
    ) -> Result<Vec<Action>> {
        let store = self.store()?;
        // Without a log, nothing is deleted.
        let rows: Vec<_> = items
            .iter()
            .map(|item| {
                let mut action = Action::new(What::Delete, &item.path, 0, Status::Started);
                action.item = Some(item.entry.name.clone());
                Ok((store.log(None, &action)?, action))
            })
            .collect::<Result<_>>()?;
        let checked = self.check_again(items);
        let parts = checked.iter().flatten().flatten().cloned();
        let parts: Vec<_> = parts.collect();
        let before: Vec<_> = items.iter().map(|item| space_of(places_of(item))).collect();
        let is_stopped = self.stop.load(Ordering::Relaxed);
        let result = match checked.iter().any(Result::is_ok) {
            _ if is_stopped => Err(Refused {
                why: Failure::new("It was stopped.", ""),
                is_final: true,
            }),
            true => self.run(system, items[0], &parts, on_start),
            false => Ok(()),
        };
        let refusal = match &result {
            Err(refused) if refused.is_final => Some(refused.why.clone()),
            _ => None,
        };
        let mut actions = Vec::new();
        let items = items.iter().zip(checked).zip(before);
        for (((item, checked), before), (row, mut action)) in items.zip(rows) {
            let went = before.saturating_sub(space_of(places_of(item)));
            let is_gone = match system {
                System::Kernel | System::Snap => !item.path.exists(),
                _ => went > 0 && result.is_ok(),
            };
            action.result = match (checked, &result) {
                (Err(why), _) => Status::Failed(why),
                _ if is_gone => Status::Done,
                (_, Err(refused)) => Status::Failed(refused.why.clone()),
                (_, Ok(())) => {
                    let tool = system.tool(&self.root);
                    Status::Failed(Failure::new(format!("{tool} deleted nothing."), ""))
                }
            };
            action.bytes = went;
            self.log_end(&store, row, &mut action);
            actions.push(action);
        }
        refusal.map_or(Ok(actions), Err)
    }

    fn log_end(&self, store: &Store, row: i64, action: &mut Action) {
        let logged = store.log(Some(row), action);
        action.unlogged = logged.err().map(|error| error.to_string());
    }

    /// For each, what the tool is told, if it is still what was shown.
    fn check_again(&self, items: &[&PlanItem]) -> Vec<Result<Vec<String>>> {
        let catalog = self.catalog.reloaded();
        let paths: BTreeSet<_> = items.iter().map(|item| item.path.clone()).collect();
        let now = self.look_at(paths.clone(), None, Show::Itself(&paths), &|_| {});
        let checked = items.iter().map(|item| match &now {
            Ok(now) => still_goes(item, now, &catalog),
            Err(why) => Err(why.clone()),
        });
        checked.collect()
    }

    /// Asks for the password if that is needed.
    fn run(
        &self,
        system: System,
        item: &PlanItem,
        parts: &[String],
        on_start: &dyn Fn(),
    ) -> Result<(), Refused> {
        let root: &Path = &self.root;
        let (ended, command) = match (system, parts) {
            (System::Snap, [name, revision]) => {
                // snapd goes on whether purgd waits for it or not.
                on_start();
                return snapd::remove(&root.join(SNAPD), name, revision);
            }
            (System::Flatpak, _) => {
                let tool = match item.path.starts_with(&self.home.path) {
                    true => Tool::FlatpakUser,
                    false => Tool::Flatpak,
                };
                let ended = flatpak::remove(parts, tool, false, root, on_start);
                (ended, "flatpak uninstall --unused".to_owned())
            }
            _ => {
                let (program, words) = (system.program(root), system.words(parts));
                let ended = as_root(&root.join("usr/bin"), program, &words, on_start);
                let command = match system {
                    // It can have a thousand paths.
                    System::Crashes => String::new(),
                    _ => format!("sudo {program} {}", words.join(" ")),
                };
                (ended, command)
            }
        };
        let ended = ended.map_err(|error| Refused {
            why: error.into(),
            is_final: false,
        })?;
        if ended.code == Some(0) {
            return Ok(());
        }
        let is_final = ended.is_refused();
        let error = format!("{} couldn't delete it.", system.tool(root));
        let mut why = ended.why_not(error, command);
        if why.command.is_empty() {
            why.next = why.next.replace(" See all of it.", "");
        }
        Err(Refused { why, is_final })
    }
}

/// Fails if this isn't what was shown any more, or has to stay now.
fn still_goes(item: &PlanItem, now: &Found, catalog: &Catalog) -> Result<Vec<String>> {
    if let Some(error) = catalog.rules_error() {
        return Err(error.into());
    }
    if places_of(item).iter().any(|path| catalog.user_keeps(path)) {
        return Err(Failure::new("Your own rule says that it has to stay.", ""));
    }
    let changed = || {
        let next = "Scan again to see what it is now.";
        Failure::new("It changed since it was shown.", next)
    };
    let mut findings = now.assessment.findings.iter();
    let is_it = |finding: &&crate::assess::Finding| {
        finding.path == item.path && finding.system() == item.system()
    };
    let finding = findings.find(is_it).ok_or_else(changed)?;
    if let Some(why) = Reason::in_use(&finding.in_use) {
        return Err(why.into());
    }
    if !finding.goes_for_good() {
        return Err(Failure::new(finding.reason.clone().unwrap_or_default(), ""));
    }
    let mut parts = item.parts.clone();
    match item.system() {
        // New ones weren't in the question.
        Some(System::Crashes) => parts.retain(|part| finding.parts.contains(part)),
        _ if finding.parts != parts => return Err(changed()),
        _ => return Ok(parts),
    }
    match parts.is_empty() {
        true => Err(changed()),
        false => Ok(parts),
    }
}
