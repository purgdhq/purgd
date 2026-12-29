//! Each test file uses some of this.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use purgd_core::engine::Engine;
use purgd_core::platform::{Home, Mount};
use purgd_core::walker::{Scan, Walk};
use purgd_fixtures::Fixture;

pub fn walk(roots: &[PathBuf], homes: &[Home], mounts: &[Mount]) -> Scan {
    let scan = Walk {
        roots,
        mounts,
        homes,
        stop: &AtomicBool::new(false),
        progress: &|_| {},
    }
    .run();
    assert!(!scan.stopped);
    scan
}

pub fn home(fixture: &Fixture) -> PathBuf {
    fixture.root().join("me")
}

pub fn engine(fixture: &Fixture) -> Engine {
    let mut engine = Engine::new(Home::new(home(fixture)), Vec::new()).unwrap();
    engine.root = fixture.root();
    engine
}

/// The space of a file, or of a folder without what is inside.
pub fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

pub fn run(command: &str, paths: &[&Path]) {
    let mut words = command.split(' ');
    let mut command = Command::new(words.next().unwrap());
    let status = command.args(words).args(paths).status().unwrap();
    assert!(status.success(), "{command:?}");
}

/// Unmounts at the end, also if the test fails.
pub struct Mounted(pub PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(&self.0).status();
    }
}
