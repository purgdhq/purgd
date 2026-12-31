//! What purgd doesn't know: it has a row, and only the user can let it go. See safety rule 3.

mod common;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use common::{days_ago, engine, home, moved, write_rules};
use purgd_core::assess::Source;
use purgd_core::clean::Plan;
use purgd_core::engine::{Engine, Found, Group, Item, Order, Part, Report, SMALL};
use purgd_core::platform::{Home, parse_mounts};
use purgd_fixtures::Fixture;

const PART: u64 = 200_000;

fn files<'f>(fixture: Fixture, files: impl IntoIterator<Item = (&'f str, u64)>) -> Fixture {
    let mut files = files.into_iter();
    files
        .try_fold(fixture, |fixture, (path, size)| {
            Some(fixture.file(path, size * PART, SystemTime::now()))
        })
        .unwrap()
}

fn mixed() -> Fixture {
    files(
        Fixture::new(),
        [
            ("me/Spiele/one/data/a", 40),
            ("me/Spiele/two/a", 20),
            ("me/disk.img", 30),
            ("me/dev/app/src/a", 9),
            ("me/dev/app/target/a", 25),
            ("me/dev/app/Cargo.toml", 0),
            ("me/.npm/_cacache/a", 12),
            ("me/.local/share/player/a", 15),
            ("me/.config/editor/a", 11),
            ("me/.cache/thing/a", 13),
            ("me/.local/state/thing/a", 14),
            ("me/.var/app/org.x.y/data/a", 16),
            ("me/.old/a", 17),
            ("me/.ssh/key", 10),
            ("me/Documents/report/a", 18),
            ("me/Videos/film.mkv", 50),
            ("me/tiny/a", 0),
        ],
    )
}

fn rows<'r>(report: &'r Report, home: &Path) -> Vec<(String, &'r Item<'r>)> {
    let rows = report.rows(Order::Largest).into_iter();
    let rows = rows.map(|i| {
        let item = &report.items[i];
        let path = item.finding.path.strip_prefix(home).unwrap();
        (path.display().to_string(), item)
    });
    rows.collect()
}

fn part<'p>(parts: &'p [Part], name: &str) -> &'p Part {
    let mut parts = parts.iter();
    parts.find(|part| part.name == name).expect(name)
}

/// A plan for what this path is, whether it is a row or in one, with every tick that there is.
fn plan_for(found: &Found, path: &Path) -> Plan {
    let report = found.report();
    let mut around = report.items.iter().enumerate();
    let around = around.rfind(|(_, item)| path.starts_with(&item.finding.path));
    let (at, item) = around.expect("a row");
    if item.finding.path == path {
        return found.plan(&[at].into(), true).unwrap();
    }
    let mut parts = found.parts(item).unwrap();
    loop {
        let inner = parts
            .into_iter()
            .find(|part| path.starts_with(&part.finding.path));
        let inner = inner.expect("a part");
        if inner.finding.path == path {
            return found
                .plan_with_parts(&HashSet::new(), &[&inner.finding], true)
                .unwrap();
        }
        parts = found.parts_in(&inner).unwrap();
    }
}

#[test]
fn what_takes_space_has_a_row_and_says_why_it_stays() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let inside = Some("only what is inside can go");
    let all = rows(&report, &home);
    let all: Vec<_> = all
        .iter()
        .map(|(path, item)| (&**path, item.group, item.cannot_move, found.opens(item)))
        .collect();
    let expected = [
        ("Spiele", Group::Unknown, None, true),
        ("Videos", Group::Unknown, inside, true),
        ("disk.img", Group::Unknown, None, false),
        ("dev/app/target", Group::Review, None, false),
        ("Documents", Group::Unknown, inside, true),
        (".npm/_cacache", Group::Safe, None, false),
        ("dev", Group::Unknown, None, true),
    ];
    assert_eq!(all, expected);
    // The sum has what the user can decide about, so not what is of an app.
    let mine = ["Spiele", "Videos", "disk.img", "Documents", "dev"];
    let mine = rows(&report, &home)
        .into_iter()
        .filter(|(path, _)| mine.contains(&&**path));
    let mine: Vec<_> = mine.map(|(_, item)| item.finding.freed).collect();
    assert_eq!(
        (report.unknown.items, report.unknown.bytes),
        (mine.len(), mine.iter().sum())
    );
    // Never offered as space to free.
    assert_eq!((report.safe.items, report.review.items), (1, 1));
    assert!(report.safe.bytes < 13 * PART && report.review.bytes < 26 * PART);
}

