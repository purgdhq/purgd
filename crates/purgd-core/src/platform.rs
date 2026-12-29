//! Parsers take text and readers take a root folder, so that tests can use samples.

mod distro;
mod files;
mod home;
mod mounts;
mod open_files;

use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

use crate::failure::Failure;

pub use distro::{Distro, Family};
pub use files::FileId;
pub(crate) use files::{BLOCK, FileState, device_number, id_of, on_disk};
pub use home::Home;
pub use mounts::{Mount, MountKind, Space, current_mounts, parse_mounts, space};
pub(crate) use mounts::{is_local_disk, mount_holding, other_places, unescape};
pub use open_files::OpenFiles;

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

impl From<&PlatformError> for Failure {
    fn from(error: &PlatformError) -> Self {
        match error {
            PlatformError::Read { path, source } => Self::new(
                format!("Can't read {}: {source}.", path.display()),
                "Check that it exists and that you are allowed to read it.",
            ),
            PlatformError::BadMount { line } => Self::new(
                format!("Can't understand this line in the list of mounted filesystems: {line:?}."),
                "Please report it as a purgd bug.",
            ),
        }
    }
}

impl From<PlatformError> for Failure {
    fn from(error: PlatformError) -> Self {
        Self::from(&error)
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl std::error::Error for PlatformError {}
