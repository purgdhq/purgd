use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::PlatformError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    /// An internal local filesystem: the only kind scanned by default.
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
    /// The mount point where the same files are already visible, if any.
    pub duplicate_of: Option<PathBuf>,
}

pub fn current_mounts() -> Result<Vec<Mount>, PlatformError> {
    let path = Path::new("/proc/self/mountinfo");
    let text = fs::read(path).map_err(|e| PlatformError::read(path, e))?;
    let mut mounts = parse_mounts(&text)?;
    mark_removable(&mut mounts, Path::new("/sys"), Path::new("/dev"));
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
/// mounted. Two exceptions stay `Root`: mounts that share a disk with `/`, so a
/// system that runs from USB is still scanned, and mounts whose disk can't be
/// found, such as a zfs pool.
///
/// `sys` and `dev` are folders laid out like `/sys` and `/dev`.
pub fn mark_removable(mounts: &mut [Mount], sys: &Path, dev: &Path) {
    let (Ok(sys), Ok(dev)) = (sys.canonicalize(), dev.canonicalize()) else {
        return;
    };
    // By source, not device number: btrfs reports a number no disk has.
    let disks_of = |mount: &Mount| {
        let mut disks = BTreeSet::new();
        if let Some(device) = block_device(&mount.source, &sys, &dev) {
            add_disks(&device, &mut disks);
        }
        disks
    };
    let system_disks: BTreeSet<PathBuf> = mounts
        .iter()
        .filter(|m| m.mount_point == Path::new("/"))
        .flat_map(disks_of)
        .collect();

    for mount in mounts.iter_mut().filter(|m| m.kind == MountKind::Root) {
        let disks = disks_of(mount);
        if disks.is_disjoint(&system_disks) && disks.iter().any(|disk| is_removable(disk, &sys)) {
            mount.kind = MountKind::External;
        }
    }
}

/// The folder in `sys` that describes a mount source such as `/dev/mapper/home`.
fn block_device(source: &str, sys: &Path, dev: &Path) -> Option<PathBuf> {
    let node = dev
        .join(source.strip_prefix("/dev/")?)
        .canonicalize()
        .ok()?;
    // sysfs writes a slash in a device name as `!`.
    let name = node.strip_prefix(dev).ok()?.to_str()?.replace('/', "!");
    sys.join("class/block").join(name).canonicalize().ok()
}

/// Adds the whole disks a device is stored on. LUKS, LVM and RAID devices list
/// the devices they are built on in `slaves`.
fn add_disks(device: &Path, disks: &mut BTreeSet<PathBuf>) {
    let slaves: Vec<PathBuf> = fs::read_dir(device.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|slave| slave.path().canonicalize().ok())
        .collect();
    for slave in &slaves {
        add_disks(slave, disks);
    }
    if slaves.is_empty() {
        // A partition's folder is inside its disk's.
        let is_partition = device.join("partition").exists();
        let disk = device.parent().filter(|_| is_partition).unwrap_or(device);
        disks.insert(disk.to_owned());
    }
}

fn is_removable(disk: &Path, sys: &Path) -> bool {
    // USB hard drives often say they are not removable, so look at the path too.
    let on_usb = disk.strip_prefix(sys).is_ok_and(|path| {
        path.iter()
            .any(|part| part.as_encoded_bytes().starts_with(b"usb"))
    });
    on_usb || fs::read(disk.join("removable")).is_ok_and(|text| text.trim_ascii() == b"1")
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

/// The type decides before the place, so an NFS share under `/media` is still
/// Network. Unknown types are Virtual: better skipped than scanned by mistake.
fn classify(mount_point: &Path, fs_type: &str) -> MountKind {
    let under = |folders: &[&str]| folders.iter().any(|f| mount_point.starts_with(f));
    let external = under(&["/media", "/run/media"]);

    if is_network(fs_type) {
        MountKind::Network
    // This includes `/` on overlay; revisit if the Fedora/Arch CI containers need it scanned.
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
