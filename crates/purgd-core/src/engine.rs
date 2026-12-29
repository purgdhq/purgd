//! One door in: everything that the CLI and the app can do.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::Serialize;

use crate::assess::{About, Assessment, Finding, Source, assess};
use crate::catalog::{BUILT_IN, Catalog, Entry, RulesError, Size, Verdict};
use crate::clean::{self, Plan, PlanItem, Step};
use crate::downloads::{self, Search, copies};
use crate::dpkg;
use crate::failure::joined;
pub use crate::failure::{Failure, Reason, quote};
use crate::hidden::{self, Hidden};
use crate::leftovers::{self, Places};
use crate::platform::{
    Distro, Home, Mount, MountKind, OpenFiles, Space, id_of, mount_holding, space,
};
use crate::store::{Action, Status, Store, StoreError, What};
use crate::trash::{Trash, TrashItem};
use crate::walker::{Scan, Walk, now, user_homes};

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

#[derive(Clone, Copy, Debug)]
pub enum Progress {
    /// How many programs were checked.
    Programs(usize),
    Scanning {
        bytes: u64,
        files: u64,
    },
    /// With what was scanned.
    Explaining {
        bytes: u64,
        seconds: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Safe,
    Review,
    Kept,
    /// Outside the home, where purgd can't clean.
    System,
}

#[derive(Serialize)]
pub struct Item<'f> {
    pub id: String,
    pub group: Group,
    /// The user looked at it, and it is still the same.
    pub reviewed: bool,
    #[serde(flatten)]
    pub finding: &'f Finding<'f>,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Sum {
    pub bytes: u64,
    pub items: usize,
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

#[derive(Serialize)]
pub struct Report<'f> {
    pub scanned_bytes: u64,
    pub seconds: f64,
    pub safe: Sum,
    pub review: Sum,
    pub trash_bytes: u64,
    /// Everything else in the home.
    pub kept_bytes: u64,
    pub unchecked: &'f BTreeSet<String>,
    pub unreadable: usize,
    pub hidden: &'f Hidden,
    /// Downloads that may have a copy, but purgd couldn't look.
    pub not_compared: &'f BTreeSet<String>,
    #[serde(skip)]
    downloads_in_use: &'f BTreeMap<PathBuf, BTreeSet<String>>,
    pub items: Vec<Item<'f>>,
}

#[derive(Serialize)]
pub struct Details<'f> {
    #[serde(flatten)]
    pub item: &'f Item<'f>,
    /// Why it can't be cleaned right now.
    pub in_use: Option<String>,
    pub shared_with: Vec<String>,
    /// Every byte was compared.
    pub exact_copy_of: Option<String>,
    /// What is directly inside, largest first. Not for what has to stay.
    pub inside: Vec<Inside>,
}

#[derive(Debug, Serialize)]
pub struct Inside {
    pub name: String,
    pub bytes: u64,
    pub changed: i64,
}

#[derive(Debug, Serialize)]
pub struct Trashed {
    pub id: String,
    /// What it was, if purgd moved it.
    pub name: Option<String>,
    /// Where it was, or else its name in the Trash.
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    pub bytes: u64,
    pub moved: Option<i64>,
    #[serde(skip)]
    item: TrashItem,
}

impl Trashed {
    /// In a list from another time.
    pub fn is_same(&self, other: &Self) -> bool {
        (&self.item.name, self.item.id) == (&other.item.name, other.item.id)
    }
}

#[derive(Serialize)]
pub struct History {
    /// Local time, like `when` below.
    pub now: String,
    /// Only what left the Trash.
    pub freed_bytes: u64,
    /// The last six, like `2026-12`.
    pub months: Vec<(String, u64)>,
    /// Newest first.
    pub runs: Vec<Run>,
}

