//! The only thing that purgd writes during a scan.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::TransactionBehavior::Immediate;
use rusqlite::{Connection, ErrorCode, Row, params};
use serde::{Serialize, Serializer};

use crate::apps::{App, Logged};
use crate::assess::Finding;
use crate::engine::NoRow;
use crate::failure::Failure;
use crate::hidden::Hidden;
use crate::walker::{DAY, clock, now};

/// Add new steps at the end and never change one that was released.
const MIGRATIONS: [&str; 10] = [
    include_str!("store/1.sql"),
    include_str!("store/2.sql"),
    include_str!("store/3.sql"),
    include_str!("store/4.sql"),
    include_str!("store/5.sql"),
    include_str!("store/6.sql"),
    include_str!("store/7.sql"),
    include_str!("store/8.sql"),
    include_str!("store/9.sql"),
    include_str!("store/10.sql"),
];

type Result<T, E = StoreError> = std::result::Result<T, E>;

/// The database: the log of what was done, what the user looked at, how they sort, the totals of
/// scans, where the items of the newest scans are, and the newest version of purgd.
pub struct Store {
    db: Connection,
    path: PathBuf,
    run: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    /// Moved to the Trash.
    Clean,
    Restore,
    Delete,
    /// Removed an app with its package tool, without the Trash.
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Started,
    Done,
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Action {
    pub time: i64,
    pub what: What,
    /// Where it was before it was in the Trash.
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    #[serde(skip)]
    pub name: Option<OsString>,
    /// Only those of a `delete` or `remove` are free again.
    pub bytes: u64,
    pub result: Status,
    /// Only for a `clean` or `remove`.
    pub item: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<App>,
    /// The number of the copy that snapd kept of the data. Not in the log.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy: Option<u64>,
    /// Why the log doesn't say that this was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlogged: Option<String>,
    /// The same for everything that was done together.
    #[serde(skip)]
    pub run: i64,
}

impl What {
    /// In the log.
    fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Restore => "restore",
            Self::Delete => "delete",
            Self::Remove => "remove",
        }
    }

    /// The database allows no others.
    fn from_log(text: &str) -> Self {
        let all = [Self::Clean, Self::Restore, Self::Remove];
        let found = all.into_iter().find(|what| what.as_str() == text);
        found.unwrap_or(Self::Delete)
    }
}

impl Status {
    /// The columns `result`, `next` and `command` in the log.
    fn columns(&self) -> [&str; 3] {
        match self {
            Self::Started => ["started", "", ""],
            Self::Done => ["done", "", ""],
            Self::Failed(why) => [&why.error, &why.next, &why.command],
        }
    }

    fn from_log([result, next, command]: [String; 3]) -> Self {
        match &*result {
            "started" => Self::Started,
            "done" => Self::Done,
            _ => Self::Failed(Failure::with_command(result, next, command)),
        }
    }
}

/// In one text, such as for JSON.
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started => f.write_str("started"),
            Self::Done => f.write_str("done"),
            Self::Failed(why) => why.fmt(f),
        }
    }
}

impl Serialize for Status {
    fn serialize<S: Serializer>(&self, json: S) -> std::result::Result<S::Ok, S::Error> {
        json.collect_str(self)
    }
}

impl Action {
    pub(crate) fn new(what: What, path: &Path, bytes: u64, result: Status) -> Self {
        Self {
            time: now(),
            what,
            path: path.to_owned(),
            name: None,
            bytes,
            result,
            item: None,
            app: None,
            copy: None,
            unlogged: None,
            run: 0,
        }
    }
}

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

