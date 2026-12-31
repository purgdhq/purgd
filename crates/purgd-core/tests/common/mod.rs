//! Each test file uses some of this.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use purgd_core::assess::{Assessment, Finding, Rows, assess};
use purgd_core::catalog::Catalog;
use purgd_core::clean::Plan;
use purgd_core::engine::Engine;
use purgd_core::leftovers::Places;
use purgd_core::platform::{Family, Home, Mount, OpenFiles, PlatformError};
use purgd_core::store::{Action, Status};
use purgd_core::walker::{Scan, Walk};
use purgd_fixtures::{Fixture, once_started, start};

pub fn walk(roots: &[PathBuf], homes: &[Home], mounts: &[Mount]) -> Scan {
    Walk {
        mounts,
        homes,
        ..Walk::new(roots)
    }
    .run()
}

pub fn home(fixture: &Fixture) -> PathBuf {
    fixture.root().join("me")
}

pub fn engine(fixture: &Fixture) -> Engine {
    let mut engine = Engine::new(Home::new(home(fixture)), Vec::new()).unwrap();
    (engine.root, engine.open_files) = (fixture.root(), open_files);
    engine
}

pub fn open_files() -> Result<OpenFiles, PlatformError> {
    once_started(OpenFiles::current)
}

pub const DAY: i64 = 24 * 60 * 60;

pub const MB: u64 = 1_000_000;

pub fn days_ago(days: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60)
}

pub fn now() -> i64 {
    let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    time.as_secs() as i64
}

/// Creates the folder it is in.
pub fn write(path: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub fn write_rules(fixture: &Fixture, rules: &str) {
    write(&home(fixture).join(".config/purgd/rules.toml"), rules);
}

/// What a scan of `scan` makes of it while no program has a file open.
pub fn judge<'a>(scan: &Scan, catalog: &'a Catalog) -> Assessment<'a> {
    assess(&Rows::default(), scan, catalog, &OpenFiles::default())
}

/// Cleans, and returns what really moved.
pub fn moved(engine: &Engine, plan: &Plan) -> Vec<PathBuf> {
    let is_done = |action: &&Action| action.result == Status::Done;
    let all = engine.clean(plan, &mut |_| {}).unwrap();
    all.iter().filter(is_done).map(|a| a.path.clone()).collect()
}

/// With rules that have no mistakes.
pub fn catalog(fixture: &Fixture, home: &Home, rules: &str) -> Catalog {
    let mut catalog = Catalog::new(home, Family::Apt);
    let path = fixture.outside().join("rules.toml");
    fs::write(&path, rules).unwrap();
    catalog.load_rules(&path);
    let error = catalog.rules_error();
    assert!(error.is_none(), "{error:?}");
    catalog
}

/// What `find` says about a whole computer. The first of the `homes` is of the user who runs purgd.
pub fn leftovers(
    fixture: &Fixture,
    homes: [&str; 2],
    mounts: &[Mount],
    rules: &str,
    find: impl FnOnce(&Places, &Scan, &Catalog) -> Vec<Finding<'static>>,
) -> Vec<Finding<'static>> {
    let root = fixture.root();
    let homes = homes.map(|home| Home::new(root.join(home)));
    let catalog = catalog(fixture, &homes[0], rules);
    let scan = walk(std::slice::from_ref(&root), &homes, &[]);
    let places = Places {
        root: &root,
        home: &homes[0],
        homes: &homes,
        mounts,
    };
    find(&places, &scan, &catalog)
}

/// Mounting needs root. CI runs these tests with sudo.
pub fn can_mount() -> bool {
    let is_root = fs::metadata("/proc/self").unwrap().uid() == 0;
    if !is_root {
        eprintln!("skipped: mounting needs root");
    }
    is_root
}

/// The space of a file, or of a folder without what is inside.
pub fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

pub fn run(command: &str, paths: &[&Path]) {
    let mut words = command.split(' ');
    let mut command = Command::new(words.next().unwrap());
    let program = start(command.args(words).args(paths));
    let status = program.unwrap().wait().unwrap();
    assert!(status.success(), "{command:?}");
}

/// Unmounts it and what is mounted inside at the end, also if the test fails.
pub struct Mounted(pub PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg("-R").arg(&self.0).status();
    }
}
