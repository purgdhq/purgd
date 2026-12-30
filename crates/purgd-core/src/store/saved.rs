//! Where the last scans found something, for the next clean.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use rusqlite::params;

use super::{Result, Store, bytes, number};
use crate::engine::NoRow;
use crate::hidden::Hidden;
use crate::walker::DAY;

/// Where a scan found something. It never says what, as that is judged again.
#[derive(Default)]
pub(crate) struct SavedScan {
    /// What was scanned. Empty for everything.
    pub folder: PathBuf,
    pub time: i64,
    /// Of [`Catalog::fingerprint`](crate::catalog::Catalog::fingerprint).
    pub knowledge: u64,
    pub items: BTreeSet<PathBuf>,
    pub hidden: Hidden,
    pub no_row: NoRow,
}

impl SavedScan {
    fn covers(&self, folder: &Path) -> bool {
        // Every path starts with an empty one.
        folder.starts_with(&self.folder)
    }
}

impl Store {
    /// Replaces the scan of the same place. One of everything replaces all, but one folder stands
    /// next to it.
    pub(crate) fn save_scan(&self, scan: &SavedScan) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for table in ["saved_scans", "places"] {
            let query = format!("DELETE FROM {table} WHERE ? = x'' OR folder != x''");
            tx.execute(&query, [bytes(&scan.folder)])?;
        }
        let hidden = serde_json::to_string(&scan.hidden).unwrap_or_default();
        let no_row = serde_json::to_string(&scan.no_row).unwrap_or_default();
        tx.execute(
            "INSERT INTO saved_scans (folder, time, knowledge, hidden, no_row)
                VALUES (?, ?, ?, ?, ?)",
            params![
                bytes(&scan.folder),
                scan.time,
                scan.knowledge as i64,
                hidden,
                no_row,
            ],
        )?;
        let mut add = tx.prepare("INSERT OR REPLACE INTO places VALUES (?, ?)")?;
        for path in &scan.items {
            add.execute([bytes(&scan.folder), bytes(path)])?;
        }
        drop(add);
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
        let query = "SELECT folder, time, hidden, knowledge, no_row FROM saved_scans
            ORDER BY time DESC";
        let mut query = self.db.prepare(query)?;
        let rows = query.query_map([], |row| {
            let (hidden, no_row): (String, String) = (row.get(2)?, row.get(4)?);
            Ok(SavedScan {
                folder: OsString::from_vec(row.get(0)?).into(),
                time: row.get(1)?,
                knowledge: number(row, 3)?,
                hidden: serde_json::from_str(&hidden).unwrap_or_default(),
                no_row: serde_json::from_str(&no_row).unwrap_or_default(),
                items: BTreeSet::new(),
            })
        })?;
        let scans = rows.collect::<Result<Vec<_>, _>>()?.into_iter();
        // A time that is still to come says nothing.
        let mut scans = scans.filter(|scan| (0..DAY).contains(&(now - scan.time)));
        let Some(mut scan) = scans.find(|scan| scan.covers(folder) && scan.knowledge == knowledge)
        else {
            return Ok(None);
        };
        let query = "SELECT path FROM places WHERE folder = ?";
        let mut query = self.db.prepare(query)?;
        let rows = query.query_map([bytes(&scan.folder)], |row| {
            Ok(PathBuf::from(OsString::from_vec(row.get(0)?)))
        })?;
        scan.items = rows.collect::<Result<_, _>>()?;
        Ok(Some(scan))
    }

    /// Something is back at this path, which the saved scans didn't see.
    pub(crate) fn add_place(&self, path: &Path) -> Result<()> {
        let mut query = self.db.prepare("SELECT folder FROM saved_scans")?;
        let folders = query.query_map([], |row| Ok(OsString::from_vec(row.get(0)?)))?;
        for folder in folders.collect::<Result<Vec<_>, _>>()? {
            if path.starts_with(&folder) {
                self.db.execute(
                    "INSERT OR REPLACE INTO places VALUES (?, ?)",
                    [folder.as_bytes(), bytes(path)],
                )?;
            }
        }
        Ok(())
    }
}
