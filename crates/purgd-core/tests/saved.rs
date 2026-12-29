//! A saved scan only says where to look. And looking at some places judges them like a whole scan.

mod common;

use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, SystemTime};

use common::{engine, home};
use purgd_core::clean::Step;
use purgd_core::engine::{Engine, Found, Group, Picked, Report};
use purgd_core::platform::{Home, parse_mounts};
use purgd_core::store::Status;
use purgd_fixtures::Fixture;
use rusqlite::Connection;

const MB: u64 = 1_000_000;
const TELEGRAM: &str = ".var/app/org.telegram.desktop/data/TelegramDesktop/tdata/temp_data";

fn days_ago(days: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn scan_and_save(engine: &Engine, folder: Option<&Path>) {
    let found = match folder {
        Some(folder) => engine.scan_folder(folder, &|_| {}),
        None => engine.scan(&|_| {}),
    };
    let found = found.unwrap();
    found.save(&found.report()).unwrap();
}

fn saved<'e>(engine: &'e Engine, folder: Option<&Path>) -> Found<'e> {
    engine.saved(folder).unwrap().expect("a saved scan")
}

/// All that is said about what could go.
fn said(report: &Report) -> Vec<(PathBuf, Group, String)> {
    let items = report.items.iter();
    let items = items.filter(|item| item.group != Group::Kept);
    let items = items.map(|item| {
        let all = serde_json::to_string(item).unwrap();
        (item.finding.path.clone(), item.group, all)
    });
    items.collect()
}

fn paths(found: &Found, home: &Path) -> Vec<String> {
    let said = said(&found.report()).into_iter();
    let said = said.map(|(path, ..)| path.strip_prefix(home).unwrap().display().to_string());
    said.collect()
}

fn hold(path: &Path) -> Child {
    // purgd's own files are never in the way, so another program opens it.
    let file = File::open(path).unwrap();
    let mut command = Command::new("sleep");
    command.arg("60").stdin(file).spawn().unwrap()
}

fn many_kinds() -> Fixture {
    let now = SystemTime::now();
    let iso = "me/Downloads/old.iso";
    let fixture = Fixture::new()
        .file("me/.npm/_cacache/a", 3 * MB, now)
        .file("me/.cache/pip/a", 2 * MB, now)
        .file("me/.cache/uv/a", 2 * MB, now)
        .hardlink("me/dev/api/.venv/a", "me/.cache/uv/a")
        .hardlink("me/elsewhere/a", "me/.npm/_cacache/a")
        .file("me/dev/api/pyproject.toml", 10, now)
        .file("me/dev/app/Cargo.toml", 10, now)
        .file("me/dev/app/target/a", 5 * MB, now)
        .file("me/dev/app/target/package/x/Cargo.toml", 10, now)
        .file("me/dev/app/target/package/x/target/a", MB, now)
        .file("me/.config/Slack/Cache/a", MB, now)
        .file("me/.ssh/id_secret", 100, now)
        // One rule fits all of this folder only by a file that isn't an item.
        .file("me/work/new", 10, now)
        .file("me/work/app/Cargo.toml", 10, days_ago(90))
        .file("me/work/app/target/a", 4 * MB, days_ago(90))
        .file(iso, 2 * MB, days_ago(90))
        .file("me/Documents/deep/film", 2 * MB + 5, now)
        .file("me/Downloads/film", 2 * MB + 5, now)
        .file("me/Downloads/other", 3 * MB, now);
    write(
        &home(&fixture).join(".config/purgd/rules.toml"),
        "[[entry]]\npath = '~/work'\nverdict = 'safe'\nolder-than-days = 30\n",
    );
    fixture
}

