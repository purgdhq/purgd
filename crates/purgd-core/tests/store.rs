use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use purgd_core::platform::{Home, parse_mounts};
use purgd_core::store::{Store, StoreError};
use purgd_core::walker::{LARGE_FILE, LargeFile, Scan, Walk};
use purgd_fixtures::Fixture;
use rusqlite::Connection;

fn scan(roots: &[PathBuf]) -> Scan {
    Walk {
        roots,
        mounts: &[],
        homes: &[Home::new(roots[0].clone())],
        stop: &AtomicBool::new(false),
        progress: &|_| {},
    }
    .run()
}

/// A small scan, and where to keep a database.
fn setup() -> (Fixture, Scan, PathBuf) {
    let fixture = Fixture::new().dir("tree/a/.git").dir("tree/b");
    let scan = scan(&[fixture.root().join("tree")]);
    let path = fixture.root().join("data/purgd/purgd.db");
    (fixture, scan, path)
}

/// Makes every `event` on `table` fail.
fn fail(db: &Connection, event: &str, table: &str) {
    let action = "BEGIN SELECT RAISE(ABORT, 'no'); END";
    db.execute_batch(&format!(
        "CREATE TRIGGER fail BEFORE {event} ON {table} {action}"
    ))
    .unwrap();
}

fn count(db: &Connection, table: &str) -> i64 {
    let query = format!("SELECT count(*) FROM {table}");
    db.query_row(&query, [], |row| row.get(0)).unwrap()
}

#[test]
fn a_scan_survives_saving_and_reading() {
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let fixture = Fixture::new()
        .file("one/app/large", LARGE_FILE, time)
        .file("one/app/Cargo.toml", 10, time)
        .file("one/.ssh/key", 10, time)
        .unreadable_dir("one/.ssh/locked")
        .unreadable_dir("one/locked")
        .file("two/file", 5000, time);
    let odd = OsStr::from_bytes(b"\xff odd");
    fs::create_dir(fixture.root().join("two").join(odd)).unwrap();
    let mut scan = scan(&["one", "two"].map(|name| fixture.root().join(name)));
    scan.boundaries = vec!["/proc".into(), "/sys".into()];
    scan.subvolumes = vec!["/machines".into()];
    // SQLite has no unsigned numbers.
    scan.folders[1].id = (u64::MAX, u64::MAX - 1);

    let path = fixture.root().join("db");
    let saved = Store::open(&path, &[]).unwrap().save(&scan).unwrap();
    assert!(saved.pruned.is_ok());
    let store = Store::open(&path, &[]).unwrap();
    assert_eq!(store.latest().unwrap(), Some(saved.scan));

    let summary = store.summary(saved.scan).unwrap();
    let [one, two] = [&scan.folders[0], &scan.folders[1]].map(|root| root.totals);
    let totals = summary.totals;
    assert_eq!(totals.disk, one.disk + two.disk);
    assert_eq!(totals.apparent, one.apparent + two.apparent);
    assert_eq!(
        (totals.files, totals.newest),
        (4, one.newest.max(two.newest))
    );
    assert_eq!(
        (summary.started, summary.finished),
        (scan.started, scan.finished)
    );
    assert!(scan.started > 1_700_000_000 && scan.finished >= scan.started);
    assert_eq!(summary.folders, scan.folders.len() as u64);
    assert_eq!((summary.large_files, summary.projects), (1, 1));
    assert_eq!((summary.boundaries, summary.subvolumes), (2, 1));
    assert_eq!(summary.unreadable, 2);

    // Every folder comes back once, with the same path and values.
    let mut found = 0;
    let mut parents = vec![None];
    while let Some(parent) = parents.pop() {
        let children = store.children(saved.scan, parent).unwrap();
        assert!(children.is_sorted_by(|(_, a), (_, b)| a.totals.disk >= b.totals.disk));
        for (i, folder) in children {
            assert_eq!(folder, scan.folders[i as usize]);
            assert_eq!(store.path(saved.scan, i).unwrap(), scan.path(i));
            found += 1;
            parents.push(Some(i));
        }
    }
    assert_eq!(found, scan.folders.len());
    assert!(store.path(saved.scan, 99).is_err());

    let db = Connection::open(&path).unwrap();
    let query = "SELECT path, disk, modified, device, inode FROM large_files";
    let file: (Vec<u8>, i64, i64, i64, i64) =
        db.query_row(query, [], |row| row.try_into()).unwrap();
    let large = fixture.root().join("one/app/large");
    let meta = fs::metadata(&large).unwrap();
    assert_eq!(file.0, large.as_os_str().as_bytes());
    assert_eq!((file.1, file.2), (meta.blocks() as i64 * 512, 1_000));
    assert_eq!((file.3, file.4), (meta.dev() as i64, meta.ino() as i64));
    let query = "SELECT folder, markers FROM projects";
    let project: (u32, String) = db.query_row(query, [], |row| row.try_into()).unwrap();
    assert_eq!(scan.path(project.0), fixture.root().join("one/app"));
    assert_eq!(project.1, "Cargo.toml");
}