/// Safety rule 5: what is in two places of the list, or has two names, counts once.
#[test]
fn the_rows_add_up_to_what_was_scanned() {
    let fixture = mixed()
        .hardlink("me/Spiele/again", "me/Videos/film.mkv")
        .hardlink("me/dev/again", "me/Spiele/two/a");
    let (engine, home) = (engine(&fixture), home(&fixture));
    // What two of them share is in no row.
    for (folder, shared) in [(None, 70), (Some(&home), 70), (Some(&home.join("dev")), 20)] {
        let found = match folder {
            Some(folder) => engine.scan_folder(folder, &|_| {}),
            None => engine.scan(&|_| {}),
        };
        let found = found.unwrap();
        let report = found.report();
        let rows = report.rows(Order::Largest).into_iter();
        let rows: u64 = rows.map(|i| report.items[i].finding.freed).sum();
        // In a list of everything, what apps keep only has a row with an app that can go.
        let kept = report.items.iter().filter(|item| {
            let is_kept = item.group == Group::Kept || item.is_locked;
            folder.is_none() && is_kept && item.finding.freed >= SMALL
        });
        let kept: u64 = kept.map(|item| item.finding.freed).sum();
        let left = report.scanned_bytes - rows - kept;
        // Only what is too small for a row is left.
        let small = left.checked_sub(shared * PART).expect("counted twice");
        assert!(small < SMALL, "{folder:?}: {small}");
    }
}

#[test]
fn opening_shows_every_child_once_at_any_depth() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = |path: &str| {
        let i = report.find(&format!("~/{path}"), &home).unwrap();
        &report.items[i]
    };
    let games = found.parts(at("Spiele")).unwrap();
    let names: Vec<_> = games.iter().map(|part| (&*part.name, part.opens)).collect();
    assert_eq!(names, [("one", true), ("two", true)]);
    let one = found.parts_in(&games[0]).unwrap();
    let data = found.parts_in(&one[0]).unwrap();
    assert_eq!(
        (&*one[0].name, &*data[0].name, data[0].opens),
        ("data", "a", false)
    );
    let sum: u64 = games.iter().map(|part| part.finding.freed).sum();
    let own = common::disk(&home.join("Spiele"));
    assert_eq!(sum + own, at("Spiele").finding.freed);
    // What has a row of its own isn't in here, and its bytes neither.
    let dev = found.parts(at("dev")).unwrap();
    assert!(dev[0].finding.freed < 10 * PART);
    let app = found.parts_in(&dev[0]).unwrap();
    let names: Vec<_> = app.iter().map(|part| &*part.name).collect();
    assert_eq!(names, ["src", "Cargo.toml"]);
}

