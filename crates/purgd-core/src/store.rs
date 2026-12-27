//! What did earlier scans find? A database in the user's data folder, and the
//! only thing that purgd writes during a scan.

use std::ffi::OsString;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{env, fmt};

use rusqlite::TransactionBehavior::Immediate;
use rusqlite::{Connection, ErrorCode, Params, Row, params};
use serde::Serialize;

use crate::assess::Finding;
use crate::platform::{FileId, Mount, MountKind, mount_holding};
use crate::walker::{Folder, Scan, Totals, now};

/// One step per version of the database. Add new steps at the end and never
/// change one that was released.
const MIGRATIONS: [&str; 3] = [
    include_str!("store/1.sql"),
    include_str!("store/2.sql"),
    include_str!("store/3.sql"),
];

/// How many finished scans are kept.
const KEEP: u32 = 10;

/// How many of those keep their folders, files and paths, which take up nearly all
/// the space. Older ones only keep their row in `scans`.
const KEEP_DETAILS: u32 = 2;

type Result<T, E = StoreError> = std::result::Result<T, E>;

pub struct Store {
    db: Connection,
    /// Tells what was done together.
    run: i64,
}

#[derive(Debug)]
pub struct Saved {
    pub scan: i64,
    /// Whether old scans could be removed. The new one is saved either way.
    pub pruned: Result<()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// In seconds since 1970, like `finished`.
    pub started: i64,
    pub finished: i64,
    pub totals: Totals,
    pub folders: u64,
    pub large_files: u64,
    pub projects: u64,
    pub boundaries: u64,
    pub subvolumes: u64,
    /// Including those in sensitive folders.
    pub unreadable: u64,
}

/// Something that was done to files, or refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    /// In seconds since 1970.
    pub time: i64,
    /// `clean` (moved to the Trash), `restore` or `delete`.
    pub what: String,
    /// Where it was before it was in the Trash.
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    /// Its name in the Trash.
    #[serde(skip)]
    pub name: Option<OsString>,
    /// Only those of a `delete` are free again.
    pub bytes: u64,
    /// `done`, or why not.
    pub result: String,
    /// What it was, for a `clean`.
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
    NoHome,
    Create { path: PathBuf, source: io::Error },
    Newer,
    Database(rusqlite::Error),
}

impl Store {
    /// Where the database belongs for this user.
    pub fn default_path() -> Result<PathBuf> {
        // The spec says to ignore relative paths.
        let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        let data = data.filter(|path| path.is_absolute());
        let in_home = || Some(env::home_dir()?.join(".local/share"));
        let data = data.or_else(in_home).ok_or(StoreError::NoHome)?;
        Ok(data.join("purgd/purgd.db"))
    }

