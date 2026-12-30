use rustix::io::Errno;

use crate::failure::Failure;
use crate::store::StoreError;

#[derive(Debug)]
pub enum TrashError {
    BadPath,
    InTrash,
    Symlink,
    OtherDrive,
    NoTrash(Errno),
    Exists,
    NoParent,
    NoOrigin,
    Changed,
    ChangedSinceScan,
    Gone,
    Denied,
    OldKernel,
    Other(Errno),
    /// Nothing was done.
    Log(StoreError),
}

impl From<Errno> for TrashError {
    fn from(error: Errno) -> Self {
        match error {
            Errno::LOOP => Self::Symlink,
            Errno::XDEV => Self::OtherDrive,
            Errno::EXIST => Self::Exists,
            Errno::NOENT => Self::Gone,
            Errno::ACCESS | Errno::PERM => Self::Denied,
            Errno::NOSYS => Self::OldKernel,
            _ => Self::Other(error),
        }
    }
}

impl From<&TrashError> for Failure {
    fn from(error: &TrashError) -> Self {
        let (error, next) = match error {
            TrashError::BadPath => ("Not a full path to a file or folder.", ""),
            TrashError::InTrash => ("It's in the Trash, or the Trash is in it.", ""),
            TrashError::Symlink => (
                "It is or goes through a symlink.",
                "Use the real path instead.",
            ),
            TrashError::OtherDrive => (
                "It's on another drive; purgd only moves to the Trash on your home drive.",
                "",
            ),
            TrashError::Exists => (
                "A file already exists there; rename it or move it first.",
                "",
            ),
            TrashError::NoParent => ("The folder it was in is gone.", "Create that first."),
            TrashError::NoOrigin => (
                "The Trash doesn't say where it was.",
                "Move it out yourself.",
            ),
            TrashError::Changed => ("It's something else now.", "List the Trash again."),
            TrashError::ChangedSinceScan => ("It's something else now.", "Scan again."),
            TrashError::Gone => ("It no longer exists.", ""),
            TrashError::Denied => (
                "You may not change it.",
                "Check who owns it and its folder.",
            ),
            TrashError::OldKernel => ("purgd needs Linux 5.6 or newer to clean safely.", ""),
            TrashError::NoTrash(error) => {
                let error = format!("Your Trash can't be used: {error}.");
                return Self::new(error, "Check its permissions.");
            }
            TrashError::Other(error) => {
                return Self::new(format!("It can't be changed: {error}."), "");
            }
            TrashError::Log(error) => {
                let next = error.to_string();
                return Self::new("Not done, as it can't be logged.", next);
            }
        };
        Self::new(error, next)
    }
}

impl From<TrashError> for Failure {
    fn from(error: TrashError) -> Self {
        Self::from(&error)
    }
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl std::error::Error for TrashError {}
