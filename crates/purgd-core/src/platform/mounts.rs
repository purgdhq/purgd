use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{PlatformError, zpool};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    /// `/`, or an internal local filesystem: the only kind scanned by default.
    Root,
    /// Under `/media` or `/run/media`, or on a removable or USB disk other than
    /// the one `/` is on.
    External,
    Network,
    Container,
    /// Not a disk, or a type purgd doesn't know.
    Virtual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub source: String,
    /// Major and minor number. On btrfs this is not the device number that
    /// `stat` reports for files.
    pub device: (u32, u32),
    /// The folder of the filesystem that is mounted, e.g. a btrfs subvolume.
    pub root: PathBuf,
    /// Options of this mount.
    pub options: Vec<String>,
    /// Options of the whole filesystem.
    pub super_options: Vec<String>,
    pub kind: MountKind,
    /// Whether [`mark_removable`] found the disks this mount is stored on. A
    /// `Root` whose disks are not known may be on a removable disk.
    pub disks_known: bool,
    /// The mount point where the same files are already visible, if any.
    pub duplicate_of: Option<PathBuf>,
}

pub fn current_mounts() -> Result<Vec<Mount>, PlatformError> {
    let path = Path::new("/proc/self/mountinfo");
    let text = fs::read(path).map_err(|e| PlatformError::read(path, e))?;
    let mut mounts = parse_mounts(&text)?;
    mark_removable(
        &mut mounts,
        Path::new("/sys"),
        Path::new("/dev"),
        zpool::list_pool,
    );
    Ok(mounts)
}