#[derive(Serialize)]
pub struct Run {
    /// Local time, like `2026-12-31T23:59:59`.
    pub when: String,
    pub what: What,
    pub bytes: u64,
    /// Largest first.
    pub items: Vec<String>,
    /// Why it was not done, or not known.
    #[serde(serialize_with = "joined")]
    pub error: Option<Failure>,
    /// Whether the log says how it ended.
    pub is_known: bool,
    #[serde(skip)]
    run: i64,
    /// Of each item.
    #[serde(skip)]
    sizes: Vec<u64>,
}

#[derive(Serialize)]
pub struct Rule {
    /// `protect`, `clean`, `ask` or `keep`.
    pub what: &'static str,
    pub path: String,
    pub older_than_days: Option<u32>,
    pub larger_than: Option<Size>,
    #[serde(flatten)]
    pub sum: Sum,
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

    /// Why purgd doesn't scan just this path.
    pub fn not_scanned(&self, path: &Path) -> Failure {
        let shown = path.display();
        let kind = match mount_holding(&self.mounts, path).map(|mount| mount.kind) {
            Some(MountKind::External) => "a separate drive",
            Some(MountKind::Network) => "a network drive",
            _ => {
                return Failure::with_command(
                    "purgd always scans everything, not one folder.",
                    "See what is known about it.",
                    format!("purgd explain {}", quote(&path.to_string_lossy())),
                );
            }
        };
        Failure::new(
            format!("{shown} is on {kind} that purgd doesn't scan."),
            "It only scans the drives that your system and your home folder are on.",
        )
    }

    /// If this was stopped early, sizes are too low.
    pub fn scan(&self, progress: &(dyn Fn(Progress) + Sync)) -> Result<Found<'_>> {
        let home = mount_holding(&self.mounts, &self.home.path);
        if home.is_some_and(|mount| mount.kind == MountKind::Network) {
            return Err(self.not_scanned(&self.home.path));
        }
        let mut roots: Vec<_> = self.roots().iter().map(|m| m.mount_point.clone()).collect();
        if home.is_none_or(|mount| mount.kind != MountKind::Root) {
            roots.push(self.home.path.clone());
        }
        let open = OpenFiles::current()?;
        progress(Progress::Programs(open.read + open.incomplete));
        let start = Instant::now();
        let mut homes = user_homes(&self.mounts);
        homes.push(self.home.clone());
        let scan = Walk {
            roots: &roots,
            mounts: &self.mounts,
            homes: &homes,
            stop: &self.stop,
            progress: &|totals| {
                let (bytes, files) = (totals.disk, totals.files);
                progress(Progress::Scanning { bytes, files });
            },
        }
        .run();
        let hidden = hidden::explain(&scan, &open, &self.mounts, &self.root, self.space);
        let seconds = start.elapsed().as_secs_f64();
        progress(Progress::Explaining {
            bytes: scanned_bytes(&scan),
            seconds,
        });

