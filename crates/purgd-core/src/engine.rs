//! One door in: everything that the CLI and the app can do.

mod choice;
mod find;
mod history;
mod parts;
mod report;
mod scan;
mod trash;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use self::choice::Choice;
pub use self::find::find;
pub use self::history::{History, Run};
pub use self::parts::Part;
pub use self::report::{Details, Group, Inside, Item, Report, Rule, Sum};
pub use self::scan::Progress;
pub use self::trash::Trashed;
use crate::assess::Assessment;
use crate::catalog::{Catalog, RulesError};
use crate::clean::{self, Plan};
use crate::downloads::InUse;
use crate::downloads::copies;
pub use crate::failure::{Failure, Reason, quote};
use crate::hidden::Hidden;
use crate::platform::{Family, Home, Mount, MountKind, OpenFiles, Space, mount_holding, space};
use crate::store::{Action, Store, StoreError};
use crate::trash::Trash;
use crate::walker::{Scan, now};

/// The home, the drives and the rules that all work is done with. Does the work of every command.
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
    /// Set this to stop early, from anywhere. What was started is finished first.
    pub stop: Arc<AtomicBool>,
}

/// A scan with what it found. Items are indexes in [`Report::items`].
pub struct Found<'a> {
    engine: &'a Engine,
    /// The folder that this is about. Empty for everything.
    pub folder: PathBuf,
    /// When the scan was that found these places. They were all looked at again.
    pub saved: Option<i64>,
    scan: Scan,
    bytes: u64,
    assessment: Assessment<'a>,
    open: OpenFiles,
    hidden: Hidden,
    not_compared: BTreeSet<String>,
    downloads_in_use: BTreeMap<PathBuf, InUse>,
    seconds: f64,
}

type Result<T, E = Failure> = std::result::Result<T, E>;

impl Engine {
    /// `mounts` are all mounts. The home is always scanned, also without any.
    pub fn new(home: Home, mounts: Vec<Mount>) -> Result<Self> {
        let mut catalog = Catalog::new(&home, Family::current()?);
        catalog.load_rules(&home.config().join("purgd/rules.toml"));
        let stop = Arc::default();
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
        let (catalog, stop) = (&self.catalog, &self.stop);
        Ok(clean::apply(plan, catalog, &trash, &store, stop, on_item))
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
        let catalog = &self.engine.catalog;
        clean::plan(&self.assessment, catalog, &self.open, items, confirmed)
    }

    /// The same, and only some `parts` of other items, each with the number of its item.
    pub fn plan_with_parts(
        &self,
        items: &HashSet<usize>,
        confirmed: &HashSet<usize>,
        parts: &[(usize, &Part)],
    ) -> Plan {
        let mut plan = self.plan(items, confirmed);
        // Of an item that goes whole, a part can't go again.
        let parts = parts.iter().filter(|(item, _)| !items.contains(item));
        for (item, part) in parts {
            let is_confirmed = confirmed.contains(item);
            plan.add(
                &part.finding,
                &self.engine.catalog,
                &self.open,
                is_confirmed,
                part.seen,
            );
        }
        plan
    }

    /// The space that is free again if only these move, each with its bytes in the plan.
    pub fn bytes(&self, ready: &[(usize, u64)]) -> u64 {
        let all = self.assessment.freed(ready.iter().map(|(item, _)| *item));
        // Files can share space with others without having the same number.
        let findings = &self.assessment.findings;
        let less = ready.iter();
        let less = less.map(|(item, bytes)| findings[*item].freed.saturating_sub(*bytes));
        all.saturating_sub(less.sum())
    }
}
