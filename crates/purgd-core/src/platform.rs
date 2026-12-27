//! Where am I? The distro, the mounted filesystems and the files in use.
//!
//! Everything here only reads. Parsers take text and readers take a root
//! folder, so tests can use samples; the `current` functions use this machine.

mod distro;
mod mounts;
mod open_files;
mod zpool;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

pub use distro::{Distro, Family};
pub use mounts::{Mount, MountKind, current_mounts, mark_removable, parse_mounts};
pub use open_files::{DeletedFile, FileId, OpenFiles};

#[derive(Debug)]
pub enum PlatformError {
    Read { path: PathBuf, source: io::Error },
    BadMount { line: String },
}

impl PlatformError {
    fn read(path: &Path, source: io::Error) -> Self {
        Self::Read {
            path: path.to_owned(),
            source,
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(
                f,
                "Can't read {}: {source}. Check that it exists and that you are allowed to read it.",
                path.display()
            ),
            Self::BadMount { line } => write!(
                f,
                "Can't understand this line in the list of mounted filesystems: {line:?}. \
                 Please report it as a purgd bug."
            ),
        }
    }
}

impl std::error::Error for PlatformError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::BadMount { .. } => None,
        }
    }
}