        let mut assessment = assess(&scan, &self.catalog, &open);
        // In tests, never the real ones.
        homes.retain(|home| home.path.starts_with(&self.root));
        let places = Places {
            root: &self.root,
            home: &self.home,
            homes: &homes,
            mounts: &self.mounts,
        };
        let dpkg = dpkg::Status::read(&self.root);
        let snaps = leftovers::old_snaps(&places, &scan, &self.catalog, &open);
        let runtimes = leftovers::unused_runtimes(&places, &scan, &self.catalog);
        let kernels = leftovers::old_kernels(&places, &scan, &self.catalog, &dpkg);
        let all = [snaps, runtimes, kernels].into_iter().flatten();
        assessment.findings.extend(all);
        let search = Search {
            places: &places,
            scan: &scan,
            catalog: &self.catalog,
            open: &open,
            dpkg: &dpkg,
            now: (self.now)(),
            stop: &self.stop,
        };
        let left_out = downloads::add(&search, &mut assessment.findings);
        let not_compared = left_out
            .not_compared
            .iter()
            .map(|path| path.to_string_lossy().into_owned());
        let not_compared = not_compared.collect();
        Ok(Found {
            engine: self,
            scan,
            assessment,
            open,
            hidden,
            not_compared,
            downloads_in_use: left_out.in_use,
            seconds,
        })
    }

    fn item<'f>(&self, finding: &'f Finding, store: Option<&Store>) -> Item<'f> {
        let (entry, path) = (&finding.entry, &finding.path);
        let same_name = |other: &&Entry| other.name == entry.name;
        // Alone, the name of these could mean another place next time.
        let is_vague = finding.source != Source::BuiltIn
            || !entry.path.is_exact()
            || BUILT_IN.entry.iter().filter(same_name).count() > 1;
        let inside = path.strip_prefix(&self.home.path).ok();
        Item {
            id: match slug(&entry.name) {
                name if is_vague => format!("{name}:{}", inside.unwrap_or(path).display()),
                name => name,
            },
            group: match finding.verdict {
                Verdict::Keep | Verdict::Protected => Group::Kept,
                _ if inside.is_none() || entry.tool_command.is_some() => Group::System,
                Verdict::Review => Group::Review,
                Verdict::Safe | Verdict::SafeIf => Group::Safe,
            },
            reviewed: store.is_some_and(|store| store.is_reviewed(finding).unwrap_or(false)),
            finding,
        }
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

    /// What is in the Trash, newest day first, and the largest of each day first.
    pub fn trash(&self) -> Result<Vec<Trashed>> {
        let (store, _) = self.store_or_memory()?;
        let mut cleaned = HashMap::new();
        for action in store.actions()? {
            // If it is in the Trash, one that only started was moved too.
            if action.what == What::Clean && !matches!(action.result, Status::Failed(_)) {
                let key = (Some(action.path), Some(store.local_time(action.time)?));
                cleaned.insert(key, action.item);
            }
        }
        let list = Trash::new(&self.home, &self.mounts)
            .list()?
            .into_iter()
            .map(|item| {
                let key = (item.original.clone(), item.deleted.clone());
                // Before purgd logged what it was.
                let name = cleaned
                    .remove(&key)
                    .map(|name| name.unwrap_or("Moved by purgd".into()));
                Trashed {
                    id: slug(name.as_deref().unwrap_or(&item.name.to_string_lossy())),
                    name,
                    path: item.original.clone().unwrap_or_else(|| (&item.name).into()),
                    bytes: item.bytes,
                    moved: item.deleted.as_ref().and_then(|time| store.unix_time(time)),
                    item,
                }
            });
        let mut list: Vec<_> = list.collect();
        // The newest gets the plain name, so that means the last one cleaned.
        // The path decides between equal ones.
        list.sort_by_cached_key(|item| (Reverse(item.moved), item.path.clone()));
        let mut ids = HashSet::new();
        for item in &mut list {
            let (name, mut number) = (item.id.clone(), 1);
            while !ids.insert(item.id.clone()) {
                number += 1;
                item.id = format!("{name}-{number}");
            }
        }
        let now = now();
        let day = |time| (time - now) / (24 * 60 * 60);
        // Equal ones keep the order from above.
        list.sort_by_key(|item| Reverse((item.moved.map(day), item.bytes)));
        Ok(list)
    }

    /// Moves these back to where they were.
    pub fn restore(
        &self,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        self.each(What::Restore, items, on_item)
    }

    /// Deletes these for good. The caller must have shown exactly these to the user, who said yes.
    pub fn delete(
        &self,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        self.each(What::Delete, items, on_item)
    }

    fn each(
        &self,
        what: What,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        let (mut store, mut is_real) = match what {
            What::Delete => self.store_or_memory()?,
            _ => (self.store()?, true),
        };
        let trash = Trash::new(&self.home, &self.mounts);
        let mut all = Vec::new();
        for item in items {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let result = match what {
                What::Delete => trash.delete(&store, &item.item),
                _ => trash.restore(&store, &item.item),
            };
            let result = result.map_err(Failure::from);
            all.push(done(what, &item.path, item.bytes, &result));
            on_item(&all[all.len() - 1]);
            if is_real {
                continue;
            }
            // There may be room for the log now.
            let real = self.store();
            match real.and_then(|real| real.log_all(&store).map(|()| real)) {
                Ok(real) => {
                    (store, is_real) = (real, true);
                    all.iter_mut().for_each(|action| action.unlogged = None);
                }
                Err(error) => {
                    let last = all.last_mut();
                    last.into_iter()
                        .for_each(|last| last.unlogged = Some(error.to_string()));
                }
            }
        }
        Ok(all)
    }

    pub fn history(&self) -> Result<History> {
        let store = self.store()?;
        let (mut names, mut months) = (HashMap::new(), HashMap::<String, u64>::new());
        let mut runs: Vec<Run> = Vec::new();
        for action in store.actions()? {
            let when = store.local_time(action.time)?;
            if action.what == What::Delete {
                *months.entry(when[..7].to_owned()).or_default() += action.bytes;
            }
            if let Some(name) = action.item {
                names.insert(action.path.clone(), name);
            }
            let name = names.get(&action.path).cloned();
            let name = name.unwrap_or_else(|| action.path.display().to_string());
            let is_known = action.result != Status::Started;
            let error = match action.result {
                Status::Done => None,
                Status::Started => Some(Failure::new("the log doesn't say how it ended", "")),
                Status::Failed(why) => Some(why),
            };
            match runs.last_mut() {
                Some(last)
                    if last.run == action.run
                        && last.what == action.what
                        && last.error.is_none()
                        && error.is_none() =>
                {
                    last.bytes += action.bytes;
                    let at = last.sizes.partition_point(|size| *size >= action.bytes);
                    last.sizes.insert(at, action.bytes);
                    last.items.insert(at, name);
                }
                _ => runs.push(Run {
                    when,
                    what: action.what,
                    bytes: action.bytes,
                    items: vec![name],
                    error,
                    is_known,
                    run: action.run,
                    sizes: vec![action.bytes],
                }),
            }
        }
        runs.reverse();
        let today = store.local_time(now())?;
        let number = |text: &str| text.parse::<u32>().unwrap_or(0);
        let this = number(&today[..4]) * 12 + number(&today[5..7]) - 1;
        let last_six = (this - 5..=this).map(|month| {
            let month = format!("{}-{:02}", month / 12, month % 12 + 1);
            let bytes = months.get(&month).copied().unwrap_or(0);
            (month, bytes)
        });
        Ok(History {
            freed_bytes: months.values().sum(),
            months: last_six.collect(),
            now: today,
            runs,
        })
    }
}