#[test]
fn some_places_are_judged_like_in_a_whole_scan() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let whole = engine.scan(&|_| {}).unwrap();
    whole.save(&whole.report()).unwrap();
    let expected = said(&whole.report());
    let names = paths(&whole, &home);
    for name in [
        ".cache/uv",
        "dev/app/target",
        "dev/api/.venv",
        "work/app/target",
        "Downloads/film",
    ] {
        assert!(
            names.iter().any(|found| found == name),
            "{name}: {names:#?}"
        );
    }
    assert_eq!(said(&saved(&engine, None).report()), expected);

    // One folder, scanned or from the scan of everything, and each item alone.
    // What purgd doesn't know depends on where a list starts.
    let is_known = |group: &Group| *group != Group::Unknown;
    for folder in ["dev", "Downloads", "work", ".cache", "."] {
        let folder = home.join(folder);
        let inside = expected
            .iter()
            .filter(|(path, group, _)| path.starts_with(&folder) && is_known(group));
        let inside: Vec<_> = inside
            .map(|(path, group, _)| (path.clone(), *group))
            .collect();
        assert!(!inside.is_empty());
        let scanned = engine.scan_folder(&folder, &|_| {}).unwrap();
        for found in [scanned, saved(&engine, Some(&folder))] {
            let found = said(&found.report()).into_iter();
            let found = found.map(|(path, group, _)| (path, group));
            let found: Vec<_> = found.filter(|(_, group)| is_known(group)).collect();
            assert_eq!(found, inside, "{folder:?}");
        }
    }
    for (path, group, _) in &expected {
        let found = engine.known(path.to_str().unwrap()).unwrap().unwrap();
        let said = said(&found.report());
        assert!(
            said.iter().any(|(at, now, _)| (at, now) == (path, group)),
            "{path:?}"
        );
    }
}

#[test]
fn an_old_scan_is_never_trusted() {
    let fixture = many_kinds();
    let home = home(&fixture);
    scan_and_save(&engine(&fixture), None);
    fs::remove_dir_all(home.join(".cache/pip")).unwrap();
    fs::remove_dir_all(home.join(".cache/uv")).unwrap();
    fs::write(home.join(".npm/_cacache/new"), vec![1; 7_000_000]).unwrap();
    fs::remove_file(home.join("dev/app/Cargo.toml")).unwrap();
    // A link in the place of an item.
    fs::rename(home.join(".config/Slack/Cache"), home.join("moved")).unwrap();
    std::os::unix::fs::symlink(home.join("moved"), home.join(".config/Slack/Cache")).unwrap();
    let engine = engine(&fixture);
    let found = saved(&engine, None);
    let report = found.report();
    assert_eq!(
        report.in_group(Group::Safe).len(),
        1,
        "{:#?}",
        paths(&found, &home)
    );
    let npm = report.items[report.in_group(Group::Safe)[0]].finding;
    assert_eq!(npm.path, home.join(".npm/_cacache"));
    // The old file also has a name that this look didn't see.
    assert!((7 * MB..8 * MB).contains(&npm.freed), "{npm:?}");
    let left = paths(&found, &home);
    assert!(
        !left.iter().any(|path| path == "dev/app/target"),
        "{left:#?}"
    );
}

/// It has no places that only the new ones know, and nobody would notice.
#[test]
fn a_scan_with_other_rules_or_another_purgd_does_not_count() {
    let fixture = many_kinds();
    let home = home(&fixture);
    let rules = home.join(".config/purgd/rules.toml");
    let before = fs::read_to_string(&rules).unwrap();
    let count = || engine(&fixture).saved(None).unwrap().is_some();
    scan_and_save(&engine(&fixture), None);
    assert!(count());
    write(
        &rules,
        "[[entry]]\npath = '~/elsewhere'\nverdict = 'safe'\n",
    );
    assert!(!count());
    write(&rules, &before);
    assert!(count());
    // As if another version had written it.
    let db = Connection::open(home.join(".local/share/purgd/purgd.db")).unwrap();
    let query = "UPDATE saved_scans SET knowledge = knowledge + 1";
    db.execute(query, []).unwrap();
    assert!(!count());
}