#[derive(Debug)]
pub enum StoreError {
    Create { path: PathBuf, source: io::Error },
    Full,
    Newer,
    Damaged { path: PathBuf },
    Database(rusqlite::Error),
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        create_private(path).map_err(|source| match is_full(&source) {
            true => StoreError::Full,
            false => StoreError::Create {
                path: path.to_owned(),
                source,
            },
        })?;
        let db = Connection::open(path).map_err(StoreError::from);
        db.and_then(|db| Self::with(db, path))
            .map_err(|error| error.explained(path))
    }

    /// For when there is no room for a real one. Nothing in it is kept.
    pub(crate) fn in_memory() -> Result<Self> {
        Self::with(Connection::open_in_memory()?, Path::new(""))
    }

    fn with(mut db: Connection, path: &Path) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        // A write-ahead log would need room on the disk just to look something up, and doesn't
        // work on a network drive.
        db.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA temp_store = MEMORY;")?;
        migrate(&mut db)?;
        Ok(Self {
            db,
            path: path.to_owned(),
            run: clock(),
        })
    }

    /// What a scan added up to.
    pub fn add_scan(&self, used: u64, safe: u64, review: u64, kept: u64) -> Result<()> {
        let sizes = [used, safe, review, kept].map(|bytes| bytes as i64);
        let [used, safe, review, kept] = sizes;
        self.db.execute(
            "INSERT INTO scans VALUES (?, ?, ?, ?, ?)",
            params![now(), used, safe, review, kept],
        )?;
        Ok(())
    }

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

    /// Replaces the action in this row, if there is one. Returns the row.
    pub(crate) fn log(&self, row: Option<i64>, action: &Action) -> Result<i64> {
        let [result, next, command] = action.result.columns();
        let done = self.db.execute(
            "INSERT OR REPLACE INTO actions
                (id, time, what, path, name, bytes, result, next, command, item, run, app)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row,
                action.time,
                action.what.as_str(),
                bytes(&action.path),
                action.name.as_ref().map(|name| name.as_bytes()),
                action.bytes as i64,
                result,
                next,
                command,
                action.item,
                self.run,
                action
                    .app
                    .as_ref()
                    .and_then(|app| serde_json::to_string(&Logged::from(app.clone())).ok()),
            ],
        );
        done.map_err(|error| StoreError::from(error).explained(&self.path))?;
        Ok(self.db.last_insert_rowid())
    }

    /// Logs all or nothing of what the other one has.
    pub(crate) fn log_all(&self, other: &Self) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for action in other.actions()? {
            self.log(None, &action)?;
        }
        Ok(tx.commit()?)
    }

    /// Oldest first.
    pub fn actions(&self) -> Result<Vec<Action>> {
        let actions = self.read_actions();
        actions.map_err(|error| error.explained(&self.path))
    }

    fn read_actions(&self) -> Result<Vec<Action>> {
        let query = "SELECT time, what, path, name, bytes, item, run, result, next, command, app
                FROM actions ORDER BY id";
        let mut query = self.db.prepare(query)?;
        let rows = query.query_map([], |row| {
            Ok(Action {
                time: row.get(0)?,
                what: What::from_log(row.get_ref(1)?.as_str()?),
                path: OsString::from_vec(row.get(2)?).into(),
                name: row.get::<_, Option<_>>(3)?.map(OsString::from_vec),
                bytes: number(row, 4)?,
                item: row.get(5)?,
                run: row.get(6)?,
                result: Status::from_log([row.get(7)?, row.get(8)?, row.get(9)?]),
                app: row
                    .get::<_, Option<String>>(10)?
                    .and_then(|app| serde_json::from_str::<Logged>(&app).ok())
                    .map(App::from),
                copy: None,
                unlogged: None,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Remembers that the user looked at this, until it changes or is cleaned.
    pub fn add_reviewed(&self, finding: &Finding) -> Result<()> {
        let query = "INSERT OR REPLACE INTO reviewed (path, device, inode, bytes, newest)
            VALUES (?, ?, ?, ?, ?)";
        self.db.execute(query, reviewed(finding))?;
        Ok(())
    }

    pub fn is_reviewed(&self, finding: &Finding) -> Result<bool> {
        let query = "SELECT count(*) FROM reviewed
            WHERE (path, device, inode, bytes, newest) = (?, ?, ?, ?, ?)";
        let found = self
            .db
            .query_row(query, reviewed(finding), |row| row.get(0));
        Ok(found?)
    }

    pub(crate) fn remove_reviewed(&self, path: &Path) -> Result<()> {
        let query = "DELETE FROM reviewed WHERE path = ?";
        self.db.execute(query, [bytes(path)])?;
        Ok(())
    }

    /// The newest version that was found, or an empty text. Nothing if the user was told within a
    /// day.
    pub(crate) fn news(&self, now: i64) -> Result<Option<String>> {
        let query = "SELECT newest FROM releases WHERE ? - told NOT BETWEEN 0 AND ?";
        let mut query = self.db.prepare(query)?;
        let mut rows = query.query_map([now, DAY - 1], |row| row.get(0))?;
        Ok(rows.next().transpose()?)
    }

    pub(crate) fn told_news(&self, now: i64) -> Result<()> {
        self.db.execute("UPDATE releases SET told = ?", [now])?;
        Ok(())
    }

    /// Whether nobody looked for a new version within a day. Asking counts as looking, so only one
    /// of several gets a yes.
    pub(crate) fn is_look_due(&self, now: i64) -> Result<bool> {
        let query = "UPDATE releases SET looked = ?1 WHERE ?1 - looked NOT BETWEEN 0 AND ?2";
        Ok(self.db.execute(query, [now, DAY - 1])? > 0)
    }

    pub(crate) fn set_newest(&self, version: &str) -> Result<()> {
        self.db
            .execute("UPDATE releases SET newest = ?", [version])?;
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

impl SavedScan {
    fn covers(&self, folder: &Path) -> bool {
        // Every path starts with an empty one.
        folder.starts_with(&self.folder)
    }
}

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

/// Only this user can read it: it lists what is on their disk. SQLite gives its extra files the
/// same permissions.
fn create_private(path: &Path) -> io::Result<()> {
    let (mut folder, mut file) = (DirBuilder::new(), OpenOptions::new());
    folder.recursive(true).mode(0o700);
    folder.create(path.parent().unwrap_or(path))?;
    // Never opens one that exists: closing it again would drop the locks that
    // SQLite holds on it elsewhere in this program.
    let result = file.write(true).create_new(true).mode(0o600).open(path);
    match result {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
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

/// What has to be the same for it to count as looked at: path, device, inode, bytes and newest.
fn reviewed<'f>(finding: &'f Finding) -> (&'f [u8], i64, i64, i64, i64) {
    let (device, inode) = finding.id;
    let (path, freed) = (bytes(&finding.path), finding.freed as i64);
    (path, device as i64, inode as i64, freed, finding.newest)
}

impl StoreError {
    fn explained(self, path: &Path) -> Self {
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

fn is_full(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_gives_back_every_result_as_it_was() {
        let all = [
            Status::Started,
            Status::Done,
            Status::Failed(Failure::new("/home/a. b is inside. Scan again.", "")),
            Status::Failed(Failure::new(
                "In use by a, b. c.",
                "Close them, then run again.",
            )),
            Status::Failed(Failure::with_command("No.", "Look.", "purgd scan")),
        ];
        let (store, copy) = (Store::in_memory().unwrap(), Store::in_memory().unwrap());
        for result in &all {
            let action = Action::new(What::Clean, Path::new("/a"), 1, result.clone());
            store.log(None, &action).unwrap();
        }
        copy.log_all(&store).unwrap();
        for store in [store, copy] {
            let found = store.actions().unwrap().into_iter();
            assert_eq!(found.map(|action| action.result).collect::<Vec<_>>(), all);
        }
    }
    #[test]
    fn a_new_version_is_looked_for_once_a_day() {
        let store = Store::in_memory().unwrap();
        // The last one is a clock that was wrong before.
        for (day, is_due) in [(9, true), (9, false), (10, true), (3, true)] {
            assert_eq!(store.is_look_due(day * DAY).unwrap(), is_due);
            assert!(!store.is_look_due(day * DAY + DAY - 1).unwrap());
        }
    }
}