fn scanned_bytes(scan: &Scan) -> u64 {
    let tops = scan.folders.iter();
    let tops = tops.filter(|folder| folder.parent.is_none());
    tops.map(|folder| folder.totals.disk).sum()
}

impl Found<'_> {
    pub fn report(&self) -> Report<'_> {
        let store = self.engine.store().ok();
        let findings = self.assessment.findings.iter();
        let items = findings.map(|finding| self.engine.item(finding, store.as_ref()));
        let items: Vec<_> = items.collect();
        let sum = |group| {
            let places = items.iter().enumerate();
            let places = places.filter(|(_, item)| item.group == group && item.finding.freed > 0);
            self.sum(places.map(|(i, _)| i).collect())
        };
        let (safe, review) = (sum(Group::Safe), sum(Group::Review));
        let size = |path: &Path| {
            let id = id_of(&fs::metadata(path).ok()?);
            let mut folders = self.scan.folders.iter();
            Some(folders.find(|folder| folder.id == id)?.totals.disk)
        };
        let home = size(&self.engine.home.path).unwrap_or(0);
        let trash = size(&self.engine.home.data().join("Trash")).unwrap_or(0);
        Report {
            scanned_bytes: scanned_bytes(&self.scan),
            seconds: self.seconds,
            safe,
            review,
            trash_bytes: trash,
            kept_bytes: home.saturating_sub(safe.bytes + review.bytes + trash),
            unchecked: &self.open.unchecked,
            unreadable: self.scan.unreadable.len() + self.scan.unreadable_sensitive,
            hidden: &self.hidden,
            not_compared: &self.not_compared,
            downloads_in_use: &self.downloads_in_use,
            items,
        }
    }

    fn sum(&self, places: Vec<usize>) -> Sum {
        Sum {
            items: places.len(),
            bytes: self.assessment.freed(places),
        }
    }

    /// How many items were found that don't simply have to stay.
    pub fn explained(&self) -> usize {
        let findings = self.assessment.findings.iter();
        let findings = findings.filter(|finding| {
            finding.freed > 0 && !matches!(finding.verdict, Verdict::Keep | Verdict::Protected)
        });
        findings.count()
    }

    /// Keeps the totals, to compare with later.
    pub fn save(&self, report: &Report) -> Result<()> {
        let (_, used) = self.engine.used();
        let (safe, review) = (report.safe.bytes, report.review.bytes);
        let store = self.engine.store()?;
        Ok(store.add_scan(used, safe, review, report.kept_bytes)?)
    }

    /// Fails if it seemed to be a copy and isn't. `progress` is the one of [`compare`](Self::compare).
    pub fn explain<'f>(&'f self, item: &'f Item, progress: &dyn Fn(u64)) -> Result<Details<'f>> {
        self.compare(item, progress)?;
        let (findings, finding) = (&self.assessment.findings, item.finding);
        let place = findings.iter().position(|other| other.path == finding.path);
        let others = place.map_or(Vec::new(), |place| self.assessment.shared_with(place));
        let others = others.into_iter().map(|other| match other {
            Some(other) => findings[other].path.display().to_string(),
            None => "other folders".to_owned(),
        });
        let can_go = matches!(item.group, Group::Safe | Group::Review);
        let copy_of = finding.may_be_copy_of.as_ref();
        Ok(Details {
            item,
            exact_copy_of: copy_of.map(|path| path.display().to_string()),
            in_use: clean::check_unused(&finding.path, &self.open)
                .err()
                .filter(|_| can_go)
                .map(|reason| reason.to_string()),
            shared_with: others.collect(),
            inside: if can_go {
                self.inside(finding)
            } else {
                Vec::new()
            },
        })
    }

    fn inside(&self, finding: &Finding) -> Vec<Inside> {
        let Some(About::Folder(folder)) = finding.about else {
            return Vec::new();
        };
        let folders = self.scan.folders.iter();
        let folders = folders.filter(|inner| inner.parent == Some(folder));
        let folders: HashMap<_, _> = folders.map(|inner| (&*inner.name, inner.totals)).collect();
        let entries = fs::read_dir(&finding.path).into_iter().flatten().flatten();
        let inside = entries.filter_map(|entry| {
            let (meta, name) = (entry.metadata().ok()?, entry.file_name());
            let totals = folders.get(&*name);
            Some(Inside {
                bytes: totals.map_or(meta.blocks() * 512, |totals| totals.disk),
                changed: totals.map_or(meta.mtime(), |totals| totals.newest),
                name: name.to_string_lossy().into_owned(),
            })
        });
        let mut inside: Vec<_> = inside.collect();
        inside.sort_by_cached_key(|inner| (Reverse(inner.bytes), inner.name.clone()));
        inside
    }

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

    pub fn rules(&self) -> Vec<Rule> {
        let findings = &self.assessment.findings;
        let rules = self.engine.catalog.rules().iter().map(|rule| {
            let places = findings.iter().enumerate();
            let places = places.filter(|(_, finding)| {
                finding.source == Source::UserRule && finding.entry == rule.at(&finding.path)
            });
            Rule {
                what: match rule.verdict() {
                    Verdict::Protected => "protect",
                    Verdict::Safe | Verdict::SafeIf => "clean",
                    Verdict::Review => "ask",
                    Verdict::Keep => "keep",
                },
                path: rule.path.to_string(),
                older_than_days: rule.older_than_days,
                larger_than: rule.larger_than,
                sum: self.sum(places.map(|(i, _)| i).collect()),
            }
        });
        rules.collect()
    }
}

