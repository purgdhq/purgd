use std::fs;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purgd_core::engine::{Engine, Order};
use purgd_core::platform::Home;
use purgd_core::store::{Store, StoreError, What};
use purgd_fixtures::Fixture;
use rusqlite::Connection;
use rusqlite::types::Value;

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
    let store = Store::open(&path).unwrap();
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

    let actions = Store::open(&path).unwrap().actions().unwrap();
    assert_eq!((actions.len(), actions[0].bytes), (1, 7));
    assert_eq!(actions[0].item.as_deref(), Some("pip cache"));
    let db = Connection::open(&path).unwrap();
    let query = "SELECT group_concat(name), (SELECT count(*) FROM reviewed)
        FROM (SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name)";
    let found: (String, i64) = db.query_row(query, [], |row| row.try_into()).unwrap();
    // The last one is SQLite's own.
    let tables = found.0.trim_end_matches(",sqlite_sequence");
    assert_eq!(
        (tables, found.1),
        ("actions,list_order,places,reviewed,saved_scans,scans", 1)
    );
    let small = fs::metadata(&path).unwrap().len();
    assert!(small < large / 10, "{large} to {small}");
}

#[test]
fn a_newer_database_is_refused_and_opening_twice_is_fine() {
    let (_fixture, path) = setup();
    let first = Store::open(&path).unwrap();
    save(&first).unwrap();
    save(&Store::open(&path).unwrap()).unwrap();

    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    let error = Store::open(&path).err().unwrap();
    assert!(matches!(error, StoreError::Newer));
}

