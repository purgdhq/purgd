//! Parsers take text and readers take a root folder, so that tests can use samples.

mod distro;
mod home;
mod mounts;
mod open_files;

use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

pub use distro::{Distro, Family};
pub use home::Home;
pub use mounts::{Mount, MountKind, Space, current_mounts, parse_mounts, space};
pub(crate) use mounts::{is_local_disk, mount_holding, other_places, unescape};
pub use open_files::{FileId, OpenFiles};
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