#[test]
fn only_places_are_saved_and_nothing_private() {
    let fixture = many_kinds();
    let engine = engine(&fixture);
    scan_and_save(&engine, None);
    let db = Connection::open(engine.home.data().join("purgd/purgd.db")).unwrap();
    let mut query = db.prepare("SELECT path FROM places").unwrap();
    let places = query.query_map([], |row| row.get::<_, Vec<u8>>(0)).unwrap();
    let places: Vec<_> = places.map(Result::unwrap).collect();
    let has = |text: &str| {
        let text = text.as_bytes();
        places
            .iter()
            .any(|place| place.windows(text.len()).any(|part| part == text))
    };
    assert!(has(home(&fixture).join(".npm/_cacache").to_str().unwrap()));
    assert!(!has(".ssh") && !has("Documents/"));
}

const NOON: i64 = 2_000_000_000;
const HOUR: i64 = 3600;

#[test]
fn a_saved_scan_is_for_a_day_and_for_what_it_covers() {
    let fixture = many_kinds();
    let home = home(&fixture);
    let [dev, app, cache] = ["dev", "dev/app", ".cache"].map(|path| home.join(path));
    let mut engine = engine(&fixture);
    let time = |engine: &Engine, folder: Option<&PathBuf>| {
        let folder = folder.map(PathBuf::as_path);
        Some(engine.saved(folder).unwrap()?.saved.unwrap())
    };

    engine.now = || NOON;
    assert!(engine.saved(None).unwrap().is_none());
    scan_and_save(&engine, Some(&dev));
    assert_eq!(time(&engine, Some(&app)), Some(NOON));
    assert_eq!(
        (time(&engine, None), time(&engine, Some(&cache))),
        (None, None)
    );

    engine.now = || NOON + HOUR;
    scan_and_save(&engine, None);
    assert_eq!(time(&engine, Some(&dev)), Some(NOON + HOUR));
    // The newest one counts, and one folder leaves the scan of everything as it was.
    engine.now = || NOON + 2 * HOUR;
    scan_and_save(&engine, Some(&dev));
    assert_eq!(time(&engine, Some(&dev)), Some(NOON + 2 * HOUR));
    assert_eq!(time(&engine, Some(&cache)), Some(NOON + HOUR));
    assert_eq!(time(&engine, None), Some(NOON + HOUR));

    engine.now = || NOON + 25 * HOUR;
    assert_eq!(time(&engine, None), None);
    assert_eq!(time(&engine, Some(&dev)), Some(NOON + 2 * HOUR));
    // The clock was wrong back then.
    engine.now = || NOON - HOUR;
    assert_eq!(
        (time(&engine, None), time(&engine, Some(&dev))),
        (None, None)
    );
}

#[test]
fn what_is_restored_is_in_the_list_again() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let clean = |found: &Found| {
        let choice = found.report().choose(&[], false);
        let plan = found.plan(&choice.items.into_iter().collect(), &HashSet::new());
        engine.clean(&plan, &mut |_| {}).unwrap();
    };
    clean(&engine.scan(&|_| {}).unwrap());
    // This one never saw what was in the Trash by then.
    scan_and_save(&engine, None);
    assert!(!paths(&saved(&engine, None), &home).contains(&".cache/pip".to_owned()));
    let trash = engine.trash().unwrap();
    engine
        .restore(&trash.iter().collect::<Vec<_>>(), &mut |_| {})
        .unwrap();
    let found = saved(&engine, None);
    assert!(paths(&found, &home).contains(&".cache/pip".to_owned()));
    // And after a clean, no more.
    clean(&found);
    assert!(!paths(&saved(&engine, None), &home).contains(&".cache/pip".to_owned()));
}