#[test]
fn a_failed_save_leaves_earlier_scans_and_nothing_half_written() {
    let (_fixture, scan, path) = setup();
    let mut store = Store::open(&path, &[]).unwrap();
    let first = store.save(&scan).unwrap().scan;
    let db = Connection::open(&path).unwrap();
    // By then the scan and its folders are written.
    fail(&db, "INSERT", "projects");
    assert!(store.save(&scan).is_err());
    assert_eq!(count(&db, "scans"), 1);
    assert_eq!(count(&db, "folders"), scan.folders.len() as i64);
    assert_eq!(store.latest().unwrap(), Some(first));

    db.execute_batch("DROP TRIGGER fail").unwrap();
    assert!(store.save(&scan).unwrap().scan > first);
}

#[test]
fn prune_keeps_ten_finished_scans_and_gives_back_space() {
    let (_fixture, mut scan, path) = setup();
    let mut store = Store::open(&path, &[]).unwrap();
    let db = Connection::open(&path).unwrap();
    let size = |path: &Path| fs::metadata(path).unwrap().len();
    // A large one, to see the file shrink.
    let long = "/x".repeat(500);
    scan.unreadable = (0..5000).map(|i| format!("{long}{i}").into()).collect();
    store.save(&scan).unwrap();
    scan.unreadable.clear();
    scan.boundaries.push("/proc".into());
    let id = scan.folders[1].id;
    scan.large_files.push(LargeFile {
        path: "/large".into(),
        folder: 1,
        id,
        disk: 1,
        apparent: 1,
        has_other_names: false,
        modified: 1,
    });
    let large = size(&path);
    for _ in 0..9 {
        store.save(&scan).unwrap();
    }
    scan.stopped = true;
    let stopped = store.save(&scan).unwrap().scan;
    assert_eq!((stopped, store.latest().unwrap()), (11, Some(10)));
    let failed = "INSERT INTO scans VALUES (12, 1, 1, 'failed', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)";
    db.execute(failed, []).unwrap();

    scan.stopped = false;
    assert!(store.save(&scan).unwrap().pruned.is_ok());
    let query = "SELECT group_concat(id) FROM scans";
    let ids: String = db.query_row(query, [], |row| row.get(0)).unwrap();
    assert_eq!(ids, "2,3,4,5,6,7,8,9,10,13");
    // Only the latest two keep more than their totals and counts.
    for (table, each) in [
        ("folders", scan.folders.len()),
        ("large_files", 1),
        ("projects", 1),
        ("paths", 1),
    ] {
        let query = format!("SELECT group_concat(DISTINCT scan), count(*) FROM {table}");
        let found: (String, i64) = db.query_row(&query, [], |row| row.try_into()).unwrap();
        assert_eq!(found, ("10,13".to_owned(), 2 * each as i64), "{table}");
    }
    assert_eq!(store.path(10, 1).unwrap(), scan.path(1));
    assert!(store.children(9, None).unwrap().is_empty());
    let (old, new) = (store.summary(9).unwrap(), store.summary(13).unwrap());
    assert_eq!((old.totals, old.folders), (new.totals, new.folders));
    assert_eq!((old.totals, old.large_files), (scan.folders[0].totals, 1));
    assert!(size(&path) < large / 10, "{large} to {}", size(&path));
    assert_eq!(size(&path.with_file_name("purgd.db-wal")), 0);
}

