//! The only thing that purgd writes during a scan.

use std::ffi::OsString;
use std::fmt;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::TransactionBehavior::Immediate;
use rusqlite::{Connection, ErrorCode, Row, params};
use serde::Serialize;

use crate::assess::Finding;
use crate::platform::{FileId, Mount, MountKind, mount_holding};
use crate::walker::now;

/// Add new steps at the end and never change one that was released.
const MIGRATIONS: [&str; 4] = [
    include_str!("store/1.sql"),
    include_str!("store/2.sql"),
    include_str!("store/3.sql"),
    include_str!("store/4.sql"),
];

type Result<T, E = StoreError> = std::result::Result<T, E>;

pub struct Store {
    db: Connection,
    run: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    pub time: i64,
    /// `clean` (moved to the Trash), `restore` or `delete`.
    pub what: String,
    /// Where it was before it was in the Trash.
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    #[serde(skip)]
    pub name: Option<OsString>,
    /// Only those of a `delete` are free again.
    pub bytes: u64,
    /// `done`, or why not.
    pub result: String,
    /// Only for a `clean`.
    pub item: Option<String>,
    /// Why the log doesn't say that this was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlogged: Option<String>,
    /// The same for everything that was done together.
    #[serde(skip)]
    pub run: i64,
}

impl Action {
    pub(crate) fn new(what: &str, path: &Path, bytes: u64, result: &str) -> Self {
        Self {
            time: now(),
            what: what.to_owned(),
            path: path.to_owned(),
            name: None,
            bytes,
            result: result.to_owned(),
            item: None,
            unlogged: None,
            run: 0,
        }
    }
}

#[derive(Debug)]
pub enum StoreError {
    Create { path: PathBuf, source: io::Error },
    Newer,
    Database(rusqlite::Error),
}

impl Store {
    pub fn open(path: &Path, mounts: &[Mount]) -> Result<Self> {
        let folder = create_private(path).map_err(|source| StoreError::Create {
            path: path.to_owned(),
            source,
        })?;
        // A write-ahead log needs memory that all users of the database share, which
        // computers on a network don't have.
        let on_network =
            mount_holding(mounts, &folder).is_some_and(|m| m.kind == MountKind::Network);
        let journal = if on_network { "DELETE" } else { "WAL" };
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(&format!(
            "PRAGMA journal_mode = {journal};
             PRAGMA temp_store = MEMORY;"
        ))?;
        migrate(&mut db)?;
        let run = SystemTime::UNIX_EPOCH.elapsed();
        let run = run.map_or(0, |time| time.as_nanos() as i64);
        Ok(Self { db, run })
    }

    /// What a scan added up to. Not what it found: that would be a list of the user's folders.
    pub fn add_scan(&self, used: u64, safe: u64, review: u64, kept: u64) -> Result<()> {
        let sizes = [used, safe, review, kept].map(|bytes| bytes as i64);
        let [used, safe, review, kept] = sizes;
        self.db.execute(
            "INSERT INTO scans VALUES (?, ?, ?, ?, ?)",
            params![now(), used, safe, review, kept],
        )?;
        Ok(())
    }

