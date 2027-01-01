//! What the last scans found, for the next clean.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rusqlite::params;

use super::{Result, Store, bytes, number};
use crate::walker::DAY;

/// Only to show it. Everything is judged again before the question.
pub(crate) struct SavedScan {
    /// What was scanned. Empty for everything.
    pub folder: PathBuf,
    pub time: i64,
    /// Of [`Catalog::fingerprint`](crate::catalog::Catalog::fingerprint).
    pub knowledge: u64,
    pub found: String,
}

impl Store {
    /// Replaces the scan of the same place. One of everything replaces all, but one folder stands
    /// next to it.
    pub(crate) fn save_scan(&self, scan: &SavedScan) -> Result<()> {
        let (tx, folder) = (self.db.unchecked_transaction()?, bytes(&scan.folder));
        let query = "DELETE FROM saved_scans WHERE ? = x'' OR folder != x''";
        tx.execute(query, [folder])?;
        tx.execute(
            "INSERT INTO saved_scans (folder, time, knowledge, found) VALUES (?, ?, ?, ?)",
            params![folder, scan.time, scan.knowledge as i64, scan.found],
        )?;
        Ok(tx.commit()?)
    }

    /// The newest scan that covers this folder, or everything if it is empty. Only one that was made
    /// with the same knowledge.
    pub(crate) fn saved_scan(
        &self,
        folder: &Path,
        now: i64,
        knowledge: u64,
    ) -> Result<Option<SavedScan>> {
        let mut scans = self.saved_scans()?.into_iter();
        Ok(scans.find(|scan| {
            // A time that is still to come says nothing. Every path starts with an empty one.
            let is_new = (0..DAY).contains(&(now - scan.time));
            is_new && scan.knowledge == knowledge && folder.starts_with(&scan.folder)
        }))
    }

    /// The newest first.
    pub(crate) fn saved_scans(&self) -> Result<Vec<SavedScan>> {
        let query = "SELECT folder, time, knowledge, found FROM saved_scans ORDER BY time DESC";
        let mut query = self.db.prepare(query)?;
        let rows = query.query_map([], |row| {
            Ok(SavedScan {
                folder: OsString::from_vec(row.get(0)?).into(),
                time: row.get(1)?,
                knowledge: number(row, 2)?,
                found: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The same scan, with less in it.
    pub(crate) fn update_scan(&self, scan: &SavedScan) -> Result<()> {
        let query = "UPDATE saved_scans SET found = ? WHERE folder = ? AND time = ?";
        let values = params![scan.found, bytes(&scan.folder), scan.time];
        self.db.execute(query, values)?;
        Ok(())
    }

    /// Something is back that they didn't see.
    pub(crate) fn forget_scans(&self) -> Result<()> {
        self.db.execute("DELETE FROM saved_scans", [])?;
        Ok(())
    }
}