/// Safety rules 3 and 6: with every tick there is, none of these moves.
#[test]
fn what_is_locked_never_goes() {
    let fixture = mixed();
    let home = home(&fixture);
    let rule = "[[entry]]\npath = '~/Spiele/one/data'\nprotect = true\n";
    write_rules(&fixture, rule);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    for path in [
        "Documents",
        "Videos",
        ".old",
        ".old/a",
        ".ssh",
        ".config/editor",
        ".config/editor/a",
        ".local/share/player",
        ".local/share/player/a",
        ".local/state/thing/a",
        ".cache/thing",
        ".cache/thing/a",
        ".var/app/org.x.y",
        ".var/app/org.x.y/data",
        ".var/app/org.x.y/data/a",
        "Spiele",
        "Spiele/one",
        "Spiele/one/data",
        "Spiele/one/data/a",
    ] {
        let path = home.join(path);
        let plan = plan_for(&found, &path);
        assert_eq!(plan.ready().count(), 0, "{path:?}");
        assert!(moved(&engine, &plan).is_empty() && path.exists());
    }
    // The home itself, and what only holds other things.
    for path in ["", ".local", ".local/share", ".config", ".cache", ".var"] {
        let path = home.join(path);
        let found = engine.known(path.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(plan_for(&found, &path).ready().count(), 0, "{path:?}");
    }
    // Next to them, the others do.
    for path in [
        "Spiele/two",
        "Documents/report",
        "Videos/film.mkv",
        "disk.img",
    ] {
        let path = home.join(path);
        assert_eq!(moved(&engine, &plan_for(&found, &path)), [&*path]);
    }
}

/// Safety rule 3. Nothing in Downloads has to stay, but it never goes whole, also not in this way.
#[test]
fn what_holds_a_main_folder_does_not_go() {
    let fixture = files(
        Fixture::new(),
        [("me/all/here/Geladen/a", 20), ("me/all/b", 20)],
    );
    let home = home(&fixture);
    fs::create_dir_all(home.join(".config")).unwrap();
    let text = "XDG_DOWNLOAD_DIR=\"$HOME/all/here/Geladen\"\n";
    fs::write(home.join(".config/user-dirs.dirs"), text).unwrap();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    for path in ["all", "all/here", "all/here/Geladen"].map(|path| home.join(path)) {
        assert_eq!(plan_for(&found, &path).ready().count(), 0, "{path:?}");
    }
    let report = found.report();
    let all = &report.items[report.find("~/all", &home).unwrap()];
    assert_eq!(all.cannot_move, Some("only what is inside can go"));
    let path = home.join("all/b");
    assert_eq!(moved(&engine, &plan_for(&found, &path)), [&*path]);
}

/// Safety rule 6.
#[test]
fn a_private_folder_does_not_open_at_any_depth() {
    let app = "me/.var/app/org.x.y/config/";
    let path = |name: &str| format!("{app}{name}/a");
    let (private, other) = (path("chromium"), path("other"));
    let small = path("epiphany");
    let fixture = files(
        Fixture::new(),
        [(&*private, 200), (&*other, 200), (&*small, 0)],
    );
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let row = report.find("~/.var/app/org.x.y", &home).unwrap();
    let config = found.parts(&report.items[row]).unwrap();
    let parts = found.parts_in(&config[0]).unwrap();
    let opens = |name: &str| {
        parts
            .iter()
            .find(|part| part.name == name)
            .map(|part| part.opens)
    };
    // It can have a row of its own, and that doesn't open either.
    assert_ne!(opens("chromium"), Some(true));
    assert_eq!(
        (opens("other"), opens("epiphany")),
        (Some(true), Some(false))
    );
    let private = report
        .items
        .iter()
        .find(|item| item.finding.path.ends_with("chromium"));
    assert!(!found.opens(private.unwrap()));
}

/// Safety rule 11: these can be ticked by hand, but no rule makes them something purgd offers.
#[test]
fn no_rule_reaches_into_a_main_folder() {
    let fixture = mixed();
    let rule = "[[entry]]\npath = '~/Documents/report'\nverdict = 'safe'\n";
    write_rules(&fixture, rule);
    assert!(engine(&fixture).rules_error().is_some());
}

/// Safety rule 3.
#[test]
fn nothing_takes_it_but_a_tick() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let games = report.find("~/Spiele", &home).unwrap();
    let unknown: HashSet<_> = report.in_group(Group::Unknown).into_iter().collect();
    assert!(unknown.contains(&games));
    for named in [&[][..], &[games]] {
        for is_asked in [true, false] {
            let choice = report.choose(named, is_asked);
            assert!(choice.ticked.is_disjoint(&unknown));
        }
    }
    assert!(
        report
            .choose(&[], false)
            .items
            .iter()
            .all(|i| !unknown.contains(i))
    );
    // Even if a list without a question had a tick on it, or on what is inside.
    assert_eq!(found.plan(&unknown, false).unwrap().ready().count(), 0);
    let parts = found.parts(&report.items[games]).unwrap();
    let parts: Vec<_> = parts.iter().map(|part| &part.finding).collect();
    let plan = |is_asked| {
        found
            .plan_with_parts(&HashSet::new(), &parts, is_asked)
            .unwrap()
    };
    assert_eq!(
        (plan(false).ready().count(), plan(true).ready().count()),
        (0, 2)
    );
}