/// Parses the format of `/proc/self/mountinfo`. Takes bytes because mount
/// points don't have to be UTF-8. Kinds are decided from the text alone; follow
/// with [`mark_removable`] to look at the disks.
pub fn parse_mounts(text: &[u8]) -> Result<Vec<Mount>, PlatformError> {
    let mut mounts = text
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse_line(line).ok_or_else(|| PlatformError::BadMount {
                line: String::from_utf8_lossy(line).into_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    mark_duplicates(&mut mounts);
    Ok(mounts)
}

/// Turns every `Root` on a removable or USB disk into `External`, wherever it is
/// mounted. Mounts that share a disk with `/` stay `Root`, so a system that runs
/// from USB is still scanned. So do mounts whose disks are not found; see
/// [`Mount::disks_known`].
///
/// `sys` and `dev` are folders laid out like `/sys` and `/dev`. `list_pool` gives
/// the output of `zpool list -vHP` for a pool; it is called once per mounted pool.
pub fn mark_removable(
    mounts: &mut [Mount],
    sys: &Path,
    dev: &Path,
    list_pool: impl Fn(&str) -> Option<String>,
) {
    let (Ok(sys), Ok(dev)) = (sys.canonicalize(), dev.canonicalize()) else {
        return;
    };
    let pools: BTreeSet<_> = mounts.iter().filter_map(zfs_pool).collect();
    let finder = DiskFinder {
        mounts,
        pools: pools
            .into_iter()
            .filter_map(|pool| Some((pool, zpool::parse_devices(&list_pool(pool)?))))
            .collect(),
        sys: &sys,
        dev: &dev,
    };
    let disks: Vec<_> = mounts
        .iter()
        .map(|mount| finder.disks_of_mount(mount, &mut Vec::new()))
        .collect();
    let system_disks: BTreeSet<_> = mounts
        .iter()
        .zip(&disks)
        .filter(|(mount, _)| mount.mount_point == Path::new("/"))
        .flat_map(|(_, disks)| disks)
        .collect();

    for (mount, disks) in mounts.iter_mut().zip(&disks) {
        mount.disks_known = !disks.is_empty();
        if mount.kind == MountKind::Root
            && !disks.iter().any(|disk| system_disks.contains(disk))
            && disks.iter().any(|disk| is_removable(disk, &sys))
        {
            mount.kind = MountKind::External;
        }
    }
}

/// Finds the whole disks that mounts are stored on, as folders in `sys`.
struct DiskFinder<'a> {
    mounts: &'a [Mount],
    /// The device paths of each ZFS pool that could be listed.
    pools: BTreeMap<&'a str, Vec<PathBuf>>,
    sys: &'a Path,
    dev: &'a Path,
}

impl DiskFinder<'_> {
    /// `above` holds the devices and overlays already being looked at, so that
    /// disk images or overlays stored on each other can't go round forever.
    fn disks_of_mount(&self, mount: &Mount, above: &mut Vec<PathBuf>) -> BTreeSet<PathBuf> {
        if mount.fs_type == "overlay" {
            return self.disks_of_overlay(mount, above);
        }
        if let Some(pool) = zfs_pool(mount) {
            return self.disks_of_pool(pool, above);
        }
        // By source, not device number: btrfs reports a number no disk has.
        let Some(device) = self.block_device(&mount.source) else {
            return BTreeSet::new();
        };
        let devices = if mount.fs_type == "btrfs" {
            self.btrfs_devices(device)
        } else {
            vec![device]
        };
        devices
            .iter()
            .flat_map(|device| self.disks_of_device(device, above))
            .collect()
    }

    /// An overlay's files are stored in its layers, on other mounts.
    fn disks_of_overlay(&self, mount: &Mount, above: &mut Vec<PathBuf>) -> BTreeSet<PathBuf> {
        if above.contains(&mount.mount_point) {
            return BTreeSet::new();
        }
        above.push(mount.mount_point.clone());
        let disks = overlay_layers(&mount.super_options)
            .iter()
            .filter_map(|layer| self.mount_holding(layer))
            .flat_map(|holder| self.disks_of_mount(holder, above))
            .collect();
        above.pop();
        disks
    }

    /// Empty unless every device is found: a part of the disks can't tell whether
    /// the pool is on a removable one.
    fn disks_of_pool(&self, pool: &str, above: &mut Vec<PathBuf>) -> BTreeSet<PathBuf> {
        let devices: Option<Vec<_>> = self
            .pools
            .get(pool)
            .into_iter()
            .flatten()
            .map(|path| self.block_device(path.to_str()?))
            .collect();
        devices
            .iter()
            .flatten()
            .flat_map(|device| self.disks_of_device(device, above))
            .collect()
    }

    fn disks_of_device(&self, device: &Path, above: &mut Vec<PathBuf>) -> BTreeSet<PathBuf> {
        if above.iter().any(|seen| seen == device) {
            return BTreeSet::new();
        }
        above.push(device.to_owned());

        // A partition's folder is inside its disk's.
        let is_partition = device.join("partition").exists();
        let disk = device.parent().filter(|_| is_partition).unwrap_or(device);
        // LUKS, LVM and RAID devices list the devices they are built on in `slaves`.
        let slaves = linked_devices(&device.join("slaves"));
        let mut disks: BTreeSet<_> = if !slaves.is_empty() {
            slaves
                .iter()
                .flat_map(|slave| self.disks_of_device(slave, above))
                .collect()
        } else if let Some(mount) = disk_image(disk).and_then(|file| self.mount_holding(&file)) {
            self.disks_of_mount(mount, above)
        } else {
            BTreeSet::new()
        };
        if disks.is_empty() {
            disks.insert(disk.to_owned());
        }

        above.pop();
        disks
    }

    /// The folder in `sys` that describes a mount source such as `/dev/mapper/home`.
    fn block_device(&self, source: &str) -> Option<PathBuf> {
        let node = self.dev.join(source.strip_prefix("/dev/")?);
        let node = node.canonicalize().ok()?;
        // sysfs writes a slash in a device name as `!`.
        let name = node.strip_prefix(self.dev).ok()?.to_str()?;
        let link = self.sys.join("class/block").join(name.replace('/', "!"));
        link.canonicalize().ok()
    }

    /// All devices of the btrfs filesystem that `device` is part of. The mount
    /// source names only one of them.
    fn btrfs_devices(&self, device: PathBuf) -> Vec<PathBuf> {
        fs::read_dir(self.sys.join("fs/btrfs"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|filesystem| linked_devices(&filesystem.path().join("devices")))
            .find(|devices| devices.contains(&device))
            .unwrap_or_else(|| vec![device])
    }

    /// The mount that `path` is on.
    fn mount_holding(&self, path: &Path) -> Option<&Mount> {
        // Of mounts stacked on one mount point, `max_by_key` picks the last: the visible one.
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.mount_point))
            .max_by_key(|mount| mount.mount_point.as_os_str().len())
    }
}

