use std::cmp::Reverse;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{PlatformError, read_file};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    /// The only kind scanned by default.
    Root,
    External,
    Network,
    Container,
    /// Not a disk, or a type purgd doesn't know.
    Virtual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// The kernel's number for this mount, as in `/proc/PID/fdinfo`.
    pub id: u64,
    pub mount_point: PathBuf,
    pub fs_type: String,
    /// The disk, or for zfs its pool: `tank` for `tank/home`.
    pub source: String,
    /// On btrfs this is not the device number that `stat` reports for files.
    pub device: (u32, u32),
    /// The folder of the filesystem that is mounted, e.g. a btrfs subvolume.
    pub root: PathBuf,
    /// A bind mount of a plain folder keeps the name of the subvolume around it.
    pub subvolume: Option<String>,
    pub kind: MountKind,
    /// The mount point where the same files are already visible, if any.
    pub duplicate_of: Option<PathBuf>,
}

/// How full a filesystem is, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub used: u64,
    /// Free, but only for root.
    pub reserved: u64,
    /// Free for everyone.
    pub available: u64,
}

pub fn space(path: &Path) -> Option<Space> {
    let disk = rustix::fs::statvfs(path).ok()?;
    Some(Space {
        used: disk.f_blocks.saturating_sub(disk.f_bfree) * disk.f_frsize,
        reserved: disk.f_bfree.saturating_sub(disk.f_bavail) * disk.f_frsize,
        available: disk.f_bavail * disk.f_frsize,
    })
}

impl Mount {
    /// Mounts for which this is equal report the same used space. Btrfs subvolumes report
    /// their whole disk, but a zfs dataset only itself.
    pub(crate) fn counted_as(&self) -> (&str, Option<(u32, u32)>) {
        let dataset = (self.fs_type == "zfs").then_some(self.device);
        (&self.source, dataset)
    }
}

pub fn current_mounts() -> Result<Vec<Mount>, PlatformError> {
    parse_mounts(&read_file(Path::new("/proc/self/mountinfo"))?)
}