impl Report<'_> {
    pub fn find(&self, text: &str, home: &Path) -> Result<usize> {
        let items = self.items.iter();
        let items = items.map(|item| (&*item.id, &*item.finding.path));
        if let Some(item) = find(text, home, &items.collect::<Vec<_>>())? {
            return Ok(item);
        }
        let in_use: Vec<_> = self.downloads_in_use.iter().collect();
        let paths: Vec<_> = in_use.iter().map(|(path, _)| ("", &***path)).collect();
        if let Some(i) = find(text, home, &paths)? {
            let programs: Vec<_> = in_use[i].1.iter().cloned().collect();
            if programs.is_empty() {
                let error = format!("{text} is mounted as a disk, so purgd didn't look at it.");
                return Err(Failure::new(error, "Unmount it, then run again."));
            }
            let names = programs.join(", ");
            let error = format!("{text} is in use by {names}, so purgd didn't look at it.");
            let next = Failure::from(Reason::InUse(programs)).next;
            return Err(Failure::new(error, next));
        }
        Err(Failure::with_command(
            format!("purgd knows nothing about {text}, so it never offers it for cleaning."),
            "See what it knows.",
            "purgd scan --all",
        ))
    }

    /// The shortest text that finds an item.
    pub fn short(&self, item: usize, home: &Path) -> String {
        let Item { id, finding, .. } = &self.items[item];
        let project = finding.path.parent().and_then(Path::file_name);
        let project = project.unwrap_or_default().to_string_lossy();
        let word = id.split(['-', ':']).next().unwrap_or_default();
        let mut texts = [word, &project];
        // Such as one of many build outputs.
        if id.contains(':') {
            texts.reverse();
        }
        let mut texts = texts.into_iter();
        let short = texts.find(|text| self.find(text, home).is_ok_and(|found| found == item));
        short.unwrap_or(id).to_owned()
    }
}

