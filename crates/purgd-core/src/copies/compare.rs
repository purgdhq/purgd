//! Compares two files, byte for byte.

use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};

use super::place;
use crate::catalog::Catalog;
use crate::failure::Failure;
use crate::failure::shown;
use crate::platform::FileState;

/// Fails if there is a symlink anywhere in the path.
pub(super) fn open_in_place(path: &Path) -> io::Result<(File, Metadata)> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NONBLOCK | OFlags::CLOEXEC;
        openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)
    };
    // Not everywhere it is allowed to leave alone when it was last read.
    let file = open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))?;
    let file = File::from(file);
    let meta = file.metadata()?;
    match meta.is_file() {
        true => Ok((file, meta)),
        false => Err(io::Error::other("not a file")),
    }
}

/// Of the copy and of the other one.
pub(crate) fn states(copy: &Path, other: &Path) -> io::Result<[FileState; 2]> {
    let state = |path| io::Result::Ok(FileState::of(&fs::symlink_metadata(path)?));
    Ok([state(copy)?, state(other)?])
}

/// Compares every byte. Fails if they aren't the same, or if that isn't certain. `progress` gets
/// how many bytes of the copy are done.
pub(crate) fn compare(
    copy: &Path,
    other: &Path,
    catalog: &Catalog,
    stop: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<[FileState; 2], Failure> {
    let shown = shown(other, &catalog.home);
    let fail = |text: String| Failure::new(text, "");
    let unsure = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => fail(format!("The other one is gone: {shown}")),
        _ => fail(format!("It can't be compared with {shown}: {error}.")),
    };
    if place(other, catalog).is_none() {
        let text = format!("The other one is no longer in a place that purgd keeps: {shown}");
        return Err(fail(text));
    }
    let before = states(copy, other).map_err(unsure)?;
    let differs = || fail(format!("It isn't the same as {shown}, so it stays."));
    let [own, kept] = &before;
    // As in the scan. A drive can be gone tomorrow.
    if own.id.0 != kept.id.0 {
        return Err(fail(format!("It isn't on the same drive as {shown}.")));
    }
    if own.id == kept.id || own.length != kept.length {
        return Err(differs());
    }
    let files = [
        open_in_place(copy).map_err(unsure)?.0,
        open_in_place(other).map_err(unsure)?.0,
    ];
    let mut buffers = [vec![0; 1 << 20], vec![0; 1 << 20]];
    let (size, mut done) = (own.length, 0);
    while done < size {
        if stop.load(Ordering::Relaxed) {
            return Err(fail("Stopped. Nothing was changed.".to_owned()));
        }
        let length = (size - done).min(1 << 20) as usize;
        for (file, buffer) in files.iter().zip(&mut buffers) {
            let buffer = &mut buffer[..length];
            file.read_exact_at(buffer, done).map_err(unsure)?;
        }
        if buffers[0][..length] != buffers[1][..length] {
            return Err(differs());
        }
        done += length as u64;
        progress(done);
    }
    match states(copy, other).map_err(unsure)? == before {
        true => Ok(before),
        false => Err(changed()),
    }
}

pub(crate) fn changed() -> Failure {
    Failure::new("One of the two files changed just now.", "")
}