/// Safety rule 4.
#[test]
fn what_changed_since_the_list_stays() {
    type Change = fn(&Fixture, &Path);
    let changes: [(&str, Change); 5] = [
        ("written, with its old time", |_, home| {
            let file = home.join("Spiele/one/data/a");
            let time = fs::metadata(&file).unwrap().modified().unwrap();
            let file = File::options().write(true).open(file).unwrap();
            file.write_at(b"new", 0).unwrap();
            file.set_modified(time).unwrap();
        }),
        ("a new file deep inside", |_, home| {
            fs::write(home.join("Spiele/one/data/b"), "").unwrap()
        }),
        ("one removed", |_, home| {
            fs::remove_file(home.join("Spiele/two/a")).unwrap()
        }),
        ("moved in, and old", |_, home| {
            fs::rename(home.join("tiny"), home.join("Spiele/two/tiny")).unwrap()
        }),
        ("something that has to stay", |fixture, _| {
            let rule = "[[entry]]\npath = '~/Spiele/two'\nprotect = true\n";
            write_rules(fixture, rule);
        }),
    ];
    for (what, change) in changes {
        let fixture = mixed();
        let (engine, home) = (engine(&fixture), home(&fixture));
        let found = engine.scan(&|_| {}).unwrap();
        let path = home.join("Spiele");
        let plan = plan_for(&found, &path);
        assert_eq!(plan.ready().count(), 1);
        change(&fixture, &home);
        assert!(moved(&engine, &plan).is_empty() && path.exists(), "{what}");
    }
}

/// Safety rule 4. With a clock that was ahead, a later change has an earlier time than the last one.
#[test]
fn what_changed_later_than_purgd_looked_can_not_be_checked() {
    let real = || {
        let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
        time.as_nanos() as i64
    };
    let fixture = mixed();
    let (mut engine, home) = (engine(&fixture), home(&fixture));
    engine.clock = || {
        let time = SystemTime::UNIX_EPOCH.elapsed().unwrap() - Duration::from_secs(3600);
        time.as_nanos() as i64
    };
    let short = Some("purgd can't tell if it still changes");
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let games = &report.items[report.find("~/Spiele", &home).unwrap()];
    assert_eq!(games.cannot_move, short);
    let parts = found.parts(games).unwrap();
    assert!(parts.iter().all(|part| part.cannot_move == short));
    for path in [
        "Spiele",
        "Spiele/two",
        "Spiele/two/a",
        "disk.img",
        "Videos/film.mkv",
    ] {
        let plan = plan_for(&found, &home.join(path));
        assert_eq!(plan.ready().count(), 0, "{path}");
    }
    engine.clock = real;
    let found = engine.scan(&|_| {}).unwrap();
    assert_eq!(plan_for(&found, &home.join("Spiele")).ready().count(), 1);
}

