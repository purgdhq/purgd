//! Deletes something in the Trash for good, with all that is in it.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, Permissions};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rustix::fs::{self as unix, AtFlags, Mode, OFlags, Stat};
use rustix::io::Errno;

use super::{INSIDE, LIST, LOOK_UP, Result, TrashError};
use super::{disk, errno, id_of, is_folder, list_folder, open};
use crate::platform::FileId;

/// A folder that is being emptied.
struct Level {
    name: CString,
    id: FileId,
    disk: u64,
    left: Vec<CString>,
}

/// Only the innermost folder is open: there can be more folders in each other than files that a
/// program may open.
pub(super) fn remove(files: &OwnedFd, name: &OsStr, freed: &mut u64) -> Result<()> {
    let mut inside = files.try_clone().map_err(errno)?;
    let mut levels = vec![Level {
        name: CString::default(),
        id: id_of(&unix::fstat(files)?),
        disk: 0,
        left: vec![CString::new(name.as_bytes()).map_err(|_| TrashError::BadPath)?],
    }];
    while let Some(level) = levels.last_mut() {
        if let Some(name) = level.left.pop() {
            let stat = unix::statat(&inside, &name, AtFlags::SYMLINK_NOFOLLOW)?;
            if is_folder(&stat) {
                inside = open_to_empty(&inside, &name, &stat)?;
                levels.push(Level {
                    name,
                    id: id_of(&unix::fstat(&inside)?),
                    disk: disk(&stat),
                    left: list_folder(&inside)?,
                });
                continue;
            }
            unix::unlinkat(&inside, &name, AtFlags::empty())?;
            // A file with other names stays.
            if stat.st_nlink == 1 {
                *freed += disk(&stat);
            }
        } else if let (Some(empty), Some(around)) = (levels.pop(), levels.last()) {
            inside = open_around(&inside, around.id)?;
            unix::unlinkat(&inside, &empty.name, AtFlags::REMOVEDIR)?;
            *freed += empty.disk;
        }
    }
    Ok(())
}

fn open_to_empty(folder: &OwnedFd, name: &CStr, stat: &Stat) -> Result<OwnedFd, Errno> {
    let path = Path::new(OsStr::from_bytes(name.to_bytes()));
    if !Mode::from_raw_mode(stat.st_mode).contains(Mode::RWXU) {
        // Some caches make their folders read-only. This way it can't follow a
        // symlink; if it fails, so does the next step.
        let locked = open(folder, path, LOOK_UP, INSIDE)?;
        let locked = format!("/proc/self/fd/{}", locked.as_raw_fd());
        let _ = fs::set_permissions(locked, Permissions::from_mode(0o700));
    }
    open(folder, path, LIST, INSIDE)
}

/// Only if it is the folder we came from: someone can have moved the one inside elsewhere.
fn open_around(inside: &OwnedFd, id: FileId) -> Result<OwnedFd> {
    let around = unix::openat(inside, "..", LOOK_UP | OFlags::CLOEXEC, Mode::empty())?;
    match id_of(&unix::fstat(&around)?) == id {
        true => Ok(around),
        false => Err(TrashError::Changed),
    }
}

#[cfg(test)]
mod tests {
    use rustix::fs::CWD;

    use super::super::NO_SYMLINKS;
    use super::*;

    #[test]
    fn a_folder_moved_elsewhere_is_not_a_way_out() {
        let fixture = purgd_fixtures::Fixture::new()
            .dir("item/inside")
            .dir("elsewhere");
        let path = |name: &str| fixture.root().join(name);
        let open = |name: &str| open(CWD, &path(name), LOOK_UP, NO_SYMLINKS).unwrap();
        let (item, inside) = (open("item"), open("item/inside"));
        let id = id_of(&unix::fstat(&item).unwrap());
        assert!(open_around(&inside, id).is_ok());
        fs::rename(path("item/inside"), path("elsewhere/inside")).unwrap();
        assert!(matches!(open_around(&inside, id), Err(TrashError::Changed)));
    }
}