#[test]
fn a_known_place_or_a_path_needs_no_scan() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let path = home.join("dev/app/target");
    for (text, expected) in [
        ("npm", ".npm/_cacache"),
        ("pip-cache", ".cache/pip"),
        ("~/.cache/uv", ".cache/uv"),
        (path.to_str().unwrap(), "dev/app/target"),
    ] {
        let found = engine.known(text).unwrap().unwrap();
        let first = paths(&found, &home).into_iter().next();
        assert_eq!(first.as_deref(), Some(expected), "{text}");
        let others = said(&found.report()).into_iter();
        let others = others.filter(|(path, ..)| !path.starts_with(home.join(expected)));
        assert_eq!(others.count(), 0, "{text}");
    }
    // These have to be found.
    for text in ["app", "rust-build-output:dev/app/target", "slack-web-cache"] {
        assert!(engine.known(text).unwrap().is_none(), "{text}");
    }
}

#[test]
fn links_and_other_drives_are_refused() {
    let fixture = many_kinds()
        .symlink("me/link", "dev")
        .symlink_outside("me/out");
    let (root, home) = (fixture.root(), home(&fixture));
    let mounts = format!(
        "1 0 8:1 / / rw - ext4 /dev/a rw
2 1 8:2 / {home}/usb rw - ext4 /dev/b rw
3 1 0:40 / {home}/share rw - nfs4 server:/x rw
",
        home = home.display()
    );
    let mounts = parse_mounts(mounts.as_bytes()).unwrap();
    let mut engine = Engine::new(Home::new(home.clone()), mounts).unwrap();
    engine.root = root;
    for (path, reason) in [
        ("link", "goes through a link"),
        ("link/app", "goes through a link"),
        ("out", "goes through a link"),
        ("usb/a", "on a separate drive"),
        ("dev/../share", "on a network drive"),
        ("nothing", "Can't look at"),
        ("dev/app/Cargo.toml", "is not a folder"),
    ] {
        let path = home.join(path);
        let error = engine.scan_folder(&path, &|_| {}).err().expect("refused");
        assert!(error.to_string().contains(reason), "{path:?}: {error}");
        if reason != "is not a folder" {
            assert!(engine.saved(Some(&path)).is_err(), "{path:?}");
            assert!(engine.known(path.to_str().unwrap()).is_err(), "{path:?}");
        }
    }
}

#[test]
fn what_is_in_use_is_in_no_sum() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let before = engine.scan(&|_| {}).unwrap().report().safe;
    let mut other = hold(&home.join(".cache/pip/a"));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    other.kill().unwrap();
    other.wait().unwrap();
    let pip = report.find("pip", &home).unwrap();
    assert!(report.items[pip].is_in_use());
    assert!(!report.in_group(Group::Safe).contains(&pip));
    let freed = report.items[pip].finding.freed;
    assert_eq!(
        (report.safe.items, report.safe.bytes),
        (before.items - 1, before.bytes - freed)
    );
    assert!(!report.choose(&[], true).items.contains(&pip));
}

fn with_media() -> Fixture {
    let names = [("film.mkv", 4), ("song.ogg", 1), ("talk.mp4", 3)];
    names
        .into_iter()
        .fold(Fixture::new(), |fixture, (name, size)| {
            fixture.file(
                &format!("me/{TELEGRAM}/{name}"),
                size * MB,
                SystemTime::now(),
            )
        })
}