    /// Opens the database, and creates it if there is none. `mounts` are all mounts.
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
        // `auto_vacuum` only works if it is set before anything is written. It gives
        // space back without a copy of the database, which VACUUM needs.
        db.execute_batch(&format!(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = {journal};
             PRAGMA temp_store = MEMORY;
             PRAGMA foreign_keys = ON;"
        ))?;
        migrate(&mut db)?;
        let run = SystemTime::UNIX_EPOCH.elapsed();
        let run = run.map_or(0, |time| time.as_nanos() as i64);
        Ok(Self { db, run })
    }

    /// Saves all of a scan or nothing, then removes old scans.
    pub fn save(&mut self, scan: &Scan) -> Result<Saved> {
        let id = self.insert(scan)?;
        let pruned = self.prune(id);
        Ok(Saved { scan: id, pruned })
    }

    fn insert(&mut self, scan: &Scan) -> Result<i64> {
        let tx = self.db.transaction_with_behavior(Immediate)?;
        let status = if scan.stopped { "stopped" } else { "done" };
        let unreadable = scan.unreadable.len() + scan.unreadable_sensitive;
        tx.execute(
            "INSERT INTO scans (started, finished, status, folders, large_files, projects,
                boundaries, subvolumes, unreadable) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                scan.started,
                scan.finished,
                status,
                scan.folders.len() as i64,
                scan.large_files.len() as i64,
                scan.projects.len() as i64,
                scan.boundaries.len() as i64,
                scan.subvolumes.len() as i64,
                unreadable as i64
            ],
        )?;
        let id = tx.last_insert_rowid();

        let folders = (0u32..).zip(&scan.folders).map(|(i, folder)| {
            let (parent, name) = (folder.parent, folder.name.as_bytes());
            let (t, newest) = (folder.totals, folder.totals.newest);
            let (disk, apparent, files) = (t.disk as i64, t.apparent as i64, t.files as i64);
            let (sensitive, (device, inode)) = (folder.sensitive, signed(folder.id));
            (
                id, i, parent, name, disk, apparent, files, newest, sensitive, device, inode,
            )
        });
        insert_all(&tx, "folders VALUES (?,?,?,?,?,?,?,?,?,?,?)", folders)?;
        let large_files = scan.large_files.iter().map(|file| {
            let (path, (device, inode)) = (file.path.as_os_str().as_bytes(), signed(file.id));
            (id, path, file.disk as i64, file.modified, device, inode)
        });
        insert_all(&tx, "large_files VALUES (?,?,?,?,?,?)", large_files)?;
        let projects = scan.projects.iter();
        let projects = projects.map(|project| (id, project.folder, project.markers.join(" ")));
        insert_all(&tx, "projects VALUES (?,?,?)", projects)?;
        for (kind, paths) in [
            ("boundary", &scan.boundaries),
            ("subvolume", &scan.subvolumes),
            ("unreadable", &scan.unreadable),
        ] {
            let rows = paths
                .iter()
                .map(|path| (id, kind, path.as_os_str().as_bytes()));
            insert_all(&tx, "paths VALUES (?,?,?)", rows)?;
        }

        tx.execute(
            "UPDATE scans SET (disk, apparent, files, newest) =
                (SELECT ifnull(sum(disk), 0), ifnull(sum(apparent), 0), ifnull(sum(files), 0),
                    ifnull(max(newest), 0) FROM folders WHERE scan = id AND parent IS NULL)
             WHERE id = ?",
            [id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Keeps the latest finished scans, and `saved`, which may be a stopped one.
    fn prune(&mut self, saved: i64) -> Result<()> {
        let older_than = |keep| {
            format!(
                "(SELECT id FROM scans WHERE id != {saved} AND id NOT IN
                    (SELECT id FROM scans WHERE status = 'done' ORDER BY id DESC LIMIT {keep}))"
            )
        };
        let old = older_than(KEEP_DETAILS);
        for table in ["folders", "large_files", "projects", "paths"] {
            self.db
                .execute(&format!("DELETE FROM {table} WHERE scan IN {old}"), [])?;
        }
        let old = older_than(KEEP);
        self.db
            .execute(&format!("DELETE FROM scans WHERE id IN {old}"), [])?;
        // Frees one page per step.
        let mut vacuum = self.db.prepare("PRAGMA incremental_vacuum")?;
        let mut pages = vacuum.query([])?;
        while pages.next()?.is_some() {}
        // Until this, the space is only given back in the write-ahead log.
        Ok(self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?)
    }

    /// The latest scan that was not stopped early.
    pub fn latest(&self) -> Result<Option<i64>> {
        let query = "SELECT max(id) FROM scans WHERE status = 'done'";
        Ok(self.db.query_row(query, [], |row| row.get(0))?)
    }

    pub fn summary(&self, scan: i64) -> Result<Summary> {
        let query = "SELECT disk, apparent, files, newest, started, finished, folders,
            large_files, projects, boundaries, subvolumes, unreadable FROM scans WHERE id = ?";
        Ok(self.db.query_row(query, [scan], |row| {
            Ok(Summary {
                totals: totals(row)?,
                started: row.get(4)?,
                finished: row.get(5)?,
                folders: number(row, 6)?,
                large_files: number(row, 7)?,
                projects: number(row, 8)?,
                boundaries: number(row, 9)?,
                subvolumes: number(row, 10)?,
                unreadable: number(row, 11)?,
            })
        })?)
    }

    /// The folders inside a folder with their indexes, largest first. The roots if
    /// `parent` is `None`. Only the latest two scans still have folders.
    pub fn children(&self, scan: i64, parent: Option<u32>) -> Result<Vec<(u32, Folder)>> {
        let mut query = self.db.prepare(
            "SELECT disk, apparent, files, newest, folder, name, sensitive, device, inode
             FROM folders WHERE scan = ? AND parent IS ? ORDER BY disk DESC, name",
        )?;
        let rows = query.query_map(params![scan, parent], |row| {
            let folder = Folder {
                name: OsString::from_vec(row.get(5)?).into(),
                id: (number(row, 7)?, number(row, 8)?),
                parent,
                totals: totals(row)?,
                sensitive: row.get(6)?,
            };
            Ok((row.get(4)?, folder))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The full path of a folder.
    pub fn path(&self, scan: i64, folder: u32) -> Result<PathBuf> {
        let query = "SELECT parent, name FROM folders WHERE scan = ? AND folder = ?";
        let mut query = self.db.prepare(query)?;
        let (mut next, mut names) = (Some(folder), Vec::new());
        while let Some(folder) = next {
            let row = query.query_row((scan, folder), |row| Ok((row.get(0)?, row.get(1)?)))?;
            next = row.0;
            names.push(OsString::from_vec(row.1));
        }
        Ok(names.iter().rev().collect())
    }
}

impl Store {
    /// Adds an action, or replaces the one in this row. Returns the row.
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

    /// Everything that was done, oldest first.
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

    /// The other way around. `None` if it isn't a time.
    pub(crate) fn unix_time(&self, local: &str) -> Option<i64> {
        let query = "SELECT CAST(strftime('%s', ?, 'utc') AS INTEGER)";
        self.db.query_row(query, [local], |row| row.get(0)).ok()?
    }
}

/// Creates the file so that only this user can read it: it lists what is on their
/// disk. SQLite gives its extra files the same permissions. Returns the real path
/// of the folder.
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

fn insert_all(db: &Connection, table: &str, rows: impl Iterator<Item: Params>) -> Result<()> {
    let mut insert = db.prepare(&format!("INSERT INTO {table}"))?;
    for row in rows {
        insert.execute(row)?;
    }
    Ok(())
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

/// From the first four columns.
fn totals(row: &Row) -> rusqlite::Result<Totals> {
    Ok(Totals {
        disk: number(row, 0)?,
        apparent: number(row, 1)?,
        files: number(row, 2)?,
        newest: row.get(3)?,
    })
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
            Self::NoHome => "Can't find your home folder. Set HOME and try again.",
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