/// Takes bytes because mount points don't have to be UTF-8.
pub fn parse_mounts(mountinfo: &[u8]) -> Result<Vec<Mount>, PlatformError> {
    let mut mounts = mountinfo
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse_line(line).ok_or_else(|| PlatformError::BadMount {
                line: String::from_utf8_lossy(line).into_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    mark_roots(&mut mounts);
    mark_duplicates(&mut mounts);
    Ok(mounts)
}

/// `id parent major:minor root mount_point options [tag...] - type source super_options`
fn parse_line(line: &[u8]) -> Option<Mount> {
    let mut fields = line.split(|&b| b == b' ');
    let id = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
    let (major, minor) = str::from_utf8(fields.nth(1)?).ok()?.split_once(':')?;
    let device = (major.parse().ok()?, minor.parse().ok()?);
    let root = path(fields.next()?);
    let mount_point = path(fields.next()?);
    fields.find(|field| *field == b"-")?;
    let fs_type = text(fields.next()?);
    let mut source = text(fields.next()?);
    if fs_type == "zfs" {
        source.truncate(source.find('/').unwrap_or(source.len()));
    }
    let mut options = fields.next()?.split(|&b| b == b',');
    let subvolume = options.find_map(|option| option.strip_prefix(b"subvol="));
    Some(Mount {
        id,
        kind: classify(&mount_point, &fs_type),
        mount_point,
        fs_type,
        source,
        device,
        root,
        subvolume: subvolume.map(text),
        duplicate_of: None,
    })
}

fn path(field: &[u8]) -> PathBuf {
    OsString::from_vec(unescape(field)).into()
}

fn text(field: &[u8]) -> String {
    String::from_utf8_lossy(&unescape(field)).into_owned()
}

/// Spaces, tabs, newlines and backslashes are written as `\ooo` (octal).
pub(crate) fn unescape(field: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(field.len());
    let mut rest = field;
    while let [first, tail @ ..] = rest {
        let code = rest.get(1..4).filter(|_| *first == b'\\');
        let code = code.and_then(|code| u8::from_str_radix(str::from_utf8(code).ok()?, 8).ok());
        result.push(code.unwrap_or(*first));
        rest = if code.is_some() { &rest[4..] } else { tail };
    }
    result
}

pub(crate) fn is_local_disk(fs_type: &str) -> bool {
    const TYPES: &str = "ext2 ext3 ext4 xfs btrfs bcachefs f2fs zfs jfs nilfs2 reiserfs \
        vfat msdos exfat ntfs ntfs3 fuseblk hfsplus";
    TYPES.split_whitespace().any(|t| t == fs_type)
}

/// The type decides before the place, so an NFS share under `/run` is still Network. So is
/// autofs, as looking inside can mount a share. Unknown types are better skipped than scanned.
fn classify(mount_point: &Path, fs_type: &str) -> MountKind {
    const NETWORK: &str = "autofs nfs nfs4 cifs smb3 smbfs afs ceph 9p glusterfs lustre fuse.sshfs \
        fuse.rclone fuse.s3fs fuse.gcsfuse fuse.davfs fuse.davfs2 fuse.curlftpfs \
        fuse.glusterfs fuse.ceph fuse.ceph-fuse fuse.gvfsd-fuse";
    let is_in = |types: &str| types.split_whitespace().any(|t| t == fs_type);
    let under = |folders: &[&str]| folders.iter().any(|f| mount_point.starts_with(f));

    if is_in(NETWORK) {
        MountKind::Network
    } else if matches!(fs_type, "overlay" | "squashfs")
        || under(&["/var/lib/docker", "/var/lib/containers", "/snap"])
    {
        MountKind::Container
    } else if !is_local_disk(fs_type)
        || under(&["/proc", "/sys", "/dev", "/run"]) && !under(&["/run/media"])
    {
        MountKind::Virtual
    } else {
        MountKind::External
    }
}

const SYSTEM_MOUNT_POINTS: &str = "/home /var /srv /opt /usr /boot /boot/efi /efi";

/// The system is `/`, whatever its type, the local disks at a system mount point,
/// and everything else from the same sources, such as other btrfs subvolumes.
fn mark_roots(mounts: &mut [Mount]) {
    let is_top = |m: &Mount| m.mount_point == Path::new("/");
    let is_system = |m: &Mount| {
        let mut points = SYSTEM_MOUNT_POINTS.split(' ').map(Path::new);
        points.any(|point| point == m.mount_point)
    };
    let is_disk = |m: &Mount| m.kind == MountKind::External;
    let system = mounts
        .iter()
        .filter(|m| is_top(m) || is_disk(m) && is_system(m));
    let sources: Vec<_> = system.map(|m| m.source.clone()).collect();
    for mount in mounts {
        if is_top(mount) || is_disk(mount) && sources.contains(&mount.source) {
            mount.kind = MountKind::Root;
        }
    }
}

pub(crate) fn mount_holding<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    let holding = mounts.iter().filter(|m| path.starts_with(&m.mount_point));
    // Of mounts stacked on one mount point, this picks the last: the visible one.
    holding.max_by_key(|m| m.mount_point.as_os_str().len())
}

/// So that files are never counted twice. Separate btrfs subvolumes are not duplicates, even
/// when one's path is inside the other's.
fn mark_duplicates(mounts: &mut [Mount]) {
    // Of mounts stacked on one mount point, only the last is visible.
    let rank = |mounts: &[Mount], i: usize| (mounts[i].mount_point.as_os_str().len(), Reverse(i));
    for i in 0..mounts.len() {
        let mount = &mounts[i];
        let original = (0..mounts.len())
            .filter(|&j| {
                mounts[j].kind == mount.kind
                    && mounts[j].device == mount.device
                    && mount.root.starts_with(&mounts[j].root)
                    && mounts[j].subvolume == mount.subvolume
                    && rank(mounts, j) < rank(mounts, i)
            })
            .min_by_key(|&j| rank(mounts, j));
        mounts[i].duplicate_of = original.map(|j| mounts[j].mount_point.clone());
    }
}

/// For example `/sysroot/ostree/var`, when that folder is also mounted at `/var`.
pub(crate) fn other_places(mounts: &[Mount], mount_points: &[PathBuf]) -> Vec<PathBuf> {
    let mut places = Vec::new();
    let mut inner = mounts.iter();
    while let Some(mount) = inner.find(|m| mount_points.contains(&m.mount_point)) {
        for outer in mounts.iter().filter(|m| m.device == mount.device) {
            if let Ok(inside) = mount.root.strip_prefix(&outer.root) {
                let place = outer.mount_point.join(inside);
                // Unless another mount covers that place.
                if mount_holding(mounts, &place).is_some_and(|m| m.id == outer.id) {
                    places.push(place);
                }
            }
        }
    }
    places
}
