//! Where am I? The distro, the mounted filesystems and the files in use.
//!
//! Everything here only reads. Parsers take text and readers take a root
//! folder, so tests can use samples; the `current` functions use this machine.

mod distro;
mod home;
mod mounts;
mod open_files;

use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

pub use distro::{Distro, Family};
pub use home::Home;
pub use mounts::{Mount, MountKind, current_mounts, parse_mounts};
pub(crate) use mounts::{mount_holding, other_places};
pub use open_files::{DeletedFile, FileId, OpenFiles};
pub(crate) use open_files::{device_number, id_of};

#[derive(Debug)]
pub enum PlatformError {
    Read { path: PathBuf, source: io::Error },
    BadMount { line: String },
}

fn read_file(path: &Path) -> Result<Vec<u8>, PlatformError> {
    fs::read(path).map_err(|source| PlatformError::Read {
        path: path.to_owned(),
        source,
    })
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

impl std::error::Error for PlatformError {}
