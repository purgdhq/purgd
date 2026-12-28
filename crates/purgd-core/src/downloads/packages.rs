//! Installers that have done their work: that version or a newer one is installed, or a newer one
//! is right next to it.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use super::{Download, Search, installer};
use crate::dpkg::{self, Installed, Package, Read, compare};
use crate::platform::id_of;

/// For each one, why it isn't needed any more. Only what is certain.
pub(super) fn no_longer_needed<'d>(
    search: &Search,
    downloads: impl Iterator<Item = &'d Download>,
) -> HashMap<PathBuf, String> {
    let Search {
        places, dpkg, stop, ..
    } = *search;
    let mut read = Vec::new();
    for download in downloads {
        let name = download.name.to_string_lossy().to_lowercase();
        if !name.ends_with(".deb") || installer(download).is_none() {
            continue;
        }
        let package = dpkg::read(places.root, &download.path, stop);
        if package == Read::TooSlow || stop.load(Ordering::Relaxed) {
            // The next ones could be just as slow.
            break;
        }
        if is_same(download) {
            read.push((download, package));
        }
    }
    if read.is_empty() {
        return HashMap::new();
    }
    let packages = read
        .iter()
        .filter_map(|(download, read)| Some((*download, read.package()?)));
    let packages: Vec<_> = packages.collect();
    let is_same_app = |one: &Package, other: &Package| {
        (one.name, one.architecture) == (other.name, other.architecture)
    };
    let installed = dpkg
        .installed()
        .filter(|installed| matches!(installed.wanted, "install" | "hold"));
    let installed = installed.map(|Installed { package, .. }| package);
    let installed = installed.filter(|one| packages.iter().any(|(_, own)| is_same_app(one, own)));
    let installed: Vec<_> = installed.filter(Package::is_clear).collect();
    let reason = |own: &Package| {
        let same = installed.iter().find(|one| is_same_app(one, own));
        let same = same.filter(|one| compare(one.version, own.version).is_ge());
        if let Some(installed) = same {
            return Some(format!("{} is installed", installed.version));
        }
        let others = packages.iter().map(|(_, other)| other);
        let newest = others
            .filter(|other| is_same_app(other, own))
            .max_by(|one, other| compare(one.version, other.version))?;
        let is_newer = compare(newest.version, own.version).is_gt();
        is_newer.then(|| format!("You also have {} here", newest.version))
    };
    let reasons = packages.iter();
    let reasons = reasons.filter_map(|(download, own)| Some((download.path.clone(), reason(own)?)));
    reasons.collect()
}

/// Whether nobody changed it while it was read.
fn is_same(download: &Download) -> bool {
    let state = |meta: &fs::Metadata| {
        let modified = (meta.mtime(), meta.mtime_nsec());
        (
            id_of(meta),
            meta.len(),
            modified,
            (meta.ctime(), meta.ctime_nsec()),
        )
    };
    let now = fs::symlink_metadata(&download.path);
    now.is_ok_and(|now| state(&now) == state(&download.meta))
}
