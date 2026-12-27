use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purgd_core::engine::Engine;
use purgd_core::platform::{Home, parse_mounts};
use purgd_core::store::{Store, StoreError};
use purgd_fixtures::Fixture;
use rusqlite::Connection;

fn setup() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    let path = fixture.root().join("data/purgd/purgd.db");
    (fixture, path)
}

fn save(store: &Store) -> Result<(), StoreError> {
    store.add_scan(4000, 300, 20, 1)
}

#[test]
fn a_scan_is_one_small_row() {
    let (_fixture, path) = setup();
    let store = Store::open(&path, &[]).unwrap();
    save(&store).unwrap();
    save(&store).unwrap();
    let db = Connection::open(&path).unwrap();
    let query = "SELECT count(*), min(time), used, safe, review, kept FROM scans";
    let row: [i64; 6] = db
        .query_row(query, [], |row| {
            Ok([0, 1, 2, 3, 4, 5].map(|column| row.get(column).unwrap()))
        })
        .unwrap();
    assert!(row[1] > 1_700_000_000);
    assert_eq!((row[0], &row[2..]), (2, &[4000, 300, 20, 1][..]));
}

#[test]
fn the_row_has_what_the_report_says() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("me/.cache/pip/a", 5000, now)
        .file("me/old/Cargo.toml", 1, now)
        .file("me/old/target/a", 9000, now);
    let home = Home::new(fixture.root().join("me"));
    let path = home.data().join("purgd/purgd.db");
    let mut engine = Engine::new(home, Vec::new()).unwrap();
    engine.root = fixture.root();
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    found.save(&report).unwrap();
    let query = "SELECT safe, review, kept FROM scans";
    let db = Connection::open(path).unwrap();
    let row: (i64, i64, i64) = db.query_row(query, [], |row| row.try_into()).unwrap();
    let (safe, review) = (report.safe.bytes, report.review.bytes);
    assert!(safe > 0 && review > safe && report.kept_bytes > 0);
    let expected = [safe, review, report.kept_bytes].map(|bytes| bytes as i64);
    assert_eq!(<[i64; 3]>::from(row), expected);
}

#[test]
fn full_scans_of_an_older_purgd_go_and_the_log_stays() {
    let (_fixture, path) = setup();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(&path).unwrap();
    for step in [
        include_str!("../src/store/1.sql"),
        include_str!("../src/store/2.sql"),
        include_str!("../src/store/3.sql"),
        "PRAGMA journal_mode = WAL; PRAGMA user_version = 3;
         INSERT INTO scans VALUES (1, 1, 1, 'done', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
         WITH n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
             INSERT INTO folders SELECT 1, i, NULL, zeroblob(500), 0, 0, 0, 0, 0, 0, 0 FROM n;
         INSERT INTO actions VALUES (1, 5, 'clean', x'78', 7, 'done', x'78', 'pip cache', 9);
         INSERT INTO reviewed VALUES (x'78', 1, 2, 3, 4);",
    ] {
        db.execute_batch(step).unwrap();
    }
    drop(db);
    let large = fs::metadata(&path).unwrap().len();

    let actions = Store::open(&path, &[]).unwrap().actions().unwrap();
    assert_eq!((actions.len(), actions[0].bytes), (1, 7));
    assert_eq!(actions[0].item.as_deref(), Some("pip cache"));
    let db = Connection::open(&path).unwrap();
    let query = "SELECT group_concat(name), (SELECT count(*) FROM reviewed)
        FROM (SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name)";
    let found: (String, i64) = db.query_row(query, [], |row| row.try_into()).unwrap();
    // The last one is SQLite's own.
    let tables = found.0.trim_end_matches(",sqlite_sequence");
    assert_eq!((tables, found.1), ("actions,reviewed,scans", 1));
    let small = fs::metadata(&path).unwrap().len();
    assert!(small < large / 10, "{large} to {small}");
}

#[test]
fn a_newer_database_is_refused_and_opening_twice_is_fine() {
    let (_fixture, path) = setup();
    let first = Store::open(&path, &[]).unwrap();
    save(&first).unwrap();
    save(&Store::open(&path, &[]).unwrap()).unwrap();

    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    let error = Store::open(&path, &[]).err().unwrap();
    assert!(matches!(error, StoreError::Newer));
    assert!(error.to_string().contains("Update purgd"), "{error}");
}

#[test]
fn errors_say_what_to_do() {
    let (fixture, path) = setup();
    let store = Store::open(&path, &[]).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let error = save(&store).unwrap_err().to_string();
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
    let (_fixture, path) = setup();
    let store = Store::open(&path, &[]).unwrap();
    save(&store).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    for file in ["purgd.db", "purgd.db-wal", "purgd.db-shm"] {
        assert_eq!(mode(&path.with_file_name(file)), 0o600, "{file}");
    }
}

#[test]
fn no_write_ahead_log_on_a_network_mount() {
    let (fixture, path) = setup();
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
        let store = Store::open(&link, &mounts(kind)).unwrap();
        save(&store).unwrap();
        assert_eq!(path.with_file_name("purgd.db-wal").exists(), log, "{kind}");
        let db = Connection::open(&path).unwrap();
        let query = "PRAGMA journal_mode";
        let mode: String = db.query_row(query, [], |row| row.get(0)).unwrap();
        assert_eq!(mode, journal, "{kind}");
    }
}
