//! Which parts of a file share their space with other files. Btrfs and XFS can do that
//! for copies and snapshots.
//!
//! The only `unsafe` in purgd, as there is no safe function for this ioctl.
#![allow(unsafe_code)]

use std::fs::File;

use rustix::io::Result;
use rustix::ioctl::{Opcode, Updater, ioctl, opcode};

/// The kernel's `struct fiemap`, without the list at its end.
#[repr(C)]
#[derive(Default)]
struct Header {
    start: u64,
    length: u64,
    flags: u32,
    found: u32,
    capacity: u32,
    reserved: u32,
}

/// The kernel's `struct fiemap_extent`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Extent {
    start: u64,
    physical: u64,
    length: u64,
    reserved: [u64; 2],
    flags: u32,
    reserved_too: [u32; 3],
}

const CAPACITY: usize = 64;

#[repr(C)]
struct Request {
    header: Header,
    extents: [Extent; CAPACITY],
}

/// `FS_IOC_FIEMAP`. Its number has the size of the header alone.
const FIEMAP: Opcode = opcode::read_write::<Header>(b'f', 11);
const LAST: u32 = 0x1;
const SHARED: u32 = 0x2000;

/// How many bytes of a file are also used elsewhere. Doesn't read what is in it.
pub fn shared_bytes(file: &File) -> Result<u64> {
    let mut shared = 0;
    each_extent(file, |length, flags| {
        shared += if flags & SHARED == 0 { 0 } else { length };
    })?;
    Ok(shared)
}

fn each_extent(file: &File, mut look: impl FnMut(u64, u32)) -> Result<()> {
    let mut start = 0;
    loop {
        let mut request = Request {
            header: Header {
                start,
                length: u64::MAX - start,
                capacity: CAPACITY as u32,
                ..Header::default()
            },
            extents: [Extent::default(); CAPACITY],
        };
        // SAFETY: `Request` has the layout that the kernel expects for this number, and
        // `capacity` is the length of its list, so the kernel writes only inside it.
        unsafe { ioctl(file, Updater::<FIEMAP, _>::new(&mut request))? };
        let found = &request.extents[..CAPACITY.min(request.header.found as usize)];
        for extent in found {
            look(extent.length, extent.flags);
        }
        match found.last() {
            // Always further, whatever a filesystem says, so that this ends.
            Some(last) if last.flags & LAST == 0 && last.start >= start && last.length > 0 => {
                start = last.start.saturating_add(last.length);
            }
            _ => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};
    use std::os::unix::fs::FileExt;

    /// As in the kernel's `linux/fiemap.h`.
    #[test]
    fn the_layout_is_the_same_as_the_kernels() {
        assert_eq!((size_of::<Header>(), size_of::<Extent>()), (32, 56));
        // 8, except on 32-bit x86.
        let align = align_of::<u64>();
        assert_eq!((align_of::<Header>(), align_of::<Extent>()), (align, align));
        let header = [
            offset_of!(Header, start),
            offset_of!(Header, length),
            offset_of!(Header, flags),
            offset_of!(Header, found),
            offset_of!(Header, capacity),
        ];
        assert_eq!(header, [0, 8, 16, 20, 24]);
        let extent = [
            offset_of!(Extent, start),
            offset_of!(Extent, length),
            offset_of!(Extent, flags),
        ];
        assert_eq!(extent, [0, 16, 40]);
        assert_eq!(offset_of!(Request, extents), 32);
    }

    #[test]
    fn every_extent_is_found() {
        // `/tmp` is often in memory, where files have no extents.
        let folder = std::env::current_exe().unwrap();
        let fixture = purgd_fixtures::Fixture::new_in(folder.parent().unwrap()).unwrap();
        let file = File::create(fixture.root().join("file")).unwrap();
        // With holes, so that nothing can be joined, and more than fit in one request.
        for i in 0..150 {
            file.write_all_at(&[1; 4096], i * 65536).unwrap();
        }
        file.sync_all().unwrap();
        let (mut count, mut bytes) = (0, 0);
        let result = each_extent(&file, |length, _| {
            count += 1;
            bytes += length;
        });
        if result == Err(rustix::io::Errno::OPNOTSUPP) {
            eprintln!("skipped: no extents on this filesystem");
            return;
        }
        result.unwrap();
        assert_eq!((count, bytes), (150, 150 * 4096));
        assert_eq!(shared_bytes(&file), Ok(0));
    }
}