/// What purgd itself moved out of a folder is no change of it.
#[test]
fn a_folder_goes_after_what_was_ticked_in_it() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let [dev, target] = ["~/dev", "~/dev/app/target"].map(|text| report.find(text, &home).unwrap());
    // Alone, the build output that isn't ticked would move along.
    assert_eq!(found.plan(&[dev].into(), true).unwrap().ready().count(), 0);
    let both = [dev, target].into();
    let plan = found.plan(&both, true).unwrap();
    let expected = [home.join("dev/app/target"), home.join("dev")];
    assert_eq!(moved(&engine, &plan), expected);
}

/// What goes whole takes its parts along, so nothing moves or counts twice.
#[test]
fn a_part_of_what_goes_is_not_in_the_plan_again() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let games = report.find("~/Spiele", &home).unwrap();
    let parts = found.parts(&report.items[games]).unwrap();
    let inner = found.parts_in(part(&parts, "one")).unwrap();
    let all = [&inner[0], &parts[0], &parts[1]].map(|part| &part.finding);
    let paths = |plan: &Plan| {
        plan.items
            .iter()
            .map(|item| item.path.clone())
            .collect::<Vec<_>>()
    };
    let none = HashSet::new();
    let plan = found.plan_with_parts(&none, &all, true).unwrap();
    assert_eq!(
        paths(&plan),
        [home.join("Spiele/one"), home.join("Spiele/two")]
    );
    let whole = [games].into();
    let plan = found.plan_with_parts(&whole, &all, true).unwrap();
    assert_eq!(paths(&plan), [home.join("Spiele")]);
}

/// Safety rule 5.
#[test]
fn links_and_drives_inside_are_not_followed() {
    let fixture = mixed()
        .symlink_outside("me/Spiele/link")
        .dir("me/Spiele/two/drive");
    let home = home(&fixture);
    let drive = home.join("Spiele/two/drive");
    let line = format!("40 1 0:99 / {} rw - ext4 /dev/none rw", drive.display());
    let mounts = parse_mounts(line.as_bytes()).unwrap();
    let mut engine = Engine::new(Home::new(home.clone()), mounts).unwrap();
    engine.root = fixture.root();
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let games = &report.items[report.find("~/Spiele", &home).unwrap()];
    assert_eq!(games.cannot_move, Some("another drive is inside"));
    let parts = found.parts(games).unwrap();
    let names: Vec<_> = parts
        .iter()
        .map(|part| (&*part.name, part.cannot_move))
        .collect();
    assert_eq!(
        names,
        [("one", None), ("two", Some("another drive is inside"))]
    );
}

#[test]
fn the_card_names_what_is_hidden() {
    let fixture = files(
        Fixture::new(),
        [
            ("me/dev/app/.git/a", 5),
            ("me/dev/lib/.git/a", 5),
            ("me/dev/app/.tools/.deep/a", 7),
            ("me/dev/app/x/.idea/a", 2),
            ("me/dev/.env", 1),
            ("me/dev/a", 20),
        ],
    );
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let (report, dev) = (found.report(), home.join("dev"));
    let mut items = report.items.iter();
    let dev = items.find(|item| item.finding.path == dev).unwrap();
    let hidden = found.explain(dev, &|_| {}).unwrap().hidden_inside;
    assert_eq!(hidden.names, [".git", ".tools", ".idea"]);
    assert_eq!((hidden.more, hidden.has_git), (1, true));
    // With .git in it, it can still go whole.
    let path = home.join("dev/app");
    assert_eq!(moved(&engine, &plan_for(&found, &path)), [&*path]);
}