#[test]
fn a_part_passes_the_same_checks_as_an_item() {
    let fixture = with_media();
    let (engine, folder) = (engine(&fixture), home(&fixture).join(TELEGRAM));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = report.find("telegram", &engine.home.path).unwrap();
    let parts = found.parts(&report.items[at]).unwrap();
    let names: Vec<_> = parts.iter().map(|part| &*part.name).collect();
    assert_eq!(names, ["film.mkv", "talk.mp4", "song.ogg"]);
    // Only the folder itself is left out.
    let sum: u64 = parts.iter().map(|part| part.finding.freed).sum();
    let all = report.items[at].finding.freed;
    assert_eq!(sum, all - common::disk(&folder));
    let picked = |part| Picked {
        part,
        was_seen: false,
    };
    let all: Vec<_> = parts.iter().map(picked).collect();
    let none = HashSet::new();
    // With the whole item they go already.
    assert_eq!(
        found
            .plan_with_parts(&[at].into(), &none, &all, &|| {})
            .items
            .len(),
        1
    );

    let mut other = hold(&folder.join("talk.mp4"));
    let plan = found.plan_with_parts(&none, &none, &all, &|| {});
    // One is in use now, and one was replaced after the scan.
    fs::remove_file(folder.join("song.ogg")).unwrap();
    File::create(folder.join("new")).unwrap();
    fs::write(folder.join("song.ogg"), "new").unwrap();
    let results = engine.clean(&plan, &mut |_| {}).unwrap();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(
        plan.items.iter().all(|item| item.step == Step::Ready),
        "{plan:#?}"
    );
    let results = results.iter();
    let done = results.map(|action| (action.path.file_name().unwrap(), &action.result));
    let failed = done.filter(|(_, result)| **result != Status::Done);
    let failed: Vec<_> = failed.map(|(name, _)| name).collect();
    assert_eq!(failed, ["talk.mp4", "song.ogg"]);
    assert!(folder.join("talk.mp4").exists() && folder.join("song.ogg").exists());

    // One entry of its own in the Trash and in the history.
    let trash = engine.trash().unwrap();
    assert_eq!(trash.len(), 1);
    assert_eq!(trash[0].path, folder.join("film.mkv"));
    let name = "film.mkv from Telegram media";
    assert_eq!(trash[0].name.as_deref(), Some(name));
    let runs = engine.history().unwrap().runs;
    assert!(
        runs.iter().any(|run| run.items == [name]),
        "{:?}",
        runs.len()
    );
}

#[test]
fn an_item_with_something_that_stays_does_not_open() {
    let parts = |fixture: &Fixture| {
        let engine = engine(fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let at = report
            .find(&format!("~/{TELEGRAM}"), &engine.home.path)
            .unwrap();
        found.parts(&report.items[at]).unwrap().len()
    };
    assert_eq!(parts(&with_media()), 3);
    let kept = with_media();
    let rule = format!("[[entry]]\npath = '~/{TELEGRAM}/song.ogg'\nprotect = true\n");
    write(&home(&kept).join(".config/purgd/rules.toml"), &rule);
    assert_eq!(parts(&kept), 0);
}

/// Safety rule 3.
#[test]
fn a_tick_is_only_enough_for_build_output() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = |path: &str| report.find(&format!("~/{path}"), &home).unwrap();
    let (target, others) = (
        at("dev/app/target"),
        ["dev/api/.venv", "Downloads/film"].map(at),
    );
    let review = HashSet::from([target, others[0], others[1]]);
    for is_asked in [true, false] {
        let choice = report.choose(&[], is_asked);
        assert!(choice.ticked.is_disjoint(&review));
    }
    let confirmed = report.confirmed_by_tick(&review, &HashSet::new());
    assert_eq!(confirmed, [target].into());
    // One that is open on the screen, but only if it is ticked too.
    let opened = HashSet::from([others[0]]);
    assert_eq!(
        report.confirmed_by_tick(&review, &opened),
        [target, others[0]].into()
    );
    let ticked = HashSet::from([target]);
    assert_eq!(report.confirmed_by_tick(&ticked, &opened), ticked);
    let plan = found.plan(&review, &confirmed);
    let ready: Vec<_> = plan.ready().map(|item| &item.path).collect();
    assert_eq!(ready, [&home.join("dev/app/target")]);
    // As with --yes, where nobody ticks.
    assert_eq!(found.plan(&review, &HashSet::new()).ready().count(), 0);
}