    /// Replaces the action in this row, if there is one. Returns the row.
    pub(crate) fn log(&self, row: Option<i64>, action: &Action) -> Result<i64> {
        self.db.execute(
            "INSERT OR REPLACE INTO actions (id, time, what, path, name, bytes, result, item, run)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row,
                action.time,
                action.what,
                action.path.as_os_str().as_bytes(),
                action.name.as_ref().map(|name| name.as_bytes()),
                action.bytes as i64,
                action.result,
                action.item,
                self.run,
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Oldest first.
    pub fn actions(&self) -> Result<Vec<Action>> {
        let query =
            "SELECT time, what, path, name, bytes, result, item, run FROM actions ORDER BY id";
        let mut query = self.db.prepare(query)?;
        let rows = query.query_map([], |row| {
            Ok(Action {
                time: row.get(0)?,
                what: row.get(1)?,
                path: OsString::from_vec(row.get(2)?).into(),
                name: row.get::<_, Option<_>>(3)?.map(OsString::from_vec),
                bytes: number(row, 4)?,
                result: row.get(5)?,
                item: row.get(6)?,
                unlogged: None,
                run: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Remembers that the user looked at this, until it changes or is cleaned.
    pub fn add_reviewed(&self, finding: &Finding) -> Result<()> {
        let (device, inode) = signed(finding.id);
        let path = finding.path.as_os_str().as_bytes();
        self.db.execute(
            "INSERT OR REPLACE INTO reviewed VALUES (?, ?, ?, ?, ?)",
            params![path, device, inode, finding.freed as i64, finding.newest],
        )?;
        Ok(())
    }

    pub fn is_reviewed(&self, finding: &Finding) -> Result<bool> {
        let (device, inode) = signed(finding.id);
        let path = finding.path.as_os_str().as_bytes();
        let query = "SELECT count(*) FROM reviewed WHERE (path, device, inode, bytes, newest) = (?, ?, ?, ?, ?)";
        let values = params![path, device, inode, finding.freed as i64, finding.newest];
        Ok(self.db.query_row(query, values, |row| row.get(0))?)
    }

    pub(crate) fn remove_reviewed(&self, path: &Path) -> Result<()> {
        let path = path.as_os_str().as_bytes();
        self.db
            .execute("DELETE FROM reviewed WHERE path = ?", [path])?;
        Ok(())
    }

    /// `2026-12-31T23:59:59` in the user's time zone. Rust itself only knows UTC.
    pub(crate) fn local_time(&self, time: i64) -> Result<String> {
        let query = "SELECT strftime('%Y-%m-%dT%H:%M:%S', ?, 'unixepoch', 'localtime')";
        Ok(self.db.query_row(query, [time], |row| row.get(0))?)
    }

    pub(crate) fn unix_time(&self, local: &str) -> Option<i64> {
        let query = "SELECT CAST(strftime('%s', ?, 'utc') AS INTEGER)";
        self.db.query_row(query, [local], |row| row.get(0)).ok()?
    }
}

/// Only this user can read it: it lists what is on their disk. SQLite gives its extra files the
/// same permissions. Returns the real path of the folder.
fn create_private(path: &Path) -> io::Result<PathBuf> {
    let (mut folder, mut file) = (DirBuilder::new(), OpenOptions::new());
    folder.recursive(true).mode(0o700);
    let parent = path.parent().unwrap_or(path);
    folder.create(parent)?;
    // Never opens one that exists: closing it again would drop the locks that
    // SQLite holds on it elsewhere in this program.
    let result = file.write(true).create_new(true).mode(0o600).open(path);
    match result {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => parent.canonicalize(),
    }
}

fn migrate(db: &mut Connection) -> Result<()> {
    let version = |db: &Connection| db.query_row("PRAGMA user_version", [], |row| number(row, 0));
    let latest = MIGRATIONS.len() as u64;
    if version(db)? < latest {
        let tx = db.transaction_with_behavior(Immediate)?;
        // Read again, as another purgd may have just done some.
        let done = version(&tx)?;
        for (step, sql) in (1..).zip(MIGRATIONS).filter(|(step, _)| *step > done) {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", step as i64)?;
        }
        tx.commit()?;
        // Gives back the space of what was dropped. If this fails, new rows use it.
        let _ = db.execute_batch("VACUUM");
    }
    if version(db)? > latest {
        return Err(StoreError::Newer);
    }
    Ok(())
}

/// SQLite has no unsigned numbers, so they are stored with the same bits.
fn number(row: &Row, column: usize) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(column)? as u64)
}

fn signed((device, inode): FileId) -> (i64, i64) {
    (device as i64, inode as i64)
}

impl StoreError {
    pub(crate) fn is_disk_full(&self) -> bool {
        matches!(self, Self::Database(error) if error.sqlite_error_code() == Some(ErrorCode::DiskFull))
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Newer => "The scan history is from a newer purgd. Update purgd to use it.",
            Self::Create { path, source } => {
                let path = path.display();
                return write!(
                    f,
                    "Can't create {path}: {source}. Check that you may write there."
                );
            }
            Self::Database(error) => match error.sqlite_error_code() {
                Some(ErrorCode::DiskFull) => {
                    "The disk is full, so the scan history can't be saved. Free some space first."
                }
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                    "The scan history is in use by another purgd. Try again when it is done."
                }
                Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                    "The scan history is damaged. Move purgd.db elsewhere and scan again."
                }
                _ => {
                    return write!(
                        f,
                        "Can't use the scan history: {error}. Check its permissions."
                    );
                }
            },
        };
        f.write_str(text)
    }
}

impl std::error::Error for StoreError {}