/// The pool in a ZFS mount's source, such as `tank` in `tank/home`.
fn zfs_pool(mount: &Mount) -> Option<&str> {
    let is_zfs = mount.fs_type == "zfs";
    mount.source.split('/').next().filter(|_| is_zfs)
}

/// The file behind a loop device.
fn disk_image(disk: &Path) -> Option<PathBuf> {
    let mut file = fs::read(disk.join("loop/backing_file")).ok()?;
    file.pop_if(|last| *last == b'\n');
    Some(OsString::from_vec(file).into())
}

/// The upper and lower folders in an overlay's options. Lower folders come as one
/// list separated by `:`, or on newer kernels as one `lowerdir+` or `datadir+` each.
fn overlay_layers(options: &[String]) -> Vec<PathBuf> {
    let mut layers = Vec::new();
    for option in options {
        match option.split_once('=') {
            Some(("upperdir" | "lowerdir+" | "datadir+", folder)) => layers.push(folder.into()),
            Some(("lowerdir", list)) => layers.extend(split_layers(list)),
            _ => {}
        }
    }
    layers
}

/// Splits at `:`, where a backslash makes the next character part of the name.
fn split_layers(list: &str) -> Vec<PathBuf> {
    let mut layers = vec![String::new()];
    let mut chars = list.chars();
    while let Some(c) = chars.next() {
        match c {
            ':' => layers.push(String::new()),
            '\\' => layers.last_mut().unwrap().extend(chars.next()),
            _ => layers.last_mut().unwrap().push(c),
        }
    }
    layers.into_iter().map(PathBuf::from).collect()
}

/// The devices that the symlinks in a sysfs folder point to.
fn linked_devices(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|link| link.path().canonicalize().ok())
        .collect()
}

fn is_removable(disk: &Path, sys: &Path) -> bool {
    let has = |folder: &Path, value: &[u8]| {
        fs::read(folder.join("removable")).is_ok_and(|text| text.trim_ascii() == value)
    };
    let mut places = nvme_controllers(disk);
    places.push(disk.to_owned());
    has(disk, b"1")
        || places
            .iter()
            .flat_map(|place| place.ancestors().take_while(|folder| *folder != sys))
            .any(|folder| {
                // Many USB hard drives say they are not removable, so look for USB itself.
                let is_usb = folder
                    .file_name()
                    .is_some_and(|name| name.as_encoded_bytes().starts_with(b"usb"));
                // Thunderbolt and USB4 enclosures are PCI devices. The kernel marks the
                // PCI device, not the disk, and uses a word instead of a number.
                is_usb || has(folder, b"removable")
            })
}

/// With NVMe multipath, a disk sits in a virtual subsystem folder that links to
/// the controllers it is reached through (`nvme0`), which are the real hardware.
fn nvme_controllers(disk: &Path) -> Vec<PathBuf> {
    let Some(subsystem) = disk.parent().filter(|folder| {
        folder
            .parent()
            .is_some_and(|p| p.ends_with("nvme-subsystem"))
    }) else {
        return Vec::new();
    };
    fs::read_dir(subsystem)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let number = name.as_encoded_bytes().strip_prefix(b"nvme");
            number.is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
        })
        .filter_map(|entry| entry.path().canonicalize().ok())
        .collect()
}

/// `id parent major:minor root mount_point options [tag...] - type source super_options`
fn parse_line(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|&b| b == b' ');
    let (major, minor) = str::from_utf8(fields.nth(2)?).ok()?.split_once(':')?;
    let device = (major.parse().ok()?, minor.parse().ok()?);
    let root = path(fields.next()?);
    let mount_point = path(fields.next()?);
    let options = options(fields.next()?);
    fields.find(|field| *field == b"-")?;
    let fs_type = text(fields.next()?);
    let source = text(fields.next()?);
    let super_options = self::options(fields.next()?);
    Some(Mount {
        kind: classify(&mount_point, &fs_type),
        mount_point,
        fs_type,
        source,
        device,
        root,
        options,
        super_options,
        disks_known: false,
        duplicate_of: None,
    })
}