/// Nothing depends on where the home is or what folders are called.
#[test]
fn other_names_and_moved_folders_are_the_same() {
    let fixture = files(
        Fixture::new(),
        [
            ("srv/people/ana/Vidéos perso/a", 20),
            ("srv/people/ana/Mes projets/a", 20),
            ("srv/people/ana/état/app/a", 20),
            ("srv/people/ana/réglages/app/a", 20),
            ("srv/people/ana/Videos/a", 20),
            ("srv/people/ana/Music/a", 21),
        ],
    );
    let path = fixture.root().join("srv/people/ana");
    let text = "XDG_VIDEOS_DIR=\"$HOME/Vidéos perso\"\nXDG_DOCUMENTS_DIR=\"$HOME/\"\n";
    fs::write(path.join("réglages/user-dirs.dirs"), text).unwrap();
    let moved_to = |name: &str| match name {
        "XDG_CONFIG_HOME" => Some(path.join("réglages").into()),
        "XDG_STATE_HOME" => Some(path.join("état").into()),
        // Right in the home it says nothing about what is there.
        "XDG_DATA_HOME" => Some(path.clone().into()),
        _ => None,
    };
    let mut engine = Engine::new(Home::with_variables(path.clone(), moved_to), Vec::new()).unwrap();
    engine.root = fixture.root();
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let mut all: Vec<_> = rows(&report, &path)
        .into_iter()
        .map(|(path, item)| (path, item.cannot_move))
        .collect();
    all.sort_unstable();
    let expected = [
        ("Mes projets", None),
        ("Music", Some("only what is inside can go")),
        ("Videos", None),
        ("Vidéos perso", Some("only what is inside can go")),
    ];
    assert_eq!(all, expected.map(|(path, lock)| (path.to_owned(), lock)));
}

#[test]
fn a_main_folder_that_is_the_home_is_none() {
    let fixture = files(
        Fixture::new(),
        [("me/a", 20), ("me/dev/a", 20), ("me/.x/a", 20)],
    );
    let home = home(&fixture);
    fs::create_dir_all(home.join(".config")).unwrap();
    for value in ["$HOME", "$HOME/", home.to_str().unwrap(), "/"] {
        let text = format!("XDG_DOWNLOAD_DIR=\"{value}\"\nXDG_DOCUMENTS_DIR=\"{value}\"\n");
        fs::write(home.join(".config/user-dirs.dirs"), text).unwrap();
        let engine = engine(&fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let rows: HashSet<_> = report.rows(Order::Largest).into_iter().collect();
        assert_eq!(rows.len(), 2, "{value}");
        assert_eq!(found.plan(&rows, false).unwrap().ready().count(), 0);
        assert_eq!(plan_for(&found, &home.join(".x")).ready().count(), 0);
    }
}

#[test]
fn in_one_folder_it_starts_there() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let names = |folder: &str| {
        let found = engine.scan_folder(&home.join(folder), &|_| {}).unwrap();
        let report = found.report();
        let rows = rows(&report, &home);
        let rows = rows
            .into_iter()
            .map(|(path, item)| (path, item.cannot_move));
        rows.collect::<Vec<_>>()
    };
    let row = |path: &str| (path.to_owned(), None);
    assert_eq!(names("Spiele"), [row("Spiele/one"), row("Spiele/two")]);
    assert_eq!(names("Documents"), [row("Documents/report")]);
    // The file is far smaller than what is large on a whole disk.
    assert_eq!(names("Videos"), [row("Videos/film.mkv")]);
    let locked = Some("it belongs to an app");
    assert_eq!(names(".old"), [(".old/a".to_owned(), locked)]);
    assert!(names(".ssh").iter().all(|(path, _)| path == ".ssh"));
}

/// In a list of only Downloads its files are rows, without the one that is a duplicate.
#[test]
fn a_list_of_downloads_is_like_downloads_opened() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("me/Downloads/film", 9 * PART, now)
        .file("me/Downloads/talk", 8 * PART, now)
        .file("me/Downloads/photos/a", 7 * PART, now)
        .file("me/Documents/film", 9 * PART, now);
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine
        .scan_folder(&home.join("Downloads"), &|_| {})
        .unwrap();
    let report = found.report();
    let rows = report.rows(Order::Largest);
    let names = rows
        .iter()
        .map(|i| (&*report.items[*i].id, report.items[*i].group));
    let names: Vec<_> = names
        .map(|(id, group)| (id.rsplit('/').next().unwrap(), group))
        .collect();
    let expected = [("talk", Group::Unknown), ("photos", Group::Unknown)];
    assert_eq!(names, expected);
    assert_eq!(report.duplicates.items, 1);
    let sum: u64 = rows.iter().map(|i| report.items[*i].finding.freed).sum();
    let left = report.scanned_bytes - sum - report.duplicates.bytes;
    assert!(left < SMALL, "{left}");
}

