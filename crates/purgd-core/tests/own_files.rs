//! Downloads never goes whole, and in it only what the user ticks.

mod common;

use std::collections::HashSet;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use common::{engine, home};
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Found, Group, Part, Picked};
use purgd_core::store::{Action, Status};
use purgd_fixtures::Fixture;

const MB: u64 = 1_000_000;

fn full() -> Fixture {
    let now = SystemTime::now();
    Fixture::new()
        .file("me/Downloads/talk.pdf", 5 * MB, now)
        .file("me/Downloads/photos/1.jpg", 2 * MB, now)
        .file("me/Downloads/photos/2.jpg", MB, now)
        .file("me/Downloads/note", 10, now)
        .file("me/Downloads/film", 3 * MB, now)
        .file("me/Documents/film", 3 * MB, now)
        .file("me/Documents/a", MB, now)
}

fn downloads(found: &Found, engine: &Engine) -> (usize, Vec<Part>) {
    let report = found.report();
    let at = report.find("downloads", &engine.home.path).unwrap();
    assert_eq!(report.items[at].group, Group::Unknown);
    (at, found.parts(&report.items[at]).unwrap())
}

fn names(parts: &[Part]) -> Vec<(&str, Option<&str>)> {
    let parts = parts.iter();
    parts.map(|part| (&*part.name, part.cannot_move)).collect()
}

/// As if every one of them was seen and ticked, also those that can't be.
fn plan_all(found: &Found, parts: &[Part]) -> Plan {
    let was_seen = true;
    let parts: Vec<_> = parts.iter().map(|part| Picked { part, was_seen }).collect();
    found.plan_with_parts(&HashSet::new(), &HashSet::new(), &parts, &|| {})
}

fn moved(engine: &Engine, plan: &Plan) -> Vec<PathBuf> {
    let is_done = |action: &&Action| action.result == Status::Done;
    let all = engine.clean(plan, &mut |_| {}).unwrap();
    all.iter().filter(is_done).map(|a| a.path.clone()).collect()
}

/// Safety rule 3.
#[test]
fn it_never_goes_whole_and_nothing_is_ticked_at_the_start() {
    let fixture = full();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let (at, _) = downloads(&found, &engine);
    let choice = report.choose(&[], true);
    assert!(choice.items.contains(&at) && !choice.ticked.contains(&at));
    assert!(!report.choose(&[], false).items.contains(&at));
    // Even if it is named, ticked and confirmed.
    assert!(!report.choose(&[at], true).ticked.contains(&at));
    let plan = found.plan(&[at].into(), &[at].into());
    assert_eq!(plan.ready().count(), 0, "{plan:#?}");
    assert!(moved(&engine, &plan).is_empty());
}

/// Safety rule 3. The name explains a file, but not what is in a folder.
#[test]
fn a_tick_is_enough_for_a_file_but_not_for_a_folder() {
    let fixture = full();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let (_, parts) = downloads(&found, &engine);
    let picked = parts.iter().map(|part| Picked {
        part,
        was_seen: false,
    });
    let picked: Vec<_> = picked.collect();
    let plan = found.plan_with_parts(&HashSet::new(), &HashSet::new(), &picked, &|| {});
    let folder = home(&fixture).join("Downloads");
    assert_eq!(
        moved(&engine, &plan),
        ["talk.pdf", "note"].map(|name| folder.join(name))
    );
    assert!(folder.join("photos/1.jpg").exists());
}

#[test]
fn every_byte_is_there_once() {
    let fixture = full();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let (at, parts) = downloads(&found, &engine);
    // The copy is an item of its own.
    let expected = [("talk.pdf", None), ("photos", None), ("note", None)];
    assert_eq!(names(&parts), expected);
    let film = report.find("~/Downloads/film", &engine.home.path);
    assert_eq!(report.items[film.unwrap()].group, Group::Review);
    assert_eq!(report.review.items, 1);
    let sum: u64 = parts.iter().map(|part| part.finding.freed).sum();
    let folder = common::disk(&home(&fixture).join("Downloads"));
    assert_eq!(sum, report.items[at].finding.freed - folder);

    let plan = plan_all(&found, &parts);
    assert_eq!(moved(&engine, &plan).len(), 3);
    let left = fs::read_dir(home(&fixture).join("Downloads")).unwrap();
    assert_eq!(left.count(), 1);
}

