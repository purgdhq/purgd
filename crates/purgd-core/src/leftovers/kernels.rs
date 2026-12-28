//! Only for Debian, Ubuntu and what is based on them. Others limit old kernels themselves.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Inside, Places, filled, finding, is_plain};
use crate::assess::Finding;
use crate::catalog::{BUILT_IN, Catalog};
use crate::platform::id_of;
use crate::walker::Scan;

/// Fields of an installed package.
struct Package<'a> {
    name: &'a str,
    is_held: bool,
    needs: Vec<&'a str>,
}

/// Never the running kernel or the two newest, so that there is always one to fall back on.
pub fn old_kernels(places: &Places, scan: &Scan, catalog: &Catalog) -> Vec<Finding<'static>> {
    let read = |path| fs::read(places.root.join(path)).unwrap_or_default();
    let packages = read("var/lib/dpkg/status");
    let packages = String::from_utf8_lossy(&packages);
    let packages: Vec<_> = packages.split("\n\n").filter_map(Package::read).collect();
    let running = read("proc/sys/kernel/osrelease");
    let running = String::from_utf8_lossy(&running);
    let running = running.trim();

    let files = fs::read_dir(places.root.join("boot"))
        .into_iter()
        .flatten()
        .flatten();
    let versions = files.filter_map(|file| {
        let name = file.file_name();
        Some(name.to_str()?.strip_prefix("vmlinuz-")?.to_owned())
    });
    let mut versions: Vec<_> = versions
        .filter(|version| is_complete(version, places.root, &packages))
        .collect();
    if !versions.iter().any(|version| version == running) {
        return Vec::new();
    }
    versions.sort_by_cached_key(|version| numbers(version));
    versions.truncate(versions.len().saturating_sub(2));
    let old = versions.iter().filter(|version| *version != running);
    let old = old.filter(|version| !has_to_stay(version, &packages));
    old.filter_map(|version| item(version, running, places, scan, catalog))
        .collect()
}

/// Whether the computer can start with it.
fn is_complete(version: &str, root: &Path, packages: &[Package]) -> bool {
    let end = format!("-{version}");
    let is_file = |path: String| {
        let meta = fs::symlink_metadata(root.join(path));
        meta.is_ok_and(|meta| meta.is_file())
    };
    let is_image = |name: &str| name.starts_with("linux-image-") && name.ends_with(&end);
    // Test versions have numbers that would make them newer than the final one.
    is_plain(version)
        && !is_test(version)
        && is_file(format!("boot/vmlinuz-{version}"))
        && is_file(format!("usr/lib/modules/{version}/modules.dep"))
        && packages.iter().any(|package| is_image(package.name))
}

/// Whether it is a release candidate, like `7.0-rc7-amd64` or `7.0.0-1rc7-generic`.
fn is_test(version: &str) -> bool {
    version.match_indices("rc").any(|(at, rc)| {
        let is_word = version[..at].ends_with(char::is_alphabetic);
        !is_word && version[at + rc.len()..].starts_with(|c: char| c.is_ascii_digit())
    })
}

/// Whether the user holds it, or it is the newest of a kind. Then removing it also removes the
/// package that brings updates of that kind.
fn has_to_stay(version: &str, packages: &[Package]) -> bool {
    let end = format!("-{version}");
    let is_part = |name: &str| name.starts_with("linux-") && name.ends_with(&end);
    packages.iter().any(|package| match is_part(package.name) {
        true => package.is_held,
        false => package.needs.iter().any(|name| is_part(name)),
    })
}

fn item(
    version: &str,
    running: &str,
    places: &Places,
    scan: &Scan,
    catalog: &Catalog,
) -> Option<Finding<'static>> {
    let files = ["vmlinuz", "initrd.img", "System.map", "config"];
    let files = files.map(|name| places.root.join(format!("boot/{name}-{version}")));
    let folders = ["lib/modules/", "src/linux-headers-"];
    let folders = folders.map(|start| places.root.join(format!("usr/{start}{version}")));
    if files
        .iter()
        .chain(&folders)
        .any(|path| catalog.user_keeps(path))
    {
        return None;
    }
    let inside = Inside::of(&HashSet::from(folders), scan)?;
    let meta = fs::symlink_metadata(&files[0]).ok()?;
    let sizes = files
        .iter()
        .filter_map(|file| fs::symlink_metadata(file).ok());
    let size: u64 = sizes.map(|meta| meta.blocks() * 512).sum();
    let texts = [("<version>", version), ("<running>", running)];
    let entry = filled(&BUILT_IN.leftover.kernel, &texts);
    let [path, ..] = files;
    Some(finding(
        entry,
        path,
        id_of(&meta),
        size + inside.disk,
        meta.mtime(),
    ))
}

/// Compares like version numbers.
fn numbers(version: &str) -> Vec<u64> {
    let parts = version.split(|c: char| !c.is_ascii_digit());
    parts.filter_map(|part| part.parse().ok()).collect()
}

impl<'a> Package<'a> {
    /// `None` if it isn't fully installed.
    fn read(text: &'a str) -> Option<Self> {
        let field = |name: &str| {
            let mut lines = text.lines();
            lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
        };
        let needs = ["Depends", "Pre-Depends"].into_iter().filter_map(field);
        let needs = needs.flat_map(|names| names.split([',', '|']));
        let needs =
            needs.filter_map(|name| name.split([' ', '(', ':']).find(|name| !name.is_empty()));
        Some(Self {
            name: field("Package")?,
            is_held: field("Status")?.strip_suffix(" ok installed")? == "hold",
            needs: needs.collect(),
        })
    }
}