#[test]
fn a_database_that_cannot_be_used_is_an_error() {
    let (fixture, path) = setup();
    let store = Store::open(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(matches!(save(&store), Err(StoreError::Database(_))));

    let text = fixture.root().join("text");
    fs::write(&text, "x".repeat(5000)).unwrap();
    let error = Store::open(&text).err().unwrap();
    assert!(matches!(&error, StoreError::Damaged { path } if *path == text));

    // Only the log is damaged, so it still opens.
    let (_fixture, path) = setup();
    drop(Store::open(&path).unwrap());
    let db = Connection::open(&path).unwrap();
    let query = "SELECT rootpage, (SELECT page_size FROM pragma_page_size)
        FROM sqlite_schema WHERE name = 'actions'";
    let (page, size): (i64, i64) = db.query_row(query, [], |row| row.try_into()).unwrap();
    drop(db);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all_at(&[0xff; 100], ((page - 1) * size) as u64)
        .unwrap();
    let error = Store::open(&path).unwrap().actions().unwrap_err();
    assert!(matches!(&error, StoreError::Damaged { path: at } if *at == path));
    let error = Store::open(Path::new("/proc/purgd/purgd.db"));
    assert!(matches!(error, Err(StoreError::Create { .. })));
}

#[test]
fn only_this_user_can_read_the_database() {
    let (_fixture, path) = setup();
    save(&Store::open(&path).unwrap()).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    let db = Connection::open(&path).unwrap();
    db.execute_batch("BEGIN; DELETE FROM scans").unwrap();
    for file in ["purgd.db", "purgd.db-journal"] {
        assert_eq!(mode(&path.with_file_name(file)), 0o600, "{file}");
    }
}

#[test]
fn history_names_the_largest_first() {
    let fixture = Fixture::new();
    let home = Home::new(fixture.root().join("me"));
    let path = home.data().join("purgd/purgd.db");
    let engine = Engine::new(home, Vec::new()).unwrap();
    Store::open(&path).unwrap();
    let db = Connection::open(path).unwrap();
    for (name, bytes) in [("b", 20), ("d", 5), ("a", 30), ("c", 10), ("e", 5)] {
        let add = "INSERT INTO actions (time, what, path, bytes, result, item, run)
            VALUES (1800000000, 'clean', CAST(?1 AS BLOB), ?2, 'done', ?1, 1)";
        db.execute(add, (name, bytes)).unwrap();
    }
    let runs = engine.history().unwrap().runs;
    assert_eq!((runs.len(), runs[0].bytes), (1, 70));
    assert_eq!(runs[0].items, ["a", "b", "c", "d", "e"]);
}

#[test]
fn the_order_of_the_list_is_kept_and_starts_with_the_largest() {
    let fixture = Fixture::new();
    let home = Home::new(fixture.root().join("me"));
    let path = home.data().join("purgd/purgd.db");
    let engine = Engine::new(home, Vec::new()).unwrap();
    assert_eq!(engine.order(), Order::Largest);
    for order in [Order::Safest, Order::Oldest] {
        engine.save_order(order).unwrap();
        assert_eq!(engine.order(), order);
    }
    fs::write(path, "x".repeat(5000)).unwrap();
    assert_eq!(engine.order(), Order::Largest);
    assert!(engine.save_order(Order::Safest).is_err());
}

/// The rows are as 0.1.1 wrote them, with both sentences in one text.
#[test]
fn the_log_of_an_older_purgd_is_split_once_and_loses_nothing() {
    let fixture = Fixture::new();
    let home = Home::new(fixture.root().join("me"));
    let path = home.data().join("purgd/purgd.db");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(&path).unwrap();
    for step in [
        include_str!("../src/store/1.sql"),
        include_str!("../src/store/2.sql"),
        include_str!("../src/store/3.sql"),
        include_str!("../src/store/4.sql"),
        "PRAGMA user_version = 4",
    ] {
        db.execute_batch(step).unwrap();
    }
    let rules = "Your rules can't be used, so nothing is cleaned until this is fixed.";
    let rows = [
        ("clean", "In use by a, b.", "Close them, then run again."),
        ("clean", "It has to stay: Mine.", ""),
        ("clean", rules, "/home/a. b/rules.toml, line 1: x."),
        ("clean", "/home/a. b is inside and has to stay.", ""),
        ("clean", "In use by a.", "Close it, then run again."),
        (
            "clean",
            "Can't read /home/a. b: x.",
            "Check that it exists and that you are allowed to read it.",
        ),
        (
            "clean",
            "It is or goes through a symlink.",
            "Use the real path instead.",
        ),
        ("clean", "It's something else now.", "Scan again."),
        (
            "clean",
            "You may not change it.",
            "Check who owns it and its folder.",
        ),
        (
            "restore",
            "The folder it was in is gone.",
            "Create that first.",
        ),
        (
            "restore",
            "The Trash doesn't say where it was.",
            "Move it out yourself.",
        ),
        // Nobody knows this one, so it stays whole.
        ("delete", "It broke. Do something about it.", ""),
        (
            "restore",
            "It's something else now.",
            "List the Trash again.",
        ),
        (
            "delete",
            "Your Trash can't be used: x.",
            "Check its permissions.",
        ),
    ];
    let add = "INSERT INTO actions (time, what, path, bytes, result, item, run)
        VALUES (1798000000 + ?1, ?2, x'2F61', 1, ?3, 'pip cache', ?1)";
    db.execute(add, (0, "clean", "done")).unwrap();
    db.execute(add, (1, "delete", "started")).unwrap();
    for (i, (what, error, next)) in (2..).zip(rows) {
        let text = format!("{error} {next}");
        db.execute(add, (i, what, text.trim_end())).unwrap();
    }
    drop(db);

    let engine = Engine::new(home, Vec::new()).unwrap();
    let mut runs = engine.history().unwrap().runs;
    runs.reverse();
    assert_eq!((runs[0].what, &runs[0].error), (What::Clean, &None));
    assert_eq!((runs[1].what, runs[1].is_known), (What::Delete, false));
    for (run, (_, error, next)) in runs[2..].iter().zip(rows) {
        let why = run.error.as_ref().unwrap();
        assert_eq!((&*why.error, &*why.next), (error, next));
        assert!(run.is_known);
    }
    // Opening it again changes nothing more.
    let read = || {
        let db = Connection::open(&path).unwrap();
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let query =
            "SELECT id, time, what, path, bytes, item, run, result, next, command FROM actions";
        let mut query = db.prepare(query).unwrap();
        let rows = query.query_map([], |row| {
            (0..10)
                .map(|column| row.get::<_, Value>(column))
                .collect::<Result<Vec<_>, _>>()
        });
        (
            version,
            rows.unwrap().collect::<Result<Vec<_>, _>>().unwrap(),
        )
    };
    let before = read();
    assert_eq!((before.0, before.1.len()), (7, rows.len() + 2));
    engine.history().unwrap();
    assert_eq!(read(), before);
}