/// Safety rules 4 and 5.
#[test]
fn what_is_protected_unreadable_or_a_link_stays() {
    let now = SystemTime::now();
    let fixture = full()
        .file("me/Downloads/mine.txt", 10, now)
        .file("me/Downloads/deep/in/it/mine.txt", 10, now)
        .file("me/Downloads/locked/a", 10, now)
        .file("me/Downloads/closed", 10, now)
        .file("me/Downloads/app/cache/a", 2 * MB, now)
        .symlink_outside("me/Downloads/link");
    let downloads_folder = home(&fixture).join("Downloads");
    let rules = home(&fixture).join(".config/purgd/rules.toml");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let protect = |path| format!("[[entry]]\npath = '~/Downloads/{path}'\nprotect = true\n");
    let text = protect("mine.txt")
        + &protect("deep/in/it/mine.txt")
        + "[[entry]]\npath = '~/Downloads/app/cache'\nverdict = 'safe'\n";
    fs::write(rules, text).unwrap();
    let set = |name: &str, mode| {
        let path = downloads_folder.join(name);
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    };
    set("locked", 0o000);
    set("closed", 0o000);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let (_, parts) = downloads(&found, &engine);
    let mut all = names(&parts);
    all.sort_unstable();
    let unread = Some("purgd can't read all of it");
    let expected = [
        ("app", None),
        ("closed", unread),
        ("deep", Some("something in it has to stay")),
        ("locked", unread),
        ("mine.txt", Some("something in it has to stay")),
        ("note", None),
        ("photos", None),
        ("talk.pdf", None),
    ];
    assert_eq!(all, expected);
    let plan = plan_all(&found, &parts);
    // What purgd knows in it isn't ticked, and would move too.
    assert_eq!(plan.ready().count(), 3, "{plan:#?}");
    let mut done = moved(&engine, &plan);
    done.sort();
    let paths = ["note", "photos", "talk.pdf"].map(|name| downloads_folder.join(name));
    assert_eq!(done, paths);
    assert!(fs::symlink_metadata(downloads_folder.join("link")).is_ok());
    set("locked", 0o700);
    set("closed", 0o600);
}

/// Safety rule 4.
#[test]
fn what_changed_since_the_list_stays() {
    let fixture = full();
    let engine = engine(&fixture);
    let folder = home(&fixture).join("Downloads");
    let found = engine.scan(&|_| {}).unwrap();
    let (_, parts) = downloads(&found, &engine);
    let plan = plan_all(&found, &parts);
    assert_eq!(plan.ready().count(), 3);
    // The same file with the same size, and one deep inside.
    let change = |path: &Path| {
        let file = fs::File::options().write(true).open(path).unwrap();
        std::os::unix::fs::FileExt::write_at(&file, b"new", 0).unwrap();
    };
    change(&folder.join("talk.pdf"));
    change(&folder.join("photos/2.jpg"));
    assert_eq!(moved(&engine, &plan), [folder.join("note")]);
    // With both, a file and its replacement, too.
    let plan = plan_all(&found, &parts[..1]);
    fs::remove_file(folder.join("talk.pdf")).unwrap();
    fs::write(folder.join("talk.pdf"), "other").unwrap();
    assert!(moved(&engine, &plan).is_empty() && folder.join("talk.pdf").exists());
}

#[test]
fn of_two_equal_files_one_stays() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("me/Downloads/film.mp4", 2 * MB, now)
        .file("me/Downloads/film (1).mp4", 2 * MB, now);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let (_, parts) = downloads(&found, &engine);
    let copies = report.in_group(Group::Review);
    assert_eq!((copies.len(), parts.len()), (1, 1));
    let confirmed = [copies[0]].into();
    let picked = Picked {
        part: &parts[0],
        was_seen: false,
    };
    let plan = found.plan_with_parts(&[copies[0]].into(), &confirmed, &[picked], &|| {});
    let ready: Vec<_> = plan.ready().map(|item| &*item.path).collect();
    assert_eq!(ready, [&*parts[0].finding.path], "{plan:#?}");
    let is_refused = |step: &Step| matches!(step, Step::Refused(_));
    assert!(plan.items.iter().any(|item| is_refused(&item.step)));
}

/// With another name elsewhere, a file takes its space until that one is gone too.
#[test]
fn space_with_another_name_is_not_promised() {
    let fixture = full()
        .hardlink("me/Documents/talk", "me/Downloads/talk.pdf")
        .hardlink("me/Documents/1", "me/Downloads/photos/1.jpg");
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let (_, parts) = downloads(&found, &engine);
    let bytes = |name: &str| {
        parts
            .iter()
            .find(|part| part.name == name)
            .unwrap()
            .finding
            .freed
    };
    assert_eq!(bytes("talk.pdf"), 0);
    assert!(
        (MB..2 * MB).contains(&bytes("photos")),
        "{}",
        bytes("photos")
    );
}

#[test]
fn a_rule_of_the_user_does_not_open_it() {
    let fixture = full();
    let rules = home(&fixture).join(".config/purgd/rules.toml");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let rule = "[[entry]]\npath = '~/Downloads'\nverdict = 'review'\nclean = 'never-whole'\n";
    fs::write(rules, rule).unwrap();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = report.find("~/Downloads", &engine.home.path).unwrap();
    assert_eq!(report.items[at].group, Group::Immovable);
    assert!(found.parts(&report.items[at]).unwrap().is_empty());
}