#[test]
fn a_saved_scan_has_the_same_rows() {
    let fixture = mixed();
    let (engine, home) = (engine(&fixture), home(&fixture));
    let show = |found: &Found| {
        let report = found.report();
        let rows = rows(&report, &home).into_iter();
        let rows = rows.filter(|(_, item)| item.group != Group::Kept);
        let rows =
            rows.map(|(path, item)| (path, item.group, item.cannot_move, item.finding.freed));
        rows.collect::<Vec<_>>()
    };
    let found = engine.scan(&|_| {}).unwrap();
    found.save(&found.report()).unwrap();
    let saved = engine.saved(None).unwrap().unwrap();
    assert_eq!(show(&saved), show(&found));
    let inside = Some(home.join("Spiele"));
    let saved = engine.saved(inside.as_deref()).unwrap().unwrap();
    let names: Vec<_> = show(&saved).into_iter().map(|(path, ..)| path).collect();
    assert_eq!(names, ["Spiele/one", "Spiele/two"]);
    // The scan of one folder only saved what is in it.
    for folder in ["Spiele", "Videos"] {
        let folder = home.join(folder);
        let found = engine.scan_folder(&folder, &|_| {}).unwrap();
        found.save(&found.report()).unwrap();
        let saved = engine.saved(Some(&folder)).unwrap().unwrap();
        assert_eq!(show(&saved), show(&found));
        assert!(!show(&found).is_empty());
    }
}

