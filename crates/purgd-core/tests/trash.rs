use std::env;
use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::SystemTime;

use purgd_core::engine::Engine;
use purgd_core::platform::Home;
use purgd_core::store::{Action, Status, Store, What};
use purgd_core::trash::{Trash, TrashError as Why, TrashItem};
use purgd_fixtures::Fixture;
use rusqlite::Connection;

const DATE: SystemTime = SystemTime::UNIX_EPOCH;

/// `me` is the home, with its Trash in `me/data`.
fn home(fixture: &Fixture) -> Home {
    let data = fixture.root().join("me/data");
    Home::with_variables(fixture.root().join("me"), |name| {
        (name == "XDG_DATA_HOME").then(|| data.clone().into())
    })
}

fn store(fixture: &Fixture) -> Store {
    Store::open(&fixture.root().join("log/purgd.db")).unwrap()
}

fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

fn put(trash: &Trash, store: &Store, path: &Path) -> Result<Action, Why> {
    let id = fs::symlink_metadata(path).map_or((0, 0), |meta| (meta.dev(), meta.ino()));
    trash.trash(store, path, id, "Something")
}

fn only(items: Vec<TrashItem>) -> TrashItem {
    let [item] = <[_; 1]>::try_from(items).unwrap();
    item
}

#[test]
fn any_name_can_be_moved_and_restored() {
    let fixture = Fixture::new().dir("me/x");
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let long = [b'n'; 255];
    let names: [&[u8]; 5] = [b"a b", b"100%", b"two\nlines", b"\xff\xfe%41", &long];
    for name in names {
        let path = home.path.join("x").join(OsStr::from_bytes(name));
        fs::write(&path, "text").unwrap();
        let moved = put(&trash, &store, &path).unwrap();
        assert!(!path.exists());
        assert_eq!((&moved.path, moved.bytes), (&path, 4096));

        let item = only(trash.list().unwrap());
        assert_eq!((Some(&item.name), item.bytes), (moved.name.as_ref(), 4096));
        assert_eq!(item.original.as_ref(), Some(&path));
        assert_eq!(
            item.deleted.as_ref().unwrap().len(),
            "2026-12-31T23:59:59".len()
        );
        trash.restore(&store, &item).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "text");
        assert!(trash.list().unwrap().is_empty());
    }
    let mode = |path: &str| fs::metadata(home.path.join(path)).unwrap().mode() & 0o777;
    assert_eq!(
        ["data/Trash", "data/Trash/files", "data/Trash/info"].map(mode),
        [0o700; 3]
    );
}

#[test]
fn a_name_that_is_taken_gets_a_number() {
    let fixture = Fixture::new()
        // Left there without information. It must survive.
        .file("me/data/Trash/files/x.3", 1, DATE)
        .dir("me/data/Trash/info");
    let home = home(&fixture);
    let trash = Trash::new(&home, &[]);
    let folders: Vec<_> = (0..20).map(|i| home.path.join(i.to_string())).collect();
    for folder in &folders {
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("x"), folder.to_str().unwrap()).unwrap();
    }
    let _ = store(&fixture);
    thread::scope(|scope| {
        for folders in folders.chunks(10) {
            let (trash, store) = (&trash, store(&fixture));
            scope.spawn(move || {
                for folder in folders {
                    put(trash, &store, &folder.join("x")).unwrap();
                }
            });
        }
    });
    let mut names = Vec::new();
    for item in trash.list().unwrap() {
        let text = fs::read_to_string(home.path.join("data/Trash/files").join(&item.name)).unwrap();
        let expected = item
            .original
            .map_or("x".into(), |p| p.parent().unwrap().to_owned());
        assert_eq!(PathBuf::from(text), expected);
        names.push(item.name.into_string().unwrap());
    }
    names.sort_by_key(|name| (name.len(), name.clone()));
    assert_eq!(names[..5], ["x", "x.2", "x.3", "x.4", "x.5"]);
    assert_eq!(names.len(), 21);
}

#[test]
fn a_new_trash_is_created_where_a_symlink_leads() {
    let fixture = Fixture::new().dir("real").file("me/x/a", 1, DATE);
    symlink("../real", fixture.root().join("me/.local")).unwrap();
    let home = Home::with_variables(fixture.root().join("me"), |_| None);
    let trash = Trash::new(&home, &[]);
    put(&trash, &store(&fixture), &home.path.join("x")).unwrap();
    assert!(fixture.root().join("real/share/Trash/files/x/a").exists());
}

#[test]
fn symlinks_and_unclear_paths_are_refused() {
    let fixture = Fixture::new()
        .symlink_outside("me/link")
        .file("me/real/file", 1, DATE);
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let refused = |path: &Path| put(&trash, &store, path).unwrap_err();
    assert!(matches!(
        refused(&home.path.join("link/outside.txt")),
        Why::Symlink
    ));
    assert!(matches!(refused(&home.path.join("link")), Why::Symlink));
    assert!(matches!(
        refused(&home.path.join("real/../real/file")),
        Why::BadPath
    ));
    assert!(matches!(refused(Path::new("real/file")), Why::BadPath));
    assert!(matches!(refused(&home.path.join("none")), Why::Gone));
    assert!(trash.list().unwrap().is_empty());
    // The Trash itself, and what is in it.
    put(&trash, &store, &home.path.join("real")).unwrap();
    for path in ["data/Trash/files/real", "data/Trash", "data", ""] {
        assert!(
            matches!(refused(&home.path.join(path)), Why::InTrash),
            "{path}"
        );
    }
    assert_eq!(fs::read_dir(fixture.outside()).unwrap().count(), 1);
}

