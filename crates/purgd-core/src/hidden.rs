//! Why the files don't add up to the space that is used. This only explains: none of it can be
//! cleaned, and no program is run or stopped.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::platform::{
    Mount, OpenFiles, Space, id_of, is_local_disk, mount_holding, on_disk, unescape,
};
use crate::walker::Scan;

const WORTH_BYTES: u64 = 1_000_000_000;
const WORTH_PERCENT: u64 = 1;
const LITTLE_LEFT_PERCENT: u64 = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Hidden {
    /// The one with the most used space first.
    pub disks: Vec<Disk>,
    /// Swap that takes nothing from a filesystem.
    pub other_swap: Vec<OtherSwap>,
    pub snapshots: Vec<Snapshots>,
    /// Their open files are private.
    pub unchecked_programs: usize,
}

/// A filesystem, or for zfs a pool. Subvolumes of one disk share their space, so they can't be
/// told apart here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Disk {
    /// Where it is mounted.
    pub places: Vec<String>,
    pub fs_type: String,
    pub used_bytes: u64,
    pub scanned_bytes: u64,
    pub deleted_bytes: u64,
    /// That hold deleted files, the one with the most first.
    pub programs: Vec<String>,
    pub swap_files: Vec<SwapFile>,
    /// What nothing else explains. `None` if the scan saw more than is used.
    pub not_visible_bytes: Option<u64>,
    /// Folders that only root can open, those with the shortest path first.
    pub need_root: Vec<String>,
    /// More of them, in places that purgd doesn't list.
    pub need_root_private: usize,
    /// No mount shows all of it.
    pub is_partly_mounted: bool,
    pub available_bytes: u64,
    /// This counts as free, but only root and the system can use it.
    pub kept_free_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapFile {
    pub path: String,
    pub bytes: u64,
    /// Then it is already in `scanned_bytes`.
    pub is_scanned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherSwap {
    pub path: String,
    /// If not, it is a partition.
    pub is_memory: bool,
}

/// How large they are is not known: other files share most of their space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshots {
    pub about: String,
    pub command: String,
}

struct Swap {
    path: PathBuf,
    is_file: bool,
    bytes: u64,
}

impl Disk {
    pub fn hidden_bytes(&self) -> u64 {
        self.deleted_bytes + self.unseen_swap() + self.not_visible_bytes.unwrap_or(0)
    }

    pub fn is_worth_showing(&self) -> bool {
        is_worth(self.hidden_bytes(), self.used_bytes)
    }

    pub fn has_little_left(&self) -> bool {
        let all = self.used_bytes + self.kept_free_bytes + self.available_bytes;
        self.kept_free_bytes > 0 && self.available_bytes < all / 100 * LITTLE_LEFT_PERCENT
    }

    pub fn need_root(&self) -> usize {
        self.need_root.len() + self.need_root_private
    }

    fn unseen_swap(&self) -> u64 {
        let unseen = self.swap_files.iter().filter(|swap| !swap.is_scanned);
        unseen.map(|swap| swap.bytes).sum()
    }

    fn work_out_the_rest(&mut self) {
        let seen = self.scanned_bytes + self.deleted_bytes + self.unseen_swap();
        self.not_visible_bytes = match self.used_bytes.checked_sub(seen) {
            // Files change during the scan, so a little too much means nothing.
            None if !is_worth(seen - self.used_bytes, self.used_bytes) => Some(0),
            rest => rest,
        };
    }
}

fn is_worth(bytes: u64, used: u64) -> bool {
    bytes >= WORTH_BYTES && bytes >= used / 100 * WORTH_PERCENT
}

/// Call this right after the scan, as the used space keeps changing.
pub fn explain(
    scan: &Scan,
    open: &OpenFiles,
    mounts: &[Mount],
    root: &Path,
    space: fn(&Path) -> Option<Space>,
) -> Hidden {
    let mut disks: Vec<Disk> = Vec::new();
    let (mut by_source, mut by_device) = (HashMap::new(), HashMap::new());
    let mut counted = HashSet::new();
    for top in scan.folders.iter().filter(|folder| folder.parent.is_none()) {
        let path = Path::new(&top.name);
        // For others, such as `/` in a container, the used space is about more than their files.
        let mount = mount_holding(mounts, path).filter(|mount| is_local_disk(&mount.fs_type));
        let Some((mount, space)) = mount.and_then(|mount| Some((mount, space(path)?))) else {
            continue;
        };
        let at = *by_source.entry(&*mount.source).or_insert(disks.len());
        if at == disks.len() {
            disks.push(Disk::new(mount, mounts, space));
        }
        by_device.insert(top.id.0, at);
        let disk = &mut disks[at];
        disk.places.push(mount.mount_point.display().to_string());
        disk.scanned_bytes += top.totals.disk;
        if counted.insert(mount.counted_as()) {
            disk.used_bytes += space.used;
        }
    }
    add_refused(&mut disks, scan, &by_device);
    add_deleted(&mut disks, open, &by_device);
    let mut other_swap = Vec::new();
    for swap in swaps(root) {
        let name = swap.path.file_name().unwrap_or_default();
        let path = swap.path.display().to_string();
        if !swap.is_file {
            let is_memory = name.as_encoded_bytes().starts_with(b"zram");
            other_swap.push(OtherSwap { path, is_memory });
            continue;
        }
        let mount = mount_holding(mounts, &swap.path);
        let at = mount.and_then(|mount| by_source.get(&*mount.source));
        if let Some(at) = at {
            let is_scanned = is_in(scan, &swap.path);
            disks[*at].swap_files.push(SwapFile {
                path,
                bytes: swap.bytes,
                is_scanned,
            });
        }
    }
    for disk in &mut disks {
        disk.places
            .sort_by_key(|place| (place.len(), place.clone()));
        disk.work_out_the_rest();
    }
    disks.sort_by_cached_key(|disk| (Reverse(disk.used_bytes), disk.places.clone()));
    Hidden {
        snapshots: snapshots(&disks, scan, mounts, root),
        disks,
        other_swap,
        unchecked_programs: open.incomplete,
    }
}

