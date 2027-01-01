//! A saved scan is only a list to look at: nothing goes because of what it says. And looking at some
//! places judges them like a whole scan.

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use common::{MB, days_ago, engine, home, open_files, write, write_rules};
use purgd_core::clean::Step;
use purgd_core::engine::{Engine, Found, Group, Report, Row};
use purgd_core::platform::{Home, parse_mounts};
use purgd_core::store::Status;
use purgd_fixtures::{Fixture, Running};
use rusqlite::Connection;

const EXTENSIONS: &str = ".config/Code/CachedExtensionVSIXs";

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
    write_rules(
        &fixture,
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
fn an_old_scan_only_fills_the_list() {
    let fixture = many_kinds();
    let home = home(&fixture);
    scan_and_save(&engine(&fixture), None);
    fs::remove_dir_all(home.join(".cache/pip")).unwrap();
    // Made again by its app.
    fs::remove_dir_all(home.join(".cache/uv")).unwrap();
    write(&home.join(".cache/uv/b"), vec![1; 4_000_000]);
    fs::write(home.join(".npm/_cacache/new"), vec![1; 7_000_000]).unwrap();
    fs::remove_file(home.join("dev/app/Cargo.toml")).unwrap();
    // Another file with the name of an old one.
    fs::rename(home.join("Downloads/other"), home.join("other")).unwrap();
    fs::write(home.join("Downloads/other"), "mine").unwrap();
    // A link in the place of an item.
    fs::rename(home.join(".config/Slack/Cache"), home.join("moved")).unwrap();
    std::os::unix::fs::symlink(home.join("moved"), home.join(".config/Slack/Cache")).unwrap();
    let engine = engine(&fixture);
    let found = saved(&engine, None);
    let report = found.report();
    let shown = paths(&found, &home);
    for gone in [".cache/pip", "Downloads/other", ".config/Slack/Cache"] {
        assert!(!shown.iter().any(|path| path == gone), "{gone}: {shown:#?}");
    }
    // The question has what is there now.
    let at = |path: &str| report.find(&format!("~/{path}"), &home).unwrap();
    let items = [".npm/_cacache", ".cache/uv", "dev/app/target"].map(at);
    let plan = found.plan(&items.into(), true).unwrap();
    let ready: Vec<_> = plan.ready().map(|item| (&*item.path, item.bytes)).collect();
    assert_eq!(ready.len(), 2, "{plan:#?}");
    assert_eq!(ready[0].0, home.join(".npm/_cacache"));
    // The old file also has a name that nobody looked for.
    assert!((7 * MB..8 * MB).contains(&ready[0].1));
    assert_eq!(ready[1].0, home.join(".cache/uv"));
    assert!(home.join("dev/app/target").exists());
}

/// What a wrong or changed database says is only shown. All of it is ticked here, as if it were
/// Safe.
#[test]
fn nothing_in_the_database_makes_anything_go() {
    let now = SystemTime::now();
    let fixture = many_kinds()
        .file("else/data", 2 * MB, now)
        .file("me/Pictures/mine", 2 * MB, now)
        .symlink("me/link", "Pictures");
    let home = home(&fixture);
    let target = "dev/app/target";
    let outside = fixture.root().join("else");
    let places = [
        home.join(target),
        home.join("Pictures/mine"),
        home.join("Pictures"),
        home.join(".config/Slack"),
        home.join(".ssh"),
        home.join("link/mine"),
        home.join("dev/../Pictures/mine"),
        home.clone(),
        outside,
    ];
    for place in places {
        let engine = engine(&fixture);
        scan_and_save(&engine, None);
        let db = Connection::open(engine.home.data().join("purgd/purgd.db")).unwrap();
        let query = "SELECT found FROM saved_scans";
        let text: String = db.query_row(query, [], |row| row.get(0)).unwrap();
        let mut all: serde_json::Value = serde_json::from_str(&text).unwrap();
        // The row of the npm cache is about this place now.
        let findings = all["findings"].as_array_mut().unwrap().iter_mut();
        let npm = home.join(".npm/_cacache");
        let mut npm = findings.filter(|one| one["path"] == npm.to_str().unwrap());
        let npm = npm.next().unwrap();
        npm["path"] = place.to_str().unwrap().into();
        npm["freed"] = 5_000_000.into();
        db.execute("UPDATE saved_scans SET found = ?", [all.to_string()])
            .unwrap();

        let found = saved(&engine, None);
        let report = found.report();
        let rows = report.items.iter().enumerate();
        let row = rows.filter(|(_, row)| row.finding.path == place && row.finding.freed == 5 * MB);
        let items: HashSet<_> = row.map(|(i, _)| i).collect();
        assert_eq!(items.len(), 1, "{place:?}");
        for is_asked in [true, false] {
            let plan = found.plan(&items, is_asked).unwrap();
            assert_eq!(plan.ready().count(), 0, "{place:?}: {plan:#?}");
            assert!(engine.clean(&plan, &mut |_| {}).unwrap().is_empty());
        }
        assert!(place.exists());
    }
    // One that can't be read is none.
    let engine = engine(&fixture);
    let db = Connection::open(engine.home.data().join("purgd/purgd.db")).unwrap();
    for text in ["", "{}", "[1]"] {
        db.execute("UPDATE saved_scans SET found = ?", [text])
            .unwrap();
        assert!(engine.saved(None).unwrap().is_none());
    }
}

/// It can be swapped while the user looks at the list.
#[test]
fn a_file_that_was_swapped_or_changed_stays() {
    type Change = fn(&Path);
    let changes: [Change; 3] = [
        |file| {
            fs::rename(file, file.with_extension("old")).unwrap();
            fs::write(file, vec![2; 3_000_000]).unwrap();
        },
        |file| fs::write(file, vec![2; 3_000_000]).unwrap(),
        |file| {
            fs::rename(file, file.with_extension("old")).unwrap();
            std::os::unix::fs::symlink(file.with_extension("old"), file).unwrap();
        },
    ];
    for change in changes {
        let fixture = many_kinds();
        let (engine, file) = (engine(&fixture), home(&fixture).join("Downloads/other"));
        scan_and_save(&engine, Some(&home(&fixture).join("Downloads")));
        let found = saved(&engine, Some(file.parent().unwrap()));
        let at = found.report().find("~/Downloads/other", &engine.home.path);
        let items = HashSet::from([at.unwrap()]);
        assert_eq!(found.plan(&items, true).unwrap().ready().count(), 1);
        change(&file);
        let plan = found.plan(&items, true).unwrap();
        assert_eq!((plan.items.len(), plan.ready().count()), (1, 0));
    }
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
    let other = "[[entry]]\npath = '~/elsewhere'\nverdict = 'safe'\n";
    write_rules(&fixture, other);
    assert!(!count());
    write_rules(&fixture, &before);
    assert!(count());
    // As if another version had written it.
    let db = Connection::open(home.join(".local/share/purgd/purgd.db")).unwrap();
    let query = "UPDATE saved_scans SET knowledge = knowledge + 1";
    db.execute(query, []).unwrap();
    assert!(!count());
}

#[test]
fn nothing_private_is_saved() {
    let fixture = many_kinds();
    let engine = engine(&fixture);
    write(&home(&fixture).join(".ssh/large"), vec![1; 2_000_000]);
    scan_and_save(&engine, None);
    let db = Connection::open(engine.home.data().join("purgd/purgd.db")).unwrap();
    let query = "SELECT found FROM saved_scans";
    let text: String = db.query_row(query, [], |row| row.get(0)).unwrap();
    assert!(text.contains(home(&fixture).join(".npm/_cacache").to_str().unwrap()));
    // Only the folder, for its size.
    assert!(text.contains("/.ssh\"") && !text.contains("/.ssh/"));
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
fn what_is_restored_needs_a_new_scan() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let clean = |found: &Found| {
        let choice = found.report().choose(&[], false);
        let plan = found
            .plan(&choice.items.into_iter().collect(), false)
            .unwrap();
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
    assert!(engine.saved(None).unwrap().is_none());
    scan_and_save(&engine, None);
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
    (engine.root, engine.open_files) = (root, open_files);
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
    let other = Running::holding(&home.join(".cache/pip/a"));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    drop(other);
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

fn with_parts() -> Fixture {
    let names = [("film.mkv", 4), ("song.ogg", 1), ("talk.mp4", 3)];
    names
        .into_iter()
        .fold(Fixture::new(), |fixture, (name, size)| {
            fixture.file(
                &format!("me/{EXTENSIONS}/{name}"),
                size * MB,
                SystemTime::now(),
            )
        })
}

#[test]
fn a_part_passes_the_same_checks_as_an_item() {
    let fixture = with_parts();
    let (engine, folder) = (engine(&fixture), home(&fixture).join(EXTENSIONS));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = report.find("vs-code", &engine.home.path).unwrap();
    let parts = found.parts(&report.items[at]).unwrap();
    let names: Vec<_> = parts.iter().map(|part| &*part.name).collect();
    assert_eq!(names, ["film.mkv", "talk.mp4", "song.ogg"]);
    // Only the folder itself is left out.
    let sum: u64 = parts.iter().map(|part| part.finding.freed).sum();
    let all = report.items[at].finding.freed;
    assert_eq!(sum, all - common::disk(&folder));
    let all: Vec<_> = parts.iter().map(|part| &part.finding).collect();
    let none = HashSet::new();
    // With the whole item they go already.
    assert_eq!(
        found
            .plan_with_parts(&[at].into(), &all, true)
            .unwrap()
            .items
            .len(),
        1
    );

    let plan = found.plan_with_parts(&none, &all, true).unwrap();
    let _other = Running::holding(&folder.join("talk.mp4"));
    // One is in use now, and one was replaced after the scan.
    fs::rename(folder.join("song.ogg"), fixture.root().join("old")).unwrap();
    fs::write(folder.join("song.ogg"), "new").unwrap();
    let results = engine.clean(&plan, &mut |_| {}).unwrap();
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
    let name = "film.mkv from VS Code downloads";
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
            .find(&format!("~/{EXTENSIONS}"), &engine.home.path)
            .unwrap();
        found.parts(&report.items[at]).unwrap().len()
    };
    assert_eq!(parts(&with_parts()), 3);
    let kept = with_parts();
    let rule = format!("[[entry]]\npath = '~/{EXTENSIONS}/song.ogg'\nprotect = true\n");
    write_rules(&kept, &rule);
    assert_eq!(parts(&kept), 0);
}

/// Safety rule 3.
#[test]
fn what_needs_a_look_only_goes_with_a_tick() {
    let fixture = many_kinds();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let paths = ["dev/app/target", "dev/api/.venv", "Downloads/film"];
    let at = |path: &str| report.find(&format!("~/{path}"), &home).unwrap();
    let review = HashSet::from(paths.map(at));
    for is_asked in [true, false] {
        let choice = report.choose(&[], is_asked);
        assert!(choice.ticked.is_disjoint(&review));
    }
    let plan = found.plan(&review, true).unwrap();
    let ready: HashSet<_> = plan.ready().map(|item| item.path.clone()).collect();
    assert_eq!(ready, paths.map(|path| home.join(path)).into());
    // As with --yes, where nobody ticks.
    assert_eq!(found.plan(&review, false).unwrap().ready().count(), 0);
}

/// The open list and the saved scan say the same, and a new round finds only what is left.
#[test]
fn what_went_is_taken_out_of_the_list_and_of_the_saved_scan() {
    let old = days_ago(3);
    let copy = vec![7; 1_500_000];
    let fixture = many_kinds()
        .file("me/stuff/app/Cargo.toml", 10, old)
        .file("me/stuff/app/target/a", 2 * MB, old)
        .file("me/stuff/a", MB, old)
        .file("me/Games/World/a", 4 * MB, old)
        .file("me/Games/World/b", 5 * MB, old)
        .file("me/Games/Maze", 6 * MB, old);
    let (engine, home) = (engine(&fixture), home(&fixture));
    for name in [
        "Documents/x.pdf",
        "Downloads/x (1).pdf",
        "Downloads/x (2).pdf",
    ] {
        write(&home.join(name), copy.clone());
    }
    let mut found = engine.scan(&|_| {}).unwrap();
    found.save(&found.report()).unwrap();
    let at = |found: &Found, path: &str| {
        let report = found.report();
        let mut items = report.items.iter();
        items.position(|item| item.finding.path == home.join(path))
    };
    let bytes = |found: &Found, path: &str| {
        let i = at(found, path).unwrap();
        found.report().items[i].finding.freed
    };
    // An item with one inside it, a part of an unknown folder, and the best of three copies.
    let (outer, inner) = ("stuff", "stuff/app/target");
    assert!(at(&found, outer).is_some() && at(&found, inner).is_some());
    let before = bytes(&found, "Games");
    let round = |found: &mut Found, items: &[&str], part: Option<(&str, &str)>| {
        let actions = {
            let report = found.report();
            let items = items.iter().map(|path| at(found, path).unwrap()).collect();
            let inside = part.map(|(path, _)| {
                let folder = &report.items[at(found, path).unwrap()];
                found.parts(folder).unwrap()
            });
            let inside = inside.iter().flatten();
            let part = inside.filter(|one| part.is_some_and(|(_, name)| one.name == name));
            let mut parts: Vec<_> = part.map(|part| &part.finding).collect();
            let copies = found.copies(&report);
            let best_ones = copies.iter().filter_map(|row| match row {
                Row::Around(all) => match &all.rows[0] {
                    Row::Best(best) => Some(*best),
                    _ => None,
                },
                _ => None,
            });
            parts.extend(
                best_ones.filter(|one| one.path.extension().is_some_and(|end| end == "pdf")),
            );
            let plan = found.plan_with_parts(&items, &parts, true).unwrap();
            assert_eq!(plan.ready().count(), plan.items.len(), "{plan:#?}");
            engine.clean(&plan, &mut |_| {}).unwrap()
        };
        assert!(actions.iter().all(|action| action.result == Status::Done));
        found.take_out(&actions);
        let (now, saved) = (found.report(), saved(&engine, None));
        assert_eq!(said(&saved.report()), said(&now));
        let sums = |report: &Report| {
            [
                report.safe,
                report.review,
                report.duplicates,
                report.unknown,
            ]
        };
        assert_eq!(sums(&saved.report()), sums(&now));
        actions.len()
    };
    let part = Some(("Games", "World"));
    assert!(round(&mut found, &[outer, inner], part) >= 3);
    assert!(at(&found, outer).is_none() && at(&found, inner).is_none());
    assert!((9 * MB..10 * MB).contains(&(before - bytes(&found, "Games"))));
    let documents = home.join("Documents/x.pdf");
    assert!(!documents.exists());
    let report = found.report();
    let copies = report
        .items
        .iter()
        .filter(|item| item.finding.may_be_duplicate_of.is_some());
    let copies: Vec<_> = copies.map(|item| &item.finding.path).collect();
    // One of the two is the best one now.
    let copies = copies
        .iter()
        .filter(|path| path.ends_with("x (2).pdf") || path.ends_with("x (1).pdf"));
    assert_eq!(copies.count(), 1);
    drop(report);
    // Something was taken from it, but not since the last look.
    assert_eq!(round(&mut found, &["Games"], None), 2);
    assert!(at(&found, "Games").is_none() && !home.join("Games").exists());
    let is_there = |name: &&&str| home.join("Downloads").join(name).exists();
    assert_eq!(
        ["x (1).pdf", "x (2).pdf"].iter().filter(is_there).count(),
        1
    );
    let report = found.report();
    let mut left = report.items.iter();
    assert!(!left.any(|item| item.finding.path.to_string_lossy().contains("x (")));
}

/// Better none than a wrong one. The clean itself was fine.
#[test]
fn a_saved_scan_that_can_not_be_updated_goes() {
    let fixture = many_kinds();
    let engine = engine(&fixture);
    scan_and_save(&engine, None);
    let mut found = engine.scan(&|_| {}).unwrap();
    let database = Connection::open(engine.home.data().join("purgd/purgd.db")).unwrap();
    let broken = "UPDATE saved_scans SET found = '{'";
    database.execute(broken, []).unwrap();
    let pip = found.report().find("pip", &engine.home.path).unwrap();
    let plan = found.plan(&HashSet::from([pip]), true).unwrap();
    let actions = engine.clean(&plan, &mut |_| {}).unwrap();
    found.take_out(&actions);
    let scans = "SELECT count(*) FROM saved_scans";
    let left: i64 = database.query_row(scans, [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0);
}