/// Keeps swapping a folder for a symlink to one outside with the same file in it.
#[test]
fn a_folder_swapped_for_a_symlink_is_never_followed() {
    let fixture = Fixture::new().dir("me/swap");
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let outside = fixture.outside().join("file");
    fs::write(&outside, "outside").unwrap();
    let inode = fs::metadata(&outside).unwrap().ino();
    let [swap, link, away] = ["swap", "link", "away"].map(|name| home.path.join(name));
    symlink(fixture.outside(), &link).unwrap();
    let stop = AtomicBool::new(false);
    let (mut moved, mut refused) = (0, 0);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                fs::rename(&swap, &away).unwrap();
                fs::rename(&link, &swap).unwrap();
                fs::rename(&swap, &link).unwrap();
                fs::rename(&away, &swap).unwrap();
            }
        });
        let is_there = || fs::metadata(&outside).is_ok_and(|m| m.ino() == inode);
        while (moved < 20 || refused < 20) && is_there() {
            // One of these is the real folder now.
            for folder in [&swap, &away] {
                let _ = fs::write(folder.join("file"), "text");
            }
            match put(&trash, &store, &swap.join("file")) {
                Ok(_) => moved += 1,
                Err(_) => refused += 1,
            }
        }
        stop.store(true, Ordering::Relaxed);
        assert!(is_there());
    });
}

#[test]
fn another_drive_is_refused() {
    let Ok(other) = Fixture::new_in(Path::new("/dev/shm")) else {
        eprintln!("skipped: /dev/shm is not writable");
        return;
    };
    let (fixture, other) = (Fixture::new().dir("me"), other.file("cache/x", 1, DATE));
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    for path in ["cache", "cache/x"] {
        let error = put(&trash, &store, &other.root().join(path)).unwrap_err();
        assert!(matches!(error, Why::OtherDrive));
    }
    assert!(other.root().join("cache/x").exists());
    // Nothing is left of the attempt.
    assert!(trash.list().unwrap().is_empty());
    assert_eq!(
        store.actions().unwrap()[0].result,
        Status::Failed(Why::OtherDrive.into())
    );
}

#[test]
fn restoring_never_replaces_anything() {
    let fixture = Fixture::new()
        .file("me/a/b/x", 1, DATE)
        .file("else/y", 1, DATE)
        .dir("me/empty")
        .file("me/data/Trash/files/lost", 1, DATE)
        .file("me/data/Trash/info/gone.trashinfo", 1, DATE);
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let (x, y) = (home.path.join("a/b/x"), fixture.root().join("else/y"));
    for path in [&x, &y, &home.path.join("empty")] {
        put(&trash, &store, path).unwrap();
    }
    let restore = |name: &str| {
        let items = trash.list().unwrap();
        let item = items.iter().find(|item| item.name == name).unwrap();
        trash.restore(&store, item)
    };
    fs::write(&x, "new").unwrap();
    fs::create_dir(home.path.join("empty")).unwrap();
    assert!(matches!(restore("x"), Err(Why::Exists)));
    assert!(matches!(restore("empty"), Err(Why::Exists)));
    assert_eq!(fs::read_to_string(&x).unwrap(), "new");
    assert!(matches!(restore("lost"), Err(Why::NoOrigin)));
    assert!(matches!(restore("gone"), Err(Why::NoOrigin)));

    fs::remove_dir_all(home.path.join("a")).unwrap();
    restore("x").unwrap();
    assert_eq!(fs::read_to_string(&x).unwrap(), "x");
    assert_eq!(
        fs::metadata(home.path.join("a/b")).unwrap().mode() & 0o777,
        0o700
    );
    fs::remove_dir(fixture.root().join("else")).unwrap();
    assert!(matches!(restore("y"), Err(Why::NoParent)));
    assert!(!fixture.root().join("else").exists());
}