/// Finds the only item a text can mean: by path, id, its first words, its own name, or a folder
/// that it is in.
pub fn find(text: &str, home: &Path, items: &[(&str, &Path)]) -> Result<Option<usize>> {
    let full = match text.strip_prefix("~/") {
        Some(inside) => home.join(inside),
        None => std::path::absolute(text)?,
    };
    let starts = |id: &str| {
        id.strip_prefix(text)
            .is_some_and(|rest| rest.starts_with(['-', ':']))
    };
    let is_in = |path: &Path| path.iter().any(|name| name == text);
    type Test<'t> = &'t dyn Fn(&str, &Path) -> bool;
    let tests: [Test; 5] = [
        &|_, path| path == full,
        &|id, _| id == text,
        &|id, _| starts(id),
        &|_, path| path.file_name().is_some_and(|name| name == text),
        &|_, path| is_in(path.strip_prefix(home).unwrap_or(path)),
    ];
    for test in tests {
        let found = items.iter().enumerate();
        let found = found.filter(|(_, (id, path))| test(id, path));
        let found: Vec<_> = found.map(|(i, _)| i).collect();
        if let [only] = found[..] {
            return Ok(Some(only));
        } else if !found.is_empty() {
            // Two in the Trash can be from the same path.
            let is_one_path = found.iter().all(|i| items[*i].1 == items[found[0]].1);
            let names = found.iter().take(5).map(|i| match is_one_path {
                true => items[*i].0.to_owned(),
                false => items[*i].1.display().to_string(),
            });
            let names = names.collect::<Vec<_>>().join(", ");
            let error = format!("{text} can mean {} things: {names}.", found.len());
            let next = match is_one_path {
                true => "Use the name of the one you mean. The newest has no number.",
                false => "Use the path of the one you mean.",
            };
            return Err(Failure::new(error, next));
        }
    }
    Ok(None)
}

fn done(what: What, path: &Path, bytes: u64, result: &Result<Action, Failure>) -> Action {
    let refused = |why| Action::new(what, path, bytes, Status::Failed(why));
    result.clone().unwrap_or_else(refused)
}

fn slug(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join("-").to_lowercase()
}