#[test]
fn the_order_follows_what_was_asked() {
    let fixture = Fixture::new()
        .file("me/new/a", 9 * PART, days_ago(1))
        .file("me/old/a", 5 * PART, days_ago(900))
        // The same words in the list as for the next one, so the larger one is first.
        .file("me/.npm/_cacache/a", 3 * PART, days_ago(33))
        .file("me/dev/Cargo.toml", 0, days_ago(300))
        .file("me/dev/target/a", 4 * PART, days_ago(29));
    for folder in ["new", "old", ".npm/_cacache", "dev/target"] {
        let path = home(&fixture).join(folder);
        let time = fs::metadata(path.join("a")).unwrap().modified().unwrap();
        File::open(path).unwrap().set_modified(time).unwrap();
    }
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let names = |order| {
        let rows = report.rows(order).into_iter();
        let rows = rows.map(|i| report.items[i].finding.path.file_name().unwrap());
        rows.map(|name| name.to_str().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(names(Order::Largest), ["new", "old", "target", "_cacache"]);
    assert_eq!(names(Order::Safest), ["_cacache", "target", "new", "old"]);
    assert_eq!(names(Order::Oldest), ["old", "target", "_cacache", "new"]);
}

#[test]
fn a_home_with_nothing_in_it_has_no_rows() {
    let fixture = Fixture::new().dir("me");
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    assert!(report.rows(Order::Largest).is_empty());
}

#[test]
fn any_name_is_only_a_name() {
    let fixture = Fixture::new().dir("me");
    let home = home(&fixture);
    let name = OsStr::from_bytes(b"\x1b[2J\n\xff $(x)");
    for path in [home.join(name), home.join("dev").join(name)] {
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("a"), vec![1; 6 * PART as usize]).unwrap();
    }
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    assert!(serde_json::to_string(&found.report()).is_ok());
    for path in [home.join(name), home.join("dev").join(name)] {
        assert_eq!(moved(&engine, &plan_for(&found, &path)), [&*path]);
    }
}

/// Such as the home of a service, or of a test. What is around it is a known item, but it has files
/// of the user in it.
#[test]
fn a_home_inside_a_known_place_has_its_rows() {
    let fixture = Fixture::new_in(Path::new("/var/tmp")).unwrap();
    let fixture = files(fixture, [("me/Spiele/a", 40), ("me/.npm/_cacache/a", 12)]);
    let home = home(&fixture);
    // The walk starts at the top of the disk, so it comes through what is around the home.
    let mounts = parse_mounts(b"1 0 8:1 / / rw - ext4 /dev/disk rw\n").unwrap();
    let mut engine = Engine::new(Home::new(home.clone()), mounts).unwrap();
    engine.root = fixture.root();
    let found = engine.scan_folder(&home, &|_| {}).unwrap();
    let report = found.report();
    let rows = rows(&report, &home).into_iter();
    let names: Vec<_> = rows.map(|(path, item)| (path, item.group)).collect();
    let expected = [
        ("Spiele".to_owned(), Group::Unknown),
        (".npm/_cacache".to_owned(), Group::Safe),
    ];
    assert_eq!(names, expected);
}

/// Equal names end in as much of the folder as tells them apart, and the rest of a scan keeps its
/// names.
#[test]
fn a_project_is_in_the_name_of_what_was_built() {
    let now = SystemTime::now();
    let mut fixture = Fixture::new().file("me/.cache/pip/a", 1_000_000, now);
    for project in ["dev/harbor", "old/harbor", "dev/tides"] {
        fixture = fixture
            .file(&format!("me/{project}/Cargo.toml"), 10, now)
            .file(&format!("me/{project}/target/a"), 1_000_000, now);
    }
    let engine = common::engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let known = report.items.iter().filter(|item| item.group.can_go());
    let mut known: Vec<_> = known
        .map(|item| {
            (
                &*item.finding.entry.name,
                item.finding.entry.kind.as_deref(),
            )
        })
        .collect();
    known.sort();
    let built = Some("Rust build output");
    assert_eq!(
        known,
        [
            ("Rust build output (dev/harbor)", built),
            ("Rust build output (old/harbor)", built),
            ("Rust build output (tides)", built),
            ("pip cache", Some("Package caches")),
        ]
    );
}

#[test]
fn what_was_built_has_the_name_of_its_repository() {
    let mut fixture = Fixture::new().dir("me/.git").dir("me/dev/harbor/.git");
    // Of a worktree and a submodule it is a file.
    fixture = fixture.file("me/dev/ports/.git", 10, SystemTime::now());
    for part in [
        "harbor/src-tauri",
        "ports/app",
        "ports/service",
        "alone/inner",
    ] {
        fixture = fixture
            .file(&format!("me/dev/{part}/Cargo.toml"), 10, SystemTime::now())
            .file(
                &format!("me/dev/{part}/target/a"),
                2 * PART,
                SystemTime::now(),
            );
    }
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let builds = report
        .items
        .iter()
        .filter(|item| item.finding.source == Source::Build);
    let mut names: Vec<_> = builds.map(|item| item.finding.name_in_group()).collect();
    names.sort_unstable();
    // The home is a repository too, but no project.
    assert_eq!(names, ["harbor", "inner", "ports/app", "ports/service"]);
    let at = report.find("harbor", &home).unwrap();
    assert_eq!(report.short(at, &home), "harbor");
    assert!(report.items[at].finding.path.ends_with("src-tauri/target"));
    let app = report.find("app", &home).unwrap();
    assert_eq!(report.short(app, &home), "app");
    // The same if only this one is looked at.
    let one = engine
        .known("~/dev/harbor/src-tauri/target")
        .unwrap()
        .unwrap();
    let names: Vec<_> = one
        .report()
        .items
        .iter()
        .map(|item| &*item.finding.entry.name)
        .collect();
    assert_eq!(names, ["Rust build output (harbor)"]);
}
