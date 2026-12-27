use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use purgd_core::platform::{Home, Mount};
use purgd_core::walker::{Scan, Walk};

/// Walks to the end.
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
