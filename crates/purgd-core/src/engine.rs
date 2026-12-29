//! One door in: everything that the CLI and the app can do.

mod find;
mod history;
mod report;
mod scan;
mod trash;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub use self::find::find;
pub use self::history::{History, Run};
pub use self::report::{Details, Group, Inside, Item, Report, Rule, Sum};
pub use self::scan::Progress;
pub use self::trash::Trashed;
use crate::assess::Assessment;
use crate::catalog::{Catalog, RulesError};
use crate::clean::{self, Plan, PlanItem, Step};
use crate::downloads::copies;
pub use crate::failure::{Failure, Reason, quote};
use crate::hidden::Hidden;
use crate::platform::{Distro, Home, Mount, MountKind, OpenFiles, Space, mount_holding, space};
use crate::store::{Action, Status, Store, StoreError, What};
use crate::trash::Trash;
use crate::walker::{Scan, now};

pub struct Engine {
    pub home: Home,
    /// Where the system is: `/`, except in tests.
    pub root: PathBuf,
    /// Asks the system, except in tests.
    pub space: fn(&Path) -> Option<Space>,
    /// In seconds since 1970. Tests can't make a file that arrived long ago.
    pub now: fn() -> i64,
    mounts: Vec<Mount>,
    catalog: Catalog,
    /// Set this to stop early. What was started is finished first.
    pub stop: AtomicBool,
}

/// A scan with what it found. Items are indexes in [`Report::items`].
pub struct Found<'a> {
    engine: &'a Engine,
    scan: Scan,
    assessment: Assessment<'a>,
    open: OpenFiles,
    hidden: Hidden,
    not_compared: BTreeSet<String>,
    downloads_in_use: BTreeMap<PathBuf, BTreeSet<String>>,
    seconds: f64,
}

type Result<T, E = Failure> = std::result::Result<T, E>;

impl Engine {
    /// `mounts` are all mounts. The home is always scanned, also without any.
    pub fn new(home: Home, mounts: Vec<Mount>) -> Result<Self> {
        let mut catalog = Catalog::new(&home, Distro::current()?.family);
        catalog.load_rules(&home.config().join("purgd/rules.toml"));
        let stop = AtomicBool::new(false);
        Ok(Self {
            home,
            root: "/".into(),
            space,
            now,
            mounts,
            catalog,
            stop,
        })
    }

    pub fn rules_error(&self) -> Option<&RulesError> {
        self.catalog.rules_error()
    }

    pub fn has_rules(&self) -> bool {
        !self.catalog.rules().is_empty()
    }

    fn store(&self) -> Result<Store, StoreError> {
        Store::open(&self.home.data().join("purgd/purgd.db"))
    }

    /// The Trash also has to work on a full disk, as deleting makes room. Then this can be one that
    /// is only in memory, and the second value is `false`.
    fn store_or_memory(&self) -> Result<(Store, bool), StoreError> {
        match self.store() {
            Err(StoreError::Full) => Ok((Store::in_memory()?, false)),
            store => Ok((store?, true)),
        }
    }

    fn roots(&self) -> Vec<&Mount> {
        let roots = self.mounts.iter();
        let mut roots: Vec<_> = roots
            .filter(|m| m.kind == MountKind::Root && m.duplicate_of.is_none())
            .collect();
        // Mounts can be stacked on one mount point.
        roots.sort_by_key(|mount| &mount.mount_point);
        roots.dedup_by_key(|mount| &mount.mount_point);
        roots
    }

    /// The type of the filesystem that the home is on, and how much of all scanned ones is used.
    pub fn used(&self) -> (&str, u64) {
        let home = mount_holding(&self.mounts, &self.home.path);
        let mut disks: HashMap<_, &Path> = HashMap::new();
        for mount in self.roots().into_iter().chain(home) {
            disks
                .entry(mount.counted_as())
                .or_insert(&mount.mount_point);
        }
        let used = disks
            .values()
            .filter_map(|path| Some((self.space)(path)?.used));
        (home.map_or("", |mount| &mount.fs_type), used.sum())
    }

    /// Moves what is ready in the plan to the Trash.
    pub fn clean(&self, plan: &Plan, on_item: &mut dyn FnMut(&Action)) -> Result<Vec<Action>> {
        let (store, trash) = (self.store()?, Trash::new(&self.home, &self.mounts));
        let mut all = Vec::new();
        let mut each = |item: &PlanItem, result: &Result<Action, Failure>| {
            all.push(done(What::Clean, &item.path, item.bytes, result));
            on_item(&all[all.len() - 1]);
        };
        clean::apply(plan, &self.catalog, &trash, &store, &self.stop, &mut each);
        Ok(all)
    }
}

impl Found<'_> {
    /// Compares every byte of a possible copy, which can take minutes. An error says why it is none.
    /// `progress` gets how many bytes are done.
    pub fn compare(&self, item: &Item, progress: &dyn Fn(u64)) -> Result<()> {
        let Some(other) = &item.finding.may_be_copy_of else {
            return Ok(());
        };
        let Engine { catalog, stop, .. } = self.engine;
        copies::compare(&item.finding.path, other, catalog, stop, progress).map(|_| ())
    }

    /// Remembers that the user looked at an item and wants it in the next plan.
    pub fn review(&self, item: &Item) -> Result<()> {
        Ok(self.engine.store()?.add_reviewed(item.finding)?)
    }

    /// What cleaning these would do. Leaves out what a program uses right now.
    pub fn plan(&self, items: &HashSet<usize>, confirmed: &HashSet<usize>) -> Plan {
        let findings = &self.assessment.findings;
        let is_free = |item: &usize| clean::check_unused(&findings[*item].path, &self.open);
        let used = items
            .iter()
            .filter_map(|item| Some((*item, is_free(item).err()?)));
        let used: HashMap<_, _> = used.collect();
        let free = items.iter().copied();
        let free = free.filter(|item| !used.contains_key(item));
        let catalog = &self.engine.catalog;
        let mut plan = clean::plan(&self.assessment, catalog, &free.collect(), confirmed);
        let mut used: Vec<_> = used.into_iter().collect();
        used.sort_by_key(|(item, _)| findings[*item].place());
        for (item, reason) in used {
            let (finding, step) = (&findings[item], Step::Refused(reason));
            plan.items.push(clean::plan_item(finding, step));
        }
        plan
    }

    /// The space that is free again if only these move.
    pub fn bytes(&self, items: &HashSet<usize>) -> u64 {
        self.assessment.freed(items.iter().copied())
    }
}

fn done(what: What, path: &Path, bytes: u64, result: &Result<Action, Failure>) -> Action {
    let refused = |why| Action::new(what, path, bytes, Status::Failed(why));
    result.clone().unwrap_or_else(refused)
}