#[test]
fn deleting_stays_inside_the_item() {
    let fixture = Fixture::new()
        .file("me/x/deep/file", 5000, DATE)
        .file("me/x/twice", 5000, DATE)
        .hardlink("me/x/deep/twice", "me/x/twice")
        .file("me/x/kept", 5000, DATE)
        .hardlink("me/kept", "me/x/kept")
        .symlink_outside("me/x/deep/link")
        .file("me/other", 1, DATE)
        .file("me/data/Trash/info/gone.trashinfo", 1, DATE);
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let x = home.path.join("x");
    let link = disk(&x.join("deep/link"));
    let freed = disk(&x) + disk(&x.join("deep")) + 2 * disk(&x.join("twice")) + link;
    // As the Go cache does.
    fs::set_permissions(x.join("deep"), Permissions::from_mode(0o500)).unwrap();
    put(&trash, &store, &x).unwrap();
    put(&trash, &store, &home.path.join("other")).unwrap();

    let items = trash.list().unwrap();
    let of = |name: &str| items.iter().find(|item| item.name == name).unwrap();
    let delete = |name| trash.delete(&store, of(name)).map(|action| action.bytes);
    assert_eq!([delete("x").unwrap(), delete("gone").unwrap()], [freed, 0]);
    assert!(home.path.join("kept").exists());
    assert!(fixture.outside().join("outside.txt").exists());

    // Another item with the same name since it was listed.
    let file = home.path.join("data/Trash/files/other");
    fs::rename(&file, home.path.join("moved")).unwrap();
    fs::write(&file, "new").unwrap();
    assert!(matches!(delete("other"), Err(Why::Changed)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(only(trash.list().unwrap()).name, "other");
}

/// The shell sets a low limit for the test below, which runs alone in its own process.
#[test]
fn a_very_deep_folder_can_be_deleted() {
    let output = Command::new("sh")
        .args(["-c", "ulimit -n 32 && exec \"$0\" \"$@\""])
        .arg(env::current_exe().unwrap())
        .args(["with_few_open_files", "--exact", "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    let is_done = output.status.success() && text.contains("1 passed");
    assert!(is_done, "{text}");
}

#[test]
#[ignore = "a_very_deep_folder_can_be_deleted runs it"]
fn with_few_open_files() {
    let deep = "d/".repeat(200);
    let fixture = Fixture::new()
        .file(&format!("me/data/Trash/files/x/{deep}file"), 5000, DATE)
        .file("me/data/Trash/files/x/d/last", 5000, DATE)
        .file("me/data/Trash/files/next", 5000, DATE)
        .dir("me/data/Trash/info");
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let items = trash.list().unwrap();
    let item = items.iter().find(|item| item.name == "x").unwrap();
    assert_eq!(trash.delete(&store, item).unwrap().bytes, item.bytes);
    assert_eq!(only(trash.list().unwrap()).name, "next");
}

#[test]
fn everything_is_logged() {
    let fixture = Fixture::new().file("me/x", 5000, DATE);
    let (home, store) = (home(&fixture), store(&fixture));
    let trash = Trash::new(&home, &[]);
    let x = home.path.join("x");
    let bytes = disk(&x);
    put(&trash, &store, &x).unwrap();
    put(&trash, &store, &x).unwrap_err();
    trash.restore(&store, &only(trash.list().unwrap())).unwrap();
    put(&trash, &store, &x).unwrap();
    let items = trash.list().unwrap();
    trash.delete(&store, &items[0]).unwrap();
    trash.restore(&store, &items[0]).unwrap_err();
    let gone = Status::Failed(Why::Gone.into());
    let done = Status::Done;
    let expected = [
        (What::Clean, Some("x"), bytes, &done),
        (What::Clean, None, 0, &gone),
        (What::Restore, Some("x"), bytes, &done),
        (What::Clean, Some("x"), bytes, &done),
        (What::Delete, Some("x"), bytes, &done),
        (What::Restore, Some("x"), 0, &gone),
    ];
    let actions = store.actions().unwrap();
    assert_eq!(actions.len(), expected.len());
    for (action, (what, name, bytes, result)) in actions.iter().zip(expected) {
        assert_eq!((action.what, &action.result), (what, result));
        assert_eq!(
            (action.name.as_deref(), action.bytes),
            (name.map(OsStr::new), bytes)
        );
        assert_eq!(action.path, x);
        assert!(action.time > 1_700_000_000);
    }
}

#[test]
fn what_could_not_be_logged_still_counts_as_done() {
    let fixture = Fixture::new().file("me/x", 1, DATE);
    let home = home(&fixture);
    let path = home.data().join("purgd/purgd.db");
    let store = Store::open(&path).unwrap();
    let trash = Trash::new(&home, &[]);
    let db = Connection::open(path).unwrap();
    let fail = "CREATE TRIGGER broken BEFORE INSERT ON actions WHEN NEW.result = 'done'
        BEGIN SELECT RAISE(ABORT, 'broken'); END";
    db.execute_batch(fail).unwrap();
    let moved = put(&trash, &store, &home.path.join("x")).unwrap();
    assert_eq!((&moved.result, moved.bytes), (&Status::Done, 4096));
    assert!(moved.unlogged.is_some() && !home.path.join("x").exists());
    let restored = trash.restore(&store, &only(trash.list().unwrap())).unwrap();
    assert!(restored.unlogged.is_some() && home.path.join("x").exists());

    let engine = Engine::new(home, Vec::new()).unwrap();
    let runs = engine.history().unwrap().runs;
    assert_eq!(runs.len(), 2);
    for run in runs {
        assert_eq!(run.error.unwrap().error, "the log doesn't say how it ended");
        assert!(!run.is_known);
    }
}