#[test]
fn a_failed_prune_is_reported_but_the_scan_is_saved() {
    let (_fixture, scan, path) = setup();
    let mut store = Store::open(&path, &[]).unwrap();
    for _ in 0..10 {
        store.save(&scan).unwrap();
    }
    fail(&Connection::open(&path).unwrap(), "DELETE", "scans");
    let saved = store.save(&scan).unwrap();
    assert!(saved.pruned.is_err());
    assert_eq!(store.latest().unwrap(), Some(saved.scan));
}

#[test]
fn a_newer_database_is_refused_and_opening_twice_is_fine() {
    let (_fixture, scan, path) = setup();
    let mut first = Store::open(&path, &[]).unwrap();
    first.save(&scan).unwrap();
    let second = Store::open(&path, &[]).unwrap();
    assert_eq!(second.latest().unwrap(), Some(1));

    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    let error = Store::open(&path, &[]).err().unwrap();
    assert!(matches!(error, StoreError::Newer));
    assert!(error.to_string().contains("Update purgd"), "{error}");
}

#[test]
fn errors_say_what_to_do() {
    let (fixture, scan, path) = setup();
    let mut store = Store::open(&path, &[]).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let error = store.save(&scan).unwrap_err().to_string();
    assert!(error.contains("another purgd"), "{error}");

    let text = fixture.root().join("text");
    fs::write(&text, "x".repeat(5000)).unwrap();
    let error = Store::open(&text, &[]).err().unwrap().to_string();
    assert!(error.contains("damaged"), "{error}");
    let error = Store::open(Path::new("/proc/purgd/purgd.db"), &[]);
    let error = error.err().unwrap().to_string();
    assert!(error.starts_with("Can't create /proc/purgd"), "{error}");
}

#[test]
fn only_this_user_can_read_the_database() {
    let (_fixture, scan, path) = setup();
    let mut store = Store::open(&path, &[]).unwrap();
    store.save(&scan).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    for file in ["purgd.db", "purgd.db-wal", "purgd.db-shm"] {
        assert_eq!(mode(&path.with_file_name(file)), 0o600, "{file}");
    }
}

#[test]
fn no_write_ahead_log_on_a_network_mount() {
    let (fixture, scan, path) = setup();
    let fixture = fixture.dir("data").symlink("home", "data");
    let mounts = |kind: &str| {
        let data = fixture.root().join("data");
        let line = format!("2 1 0:50 / {} rw - {kind} nas:/ rw\n", data.display());
        parse_mounts(format!("1 0 8:1 / / rw - ext4 /dev/sda1 rw\n{line}").as_bytes()).unwrap()
    };
    // The same database each time, reached through a symlink into the mount.
    let link = fixture.root().join("home/purgd/purgd.db");
    for (kind, log, journal) in [
        ("nfs4", false, "delete"),
        ("ext4", true, "wal"),
        ("cifs", false, "delete"),
    ] {
        let mut store = Store::open(&link, &mounts(kind)).unwrap();
        assert!(store.save(&scan).unwrap().pruned.is_ok());
        assert_eq!(path.with_file_name("purgd.db-wal").exists(), log, "{kind}");
        let db = Connection::open(&path).unwrap();
        let query = "PRAGMA journal_mode";
        let mode: String = db.query_row(query, [], |row| row.get(0)).unwrap();
        assert_eq!(mode, journal, "{kind}");
    }
}
