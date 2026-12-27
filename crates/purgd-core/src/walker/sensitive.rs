use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::platform::{Mount, MountKind, mount_holding};

/// Names of folders with keys, passwords and browser profiles. They count anywhere
/// in a home folder, which covers Snap and Flatpak too.
const SENSITIVE: &str = ".ssh .gnupg .password-store keyrings kwalletd .mozilla .thunderbird \
    .zen zen .librewolf librewolf google-chrome chromium BraveSoftware microsoft-edge vivaldi \
    opera net.imput.helium";

/// The home folders on this machine: those in `/etc/passwd`, every folder in
/// `/home`, which can have users that passwd doesn't list, and `/root`. Homes on
/// network mounts are left out: they are never walked, and a dead server would
/// hang the scan.
pub fn user_homes(mounts: &[Mount]) -> Vec<PathBuf> {
    let passwd = fs::read("/etc/passwd").unwrap_or_default();
    let passwd = String::from_utf8_lossy(&passwd);
    let listed = passwd.lines().filter_map(|line| line.split(':').nth(5));
    let in_home = fs::read_dir("/home").into_iter().flatten().flatten();
    let homes: BTreeSet<PathBuf> = listed
        .map(PathBuf::from)
        .chain(in_home.map(|entry| entry.path()))
        .chain(["/root".into()])
        .collect();
    let is_local = |home: &PathBuf| {
        let mount = mount_holding(mounts, home);
        // Some system users have `/` as their home, which would be everything.
        home.is_absolute()
            && home.parent().is_some()
            && mount.is_some_and(|mount| mount.kind != MountKind::Network)
    };
    homes.into_iter().filter(is_local).collect()
}

pub(super) fn is_sensitive(folder: &Path, homes: &[PathBuf]) -> bool {
    let (Some(name), Some(parent)) = (folder.file_name(), folder.parent()) else {
        return false;
    };
    // Unlike the others, this name is common, so it counts only among settings.
    // Flatpak calls that folder `config`.
    let is_firefox =
        name == "mozilla" && (parent.ends_with(".config") || parent.ends_with("config"));
    (is_firefox || SENSITIVE.split_whitespace().any(|n| name == n))
        && homes.iter().any(|home| parent.starts_with(home))
}
