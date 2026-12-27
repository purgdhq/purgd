use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{PlatformError, read_file};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountKind {
    /// Part of the installed system: the only kind scanned by default.
    Root,
    /// Any other local disk, such as a USB drive.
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
    pub source: String,
    /// Major and minor number. On btrfs this is not the device number that
    /// `stat` reports for files.
    pub device: (u32, u32),
    /// The folder of the filesystem that is mounted, e.g. a btrfs subvolume.
    pub root: PathBuf,
    /// The btrfs subvolume this mount belongs to. A bind mount of a plain folder
    /// keeps the name of the subvolume around it.
    pub subvolume: Option<String>,
    pub kind: MountKind,
    /// The mount point where the same files are already visible, if any.
    pub duplicate_of: Option<PathBuf>,
}

pub fn current_mounts() -> Result<Vec<Mount>, PlatformError> {
    let mountinfo = read_file(Path::new("/proc/self/mountinfo"))?;
    let fstab = Path::new("/etc/fstab");
    let fstab = if fstab.exists() {
        read_file(fstab)?
    } else {
        Vec::new()
    };
    parse_mounts(&mountinfo, &fstab)
}

/// Parses the formats of `/proc/self/mountinfo` and `/etc/fstab`. Takes bytes
/// because mount points don't have to be UTF-8.
pub fn parse_mounts(mountinfo: &[u8], fstab: &[u8]) -> Result<Vec<Mount>, PlatformError> {
    let mut mounts = mountinfo
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            parse_line(line).ok_or_else(|| PlatformError::BadMount {
                line: String::from_utf8_lossy(line).into_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    mark_roots(&mut mounts, &startup_mount_points(fstab));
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
    Some(Mount {
        id,
        kind: classify(&mount_point, &fs_type),
        mount_point,
        fs_type,
        source: text(fields.next()?),
        device,
        root,
        subvolume: fields
            .next()?
            .split(|&b| b == b',')
            .find_map(|option| option.strip_prefix(b"subvol="))
            .map(text),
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
pub(super) fn unescape(field: &[u8]) -> Vec<u8> {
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

/// The type decides before the place, so an NFS share under `/run` is still
/// Network. Unknown types are Virtual: better skipped than scanned by mistake.
fn classify(mount_point: &Path, fs_type: &str) -> MountKind {
    const NETWORK: &str = "nfs nfs4 cifs smb3 smbfs afs ceph 9p glusterfs lustre fuse.sshfs \
        fuse.rclone fuse.s3fs fuse.gcsfuse fuse.davfs fuse.davfs2 fuse.curlftpfs \
        fuse.glusterfs fuse.ceph fuse.ceph-fuse fuse.gvfsd-fuse";
    const LOCAL_DISK: &str = "ext2 ext3 ext4 xfs btrfs bcachefs f2fs zfs jfs nilfs2 reiserfs \
        vfat msdos exfat ntfs ntfs3 fuseblk hfsplus";
    let is_in = |types: &str| types.split_whitespace().any(|t| t == fs_type);
    let under = |folders: &[&str]| folders.iter().any(|f| mount_point.starts_with(f));

    if is_in(NETWORK) {
        MountKind::Network
    } else if matches!(fs_type, "overlay" | "squashfs")
        || under(&["/var/lib/docker", "/var/lib/containers", "/snap"])
    {
        MountKind::Container
    } else if !is_in(LOCAL_DISK)
        || under(&["/proc", "/sys", "/dev", "/run"]) && !under(&["/run/media"])
    {
        MountKind::Virtual
    } else {
        MountKind::External
    }
}

/// The mount points in fstab that are mounted at startup.
fn startup_mount_points(fstab: &[u8]) -> Vec<PathBuf> {
    let lines = fstab.split(|&b| b == b'\n').filter_map(|line| {
        let mut fields = line
            .split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty());
        let is_comment = fields.next()?.starts_with(b"#");
        let mount_point = path(fields.next()?);
        let mut options = fields.nth(1)?.split(|&b| b == b',');
        (!is_comment && !options.any(|o| o == b"noauto")).then_some(mount_point)
    });
    lines.collect()
}

/// Where systemd can mount parts of the system without listing them in fstab.
const SYSTEM_MOUNT_POINTS: &str = "/home /var /srv /opt /usr /boot /boot/efi /efi";

/// The system is `/`, whatever its type, the local disks mounted at startup or at
/// a system mount point, and everything else from the same sources, such as other
/// btrfs subvolumes.
fn mark_roots(mounts: &mut [Mount], startup: &[PathBuf]) {
    let is_top = |m: &Mount| m.mount_point == Path::new("/");
    let is_system = |m: &Mount| {
        let mut points = SYSTEM_MOUNT_POINTS.split(' ').map(Path::new);
        startup.contains(&m.mount_point) || points.any(|point| point == m.mount_point)
    };
    let is_disk = |m: &Mount| m.kind == MountKind::External;
    let sources: Vec<String> = mounts
        .iter()
        .filter(|m| is_top(m) || is_disk(m) && is_system(m))
        .map(source_disk)
        .collect();
    for mount in mounts {
        if is_top(mount) || is_disk(mount) && sources.contains(&source_disk(mount)) {
            mount.kind = MountKind::Root;
        }
    }
}

/// The source, or for zfs its pool: `tank` in `tank/home`.
fn source_disk(mount: &Mount) -> String {
    let parts = if mount.fs_type == "zfs" { 2 } else { 1 };
    mount
        .source
        .splitn(parts, '/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The mount that `path` is on.
pub(crate) fn mount_holding<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    let holding = mounts.iter().filter(|m| path.starts_with(&m.mount_point));
    // Of mounts stacked on one mount point, this picks the last: the visible one.
    holding.max_by_key(|m| m.mount_point.as_os_str().len())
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
                    && mounts[j].subvolume == mount.subvolume
                    && rank(mounts, j) < rank(mounts, i)
            })
            .min_by_key(|&j| rank(mounts, j));
        mounts[i].duplicate_of = original.map(|j| mounts[j].mount_point.clone());
    }
}
