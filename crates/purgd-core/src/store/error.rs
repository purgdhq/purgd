use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rusqlite::ErrorCode;

use super::is_full;
use crate::failure::Failure;

#[derive(Debug)]
pub enum StoreError {
    Create { path: PathBuf, source: io::Error },
    Full,
    Newer,
    Damaged { path: PathBuf },
    Database(rusqlite::Error),
}

impl StoreError {
    pub(super) fn explained(self, path: &Path) -> Self {
        if let Self::Database(error) = &self
            && let Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) =
                error.sqlite_error_code()
        {
            let path = path.to_owned();
            return Self::Damaged { path };
        }
        // SQLite doesn't always say that the disk is full, such as when it can't create a file or
        // the user has a quota.
        let is_unclear = matches!(&self, Self::Database(error) if matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::CannotOpen | ErrorCode::SystemIoFailure)
        ));
        match is_unclear && !has_room(&path.with_extension("test")) {
            true => Self::Full,
            false => self,
        }
    }
}

/// Tries it with more than what SQLite writes at once.
fn has_room(path: &Path) -> bool {
    let _ = fs::remove_file(path);
    let file = File::create_new(path);
    let written = file.and_then(|mut file| {
        file.write_all(&[1; 1 << 16])?;
        file.sync_all()
    });
    let _ = fs::remove_file(path);
    !written.is_err_and(|error| is_full(&error))
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DiskFull) => Self::Full,
            _ => Self::Database(error),
        }
    }
}

impl From<&StoreError> for Failure {
    fn from(error: &StoreError) -> Self {
        let (error, next) = match error {
            StoreError::Full => (
                "The disk is full, so purgd's history can't be saved.",
                "Free some space first.",
            ),
            StoreError::Newer => (
                "purgd's history is from a newer version.",
                "Update purgd to use it.",
            ),
            StoreError::Create { path, source } => {
                let error = format!("Can't create {}: {source}.", path.display());
                return Self::new(error, "Check that you may write there.");
            }
            StoreError::Damaged { path } => {
                let next = format!(
                    "Move {} elsewhere to start a new one. You lose the list of what was cleaned and what you looked at, but nothing in the Trash.",
                    path.display()
                );
                return Self::new("purgd's history is damaged.", next);
            }
            StoreError::Database(error) => match error.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => (
                    "purgd's history is in use by another purgd.",
                    "Try again when it is done.",
                ),
                _ => {
                    let error = format!("Can't use purgd's history: {error}.");
                    return Self::new(error, "Check its permissions.");
                }
            },
        };
        Self::new(error, next)
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::from(&error)
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Failure::from(self).fmt(f)
    }
}

impl std::error::Error for StoreError {}