impl Disk {
    fn new(mount: &Mount, mounts: &[Mount], space: Space) -> Self {
        let mut same = mounts.iter().filter(|other| other.source == mount.source);
        Self {
            places: Vec::new(),
            fs_type: mount.fs_type.clone(),
            used_bytes: 0,
            scanned_bytes: 0,
            deleted_bytes: 0,
            programs: Vec::new(),
            swap_files: Vec::new(),
            not_visible_bytes: None,
            need_root: Vec::new(),
            need_root_private: 0,
            is_partly_mounted: !same.any(|mount| mount.root == Path::new("/")),
            available_bytes: space.available,
            // On btrfs the same numbers mean something else.
            kept_free_bytes: match &*mount.fs_type {
                "ext2" | "ext3" | "ext4" => space.reserved,
                _ => 0,
            },
        }
    }
}

fn add_refused(disks: &mut [Disk], scan: &Scan, by_device: &HashMap<u64, usize>) {
    for &refused in &scan.refused {
        let folder = &scan.folders[refused as usize];
        let Some(at) = by_device.get(&folder.id.0) else {
            continue;
        };
        match folder.sensitive {
            true => disks[*at].need_root_private += 1,
            false => {
                let path = scan.path(refused).display().to_string();
                disks[*at].need_root.push(path);
            }
        }
    }
    for disk in disks {
        let depth = |path: &String| path.matches('/').count();
        disk.need_root
            .sort_by_cached_key(|path| (depth(path), path.clone()));
    }
}

fn add_deleted(disks: &mut [Disk], open: &OpenFiles, by_device: &HashMap<u64, usize>) {
    let mut programs: HashMap<(usize, &str), u64> = HashMap::new();
    for (id, bytes) in &open.deleted {
        let Some(at) = by_device.get(&id.0) else {
            continue;
        };
        disks[*at].deleted_bytes += bytes;
        for name in open.in_use.get(id).into_iter().flatten() {
            *programs.entry((*at, name)).or_default() += bytes;
        }
    }
    let mut programs: Vec<_> = programs.into_iter().filter(|(_, held)| *held > 0).collect();
    programs.sort_by_key(|((_, name), held)| (Reverse(*held), *name));
    for ((at, name), _) in programs {
        disks[at].programs.push(name.to_owned());
    }
}

/// Lines like `/swap.img   file   8388604   0   -2`, with the size in KiB.
fn swaps(root: &Path) -> Vec<Swap> {
    let text = fs::read(root.join("proc/swaps")).unwrap_or_default();
    let swaps = text.split(|&b| b == b'\n').skip(1).filter_map(|line| {
        let mut fields = line
            .split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty());
        let path = PathBuf::from(OsString::from_vec(unescape(fields.next()?)));
        let is_file = fields.next()? == b"file";
        let listed: u64 = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        let meta = fs::symlink_metadata(&path)
            .ok()
            .filter(|meta| meta.is_file());
        Some(Swap {
            is_file,
            bytes: meta.map_or(listed * 1024, |meta| on_disk(&meta)),
            path,
        })
    });
    swaps.collect()
}

/// Not if it was deleted, its folder couldn't be read, or is in a subvolume that isn't mounted.
fn is_in(scan: &Scan, file: &Path) -> bool {
    if fs::symlink_metadata(file).is_err() {
        return false;
    }
    let folder = file.parent().and_then(|path| fs::metadata(path).ok());
    let Some(id) = folder.map(|meta| id_of(&meta)) else {
        return false;
    };
    let at = scan.folders.iter().position(|folder| folder.id == id);
    at.is_some_and(|at| !scan.incomplete.contains(&(at as u32)))
}

fn snapshots(disks: &[Disk], scan: &Scan, mounts: &[Mount], root: &Path) -> Vec<Snapshots> {
    let mut all = Vec::new();
    let mut add = |about: &str, command: &str| {
        let (about, command) = (about.to_owned(), command.to_owned());
        all.push(Snapshots { about, command });
    };
    let mut is_managed = false;
    let configs = fs::read_dir(root.join("etc/snapper/configs"));
    if configs.is_ok_and(|mut configs| configs.next().is_some()) {
        is_managed = true;
        add("Snapper is set up.", "sudo snapper list -a");
    }
    if root.join("etc/timeshift/timeshift.json").exists() {
        is_managed = true;
        add("Timeshift is set up.", "sudo timeshift --list");
    }
    let inner = scan.subvolumes.iter();
    let inner = inner.filter_map(|path| mount_holding(mounts, path));
    let inner = inner.filter(|mount| mount.fs_type == "btrfs");
    // It goes into a command that people paste.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "/._-".contains(c);
    let inner = inner.map(|mount| mount.mount_point.display().to_string());
    let inner: Vec<_> = inner.filter(|place| place.chars().all(is_plain)).collect();
    if let Some(first) = inner.iter().min().filter(|_| !is_managed) {
        let about = match inner.len() {
            1 => "purgd doesn't look inside 1 subvolume or snapshot.".to_owned(),
            many => format!("purgd doesn't look inside {many} subvolumes or snapshots."),
        };
        add(&about, &format!("sudo btrfs subvolume list -s {first}"));
    }
    if disks.iter().any(|disk| disk.fs_type == "zfs") {
        add("zfs doesn't count them as used here.", "zfs list -o space");
    }
    all
}
