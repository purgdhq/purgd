//! A disk that is really full needs root, so a small library makes writing fail in the same way.

// A static program loads no libraries.
#![cfg(not(target_feature = "crt-static"))]

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use purgd_core::engine::Engine;
use purgd_core::platform::Home;
use purgd_core::store::Status;
use purgd_fixtures::Fixture;
use rusqlite::Connection;

const TRASH: &str = ".local/share/Trash/files";

fn engine() -> Engine {
    let home = Home::new(env::var_os("HOME").unwrap().into());
    Engine::new(home, Vec::new()).unwrap()
}

/// Runs one of the ignored tests below with that library, in its own home.
#[track_caller]
fn run(test: &str) {
    let now = SystemTime::now();
    let home = ["a", "b", "c"].iter().fold(Fixture::new(), |home, name| {
        let info = format!(".local/share/Trash/info/{name}.trashinfo");
        let home = home.file(&format!("{TRASH}/{name}"), 5000, now);
        let home = home.file(&info, 0, now);
        let text = format!("[Trash Info]\nPath=/{name}\nDeletionDate=2026-12-31T23:59:59\n");
        fs::write(home.root().join(info), text).unwrap();
        home
    });
    let library = home.outside().join("full_disk.so");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/full_disk.c");
    let mut compile = Command::new("cc");
    compile.args(["-shared", "-fPIC", "-o"]).arg(&library);
    assert!(compile.arg(source).status().unwrap().success());
    let output = Command::new(env::current_exe().unwrap())
        .args([test, "--exact", "--ignored", "--nocapture"])
        .env("LD_PRELOAD", library)
        .env("HOME", home.root())
        // Deleting this makes room.
        .env("FULL", home.root().join(TRASH).join("b"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

fn deleted(engine: &Engine) -> Vec<String> {
    let runs = engine.history().unwrap().runs;
    runs.into_iter().flat_map(|run| run.items).collect()
}

#[test]
fn deleting_works_without_a_log_yet() {
    run("no_log_yet");
}

#[test]
#[ignore = "run by the test above"]
fn no_log_yet() {
    let engine = engine();
    let items = engine.trash().unwrap();
    assert_eq!(items.len(), 3);
    let [a, b, c] = ["/a", "/b", "/c"].map(|path| {
        let found = items.iter().find(|item| item.path == Path::new(path));
        found.unwrap()
    });
    // Only deleting may go ahead.
    let error = engine.restore(&[c], &mut |_| {}).unwrap_err();
    assert!(error.error.contains("The disk is full"), "{error:?}");

    let done = engine.delete(&[a], &mut |_| {}).unwrap();
    assert_eq!((&done[0].result, done[0].bytes), (&Status::Done, 8192));
    let unlogged = done[0].unlogged.as_ref().unwrap();
    assert!(unlogged.contains("The disk is full"), "{unlogged}");

    // There is room after the first, so both are logged.
    let done = engine.delete(&[b, c], &mut |_| {}).unwrap();
    assert!(
        done.iter()
            .all(|one| one.result == Status::Done && one.unlogged.is_none())
    );
    assert_eq!(engine.trash().unwrap().len(), 0);
    assert_eq!(engine.history().unwrap().freed_bytes, 2 * 8192);
    assert_eq!(deleted(&engine), ["/b", "/c"]);
}

#[test]
fn deleting_works_with_the_log_that_is_there() {
    run("a_log_is_there");
}

#[test]
#[ignore = "run by the test above"]
fn a_log_is_there() {
    let engine = engine();
    let full = env::var_os("FULL").unwrap();
    let elsewhere = Path::new(&full).with_extension("elsewhere");
    fs::rename(&full, &elsewhere).unwrap();
    assert!(deleted(&engine).is_empty());
    let path = engine.home.data().join("purgd/purgd.db");
    let action = "INSERT INTO actions (time, what, path, bytes, result, item)
        VALUES (unixepoch('2026-12-31 23:59:59', 'utc'), 'clean', x'2F61', 1, 'done', 'pip cache')";
    let db = Connection::open(path).unwrap();
    db.execute(action, []).unwrap();
    fs::rename(&elsewhere, &full).unwrap();

    // What it was is still known.
    let items = engine.trash().unwrap();
    let a = items
        .iter()
        .find(|item| item.path == Path::new("/a"))
        .unwrap();
    assert_eq!(a.name.as_deref(), Some("pip cache"));
    let done = engine.delete(&[a], &mut |_| {}).unwrap();
    assert!(done[0].result == Status::Done && done[0].unlogged.is_some());
    let b = items
        .iter()
        .find(|item| item.path == Path::new("/b"))
        .unwrap();
    let done = engine.delete(&[b], &mut |_| {}).unwrap();
    assert!(done[0].result == Status::Done && done[0].unlogged.is_none());
    assert_eq!(deleted(&engine), ["/b", "pip cache"]);
}