fn path(field: &[u8]) -> PathBuf {
    OsString::from_vec(unescape(field)).into()
}

fn text(field: &[u8]) -> String {
    String::from_utf8_lossy(&unescape(field)).into_owned()
}

fn options(field: &[u8]) -> Vec<String> {
    field.split(|&b| b == b',').map(text).collect()
}

/// The kernel writes spaces, tabs, newlines and backslashes as `\ooo` (octal).
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(field.len());
    let mut rest = field;
    while let [first, tail @ ..] = rest {
        if let [
            b'\\',
            a @ b'0'..=b'3',
            b @ b'0'..=b'7',
            c @ b'0'..=b'7',
            tail @ ..,
        ] = rest
        {
            result.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            rest = tail;
        } else {
            result.push(*first);
            rest = tail;
        }
    }
    result
}

/// `/` is the system itself, so it is Root even on overlay, as in containers and
/// live USBs. Otherwise the type decides before the place, so an NFS share under `/media` is still
/// Network. Unknown types are Virtual: better skipped than scanned by mistake.
fn classify(mount_point: &Path, fs_type: &str) -> MountKind {
    let under = |folders: &[&str]| folders.iter().any(|f| mount_point.starts_with(f));
    let external = under(&["/media", "/run/media"]);

    if mount_point == Path::new("/") {
        MountKind::Root
    } else if is_network(fs_type) {
        MountKind::Network
    } else if matches!(fs_type, "overlay" | "squashfs")
        || under(&["/var/lib/docker", "/var/lib/containers", "/snap"])
    {
        MountKind::Container
    } else if external {
        MountKind::External
    } else if under(&["/proc", "/sys", "/dev", "/run"]) || !is_local_disk(fs_type) {
        MountKind::Virtual
    } else {
        MountKind::Root
    }
}

fn is_network(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "smbfs"
            | "afs"
            | "ceph"
            | "9p"
            | "glusterfs"
            | "lustre"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "fuse.s3fs"
            | "fuse.gcsfuse"
            | "fuse.davfs"
            | "fuse.davfs2"
            | "fuse.curlftpfs"
            | "fuse.glusterfs"
            | "fuse.ceph"
            | "fuse.ceph-fuse"
            | "fuse.gvfsd-fuse"
    )
}

fn is_local_disk(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "ext2"
            | "ext3"
            | "ext4"
            | "xfs"
            | "btrfs"
            | "bcachefs"
            | "f2fs"
            | "zfs"
            | "jfs"
            | "nilfs2"
            | "reiserfs"
            | "vfat"
            | "msdos"
            | "exfat"
            | "ntfs"
            | "ntfs3"
            | "fuseblk"
            | "hfsplus"
    )
}

/// Marks every mount whose files are also visible at a shorter mount point, so
/// they are never counted twice. That is a second mount of the same folder, or
/// a bind mount of a folder inside another mount. Separate btrfs subvolumes are
/// not duplicates, even when one's path is inside the other's.
fn mark_duplicates(mounts: &mut [Mount]) {
    // Ties, such as two mounts stacked on one mount point, keep the first.
    let rank = |mounts: &[Mount], i: usize| (mounts[i].mount_point.as_os_str().len(), i);
    for i in 0..mounts.len() {
        let mount = &mounts[i];
        let original = (0..mounts.len())
            .filter(|&j| {
                mounts[j].device == mount.device
                    && mount.root.starts_with(&mounts[j].root)
                    && subvolume(&mounts[j]) == subvolume(mount)
                    && rank(mounts, j) < rank(mounts, i)
            })
            .min_by_key(|&j| rank(mounts, j));
        mounts[i].duplicate_of = original.map(|j| mounts[j].mount_point.clone());
    }
}

/// The btrfs subvolume a mount belongs to. A bind mount of a plain folder keeps
/// the name of the subvolume around it.
fn subvolume(mount: &Mount) -> Option<&str> {
    mount
        .super_options
        .iter()
        .find_map(|option| option.strip_prefix("subvol="))
}
