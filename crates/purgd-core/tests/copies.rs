mod common;

use std::collections::HashSet;
use std::fs::{self, File, FileTimes, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use common::{DAY, engine, home, now, write_rules};
use purgd_core::clean::{Plan, Step};
use purgd_core::engine::{Engine, Found, Group, Reason, Row};
use purgd_core::platform::Home;
use purgd_core::store::Status;
use purgd_fixtures::{Fixture, Running};

const SIZE: usize = 1_200_000;
/// Of a file that takes one block.
const SMALL_COPIES: usize = 250;
const DEB: &[u8] = b"!<arch>\ndebian-binary   ";

fn text(start: &[u8]) -> Vec<u8> {
    let mut text = start.to_vec();
    text.resize(SIZE, 7);
    text
}

fn write(fixture: &Fixture, path: &str, text: &[u8]) -> PathBuf {
    let path = home(fixture).join(path);
    common::write(&path, text);
    path
}

/// Each with the file that stays, both from the home on.
fn copies(engine: &Engine) -> Vec<(String, String)> {
    copies_in(&engine.scan(&|_| {}).unwrap(), &engine.home.path)
}

fn copies_in(found: &Found, home: &Path) -> Vec<(String, String)> {
    let inside = |path: &Path| path.strip_prefix(home).unwrap().display().to_string();
    let report = found.report();
    let copies = report.items.iter().filter_map(|item| {
        let other = item.finding.may_be_duplicate_of.as_ref()?;
        assert_eq!(
            (item.group, &*item.finding.entry.name),
            (Group::Review, "Possible duplicate")
        );
        Some((inside(&item.finding.path), inside(other)))
    });
    let mut copies: Vec<_> = copies.collect();
    copies.sort();
    copies
}

fn pair(copy: &str, other: &str) -> (String, String) {
    (copy.to_owned(), other.to_owned())
}

#[test]
fn the_one_in_the_best_place_stays() {
    let fixture = Fixture::new();
    for (name, other) in [
        ("a.pdf", "Documents/work/letter.pdf"),
        ("b.jpg", "Pictures/2026/b.jpg"),
        ("c.mkv", "Videos/c.mkv"),
        ("d.mp3", "Music/d.mp3"),
        ("e.bin", "elsewhere/e.bin"),
        ("f.bin", "Downloads/folder/f.bin"),
        ("../Music/g", "Documents/g"),
    ] {
        write(
            &fixture,
            &format!("Downloads/{name}"),
            &text(name.as_bytes()),
        );
        write(&fixture, other, &text(name.as_bytes()));
    }
    let engine = engine(&fixture);
    let expected = [
        pair("Downloads/a.pdf", "Documents/work/letter.pdf"),
        pair("Downloads/b.jpg", "Pictures/2026/b.jpg"),
        pair("Downloads/c.mkv", "Videos/c.mkv"),
        pair("Downloads/d.mp3", "Music/d.mp3"),
        pair("Downloads/folder/f.bin", "Downloads/f.bin"),
        pair("Music/g", "Documents/g"),
    ];
    assert_eq!(copies(&engine), expected);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let item = &report.items[report.find("a.pdf", &engine.home.path).unwrap()];
    let details = found.explain(item, &|_| {}).unwrap();
    let other = home(&fixture).join("Documents/work/letter.pdf");
    assert_eq!(
        details.exact_duplicate_of,
        Some(other.display().to_string())
    );
}

#[test]
fn the_folders_are_where_the_user_says() {
    let fixture = Fixture::new();
    write(&fixture, "Geladen/a", &text(b"a"));
    write(&fixture, "Downloads/a", &text(b"a"));
    write(&fixture, "Documents/a", &text(b"a"));
    let places = write(&fixture, ".config/user-dirs.dirs", b"");
    let set = |documents: &str| {
        let lines = [("DOWNLOAD", "Geladen"), ("DOCUMENTS", documents)];
        let lines = lines.map(|(name, folder)| format!("XDG_{name}_DIR=\"$HOME/{folder}\"\n"));
        fs::write(&places, lines.concat()).unwrap();
        copies(&engine(&fixture))
    };
    assert_eq!(set("Papiere"), []);
    write(&fixture, "Papiere/a", &text(b"a"));
    assert_eq!(set("Papiere"), [pair("Geladen/a", "Papiere/a")]);
    write(&fixture, ".in/a", &text(b"a"));
    for folder in ["", ".in"] {
        assert_eq!(set(folder), [], "{folder}");
    }
    write(&fixture, "Geladen/in/a", &text(b"a"));
    assert_eq!(set("Geladen/in"), [pair("Geladen/a", "Geladen/in/a")]);
    // Around it.
    fs::remove_dir_all(home(&fixture).join("Papiere")).unwrap();
    fs::rename(
        home(&fixture).join("Geladen"),
        home(&fixture).join("Papiere"),
    )
    .unwrap();
    write(&fixture, "Papiere/Geladen/b", &text(b"b"));
    write(&fixture, "Papiere/b", &text(b"b"));
    let lines = "XDG_DOWNLOAD_DIR=\"$HOME/Papiere/Geladen\"\nXDG_DOCUMENTS_DIR=\"$HOME/Papiere\"\n";
    fs::write(&places, lines).unwrap();
    let expected = [
        pair("Papiere/Geladen/b", "Papiere/b"),
        pair("Papiere/in/a", "Papiere/a"),
    ];
    assert_eq!(copies(&engine(&fixture)), expected);
}

/// What can't be read and is opened all the same would be in `not_compared`.
#[test]
fn what_must_not_be_opened_is_not_opened() {
    let rule = |path: &str| format!("[[entry]]\npath = '~/{path}'\nprotect = true\n");
    for (other, also, rules, is_opened) in [
        ("Documents/a", "Documents/x", String::new(), true),
        ("Documents/.a", "Documents/x", String::new(), false),
        (
            "Documents/.git-stuff/a",
            "Documents/x",
            String::new(),
            false,
        ),
        ("Documents/.x/y/a", "Documents/x", String::new(), false),
        (
            "Documents/app/src/a",
            "Documents/app/Cargo.toml",
            String::new(),
            false,
        ),
        (
            "Documents/repo/a",
            "Documents/repo/.git/HEAD",
            String::new(),
            false,
        ),
        (
            "Documents/cloud/a",
            "Documents/cloud/.stfolder/x",
            String::new(),
            false,
        ),
        ("Documents/OneDrive/a", "Documents/x", String::new(), false),
        ("Documents/a", "Documents/x", rule("Documents/a"), false),
        ("Documents/a", "Documents/x", rule("Documents"), false),
        (
            "Documents/game/data/a",
            "Documents/game/Game.EXE",
            String::new(),
            false,
        ),
        // Only in a folder below.
        ("Documents/a", "Documents/x.dll", String::new(), true),
        ("Music/a", "Documents/x", String::new(), true),
        ("Games/a", "Documents/x", String::new(), false),
        (".ssh/a", "Documents/x", String::new(), false),
    ] {
        let fixture = Fixture::new();
        write(&fixture, "Downloads/a", &text(b"a"));
        write(&fixture, also, b"");
        let path = write(&fixture, other, &text(b"a"));
        write_rules(&fixture, &rules);
        let engine = engine(&fixture);
        let expected = [pair("Downloads/a", other)];
        let expected = if is_opened { &expected[..] } else { &[] };
        assert_eq!(copies(&engine), expected, "{other} {also} {rules}");
        fs::set_permissions(path, Permissions::from_mode(0o000)).unwrap();
        let found = engine.scan(&|_| {}).unwrap();
        let not_compared = found.report().not_compared;
        assert_eq!(
            not_compared,
            usize::from(is_opened),
            "{other} {also} {rules}"
        );
        assert_eq!(copies_in(&found, &engine.home.path), []);
    }
}

/// A variable can put a browser profile in a normal folder.
#[test]
fn private_folders_are_never_opened() {
    let fixture = Fixture::new();
    write(&fixture, "Downloads/a", &text(b"a"));
    let other = write(&fixture, "Documents/conf/google-chrome/a", &text(b"a"));
    let mut engine = engine(&fixture);
    assert_eq!(copies(&engine).len(), 1);
    let folder = home(&fixture).join("Documents/conf");
    let home = Home::with_variables(home(&fixture), |name| {
        (name == "XDG_CONFIG_HOME").then(|| folder.clone().into())
    });
    engine = Engine::new(home, Vec::new()).unwrap();
    engine.root = fixture.root();
    fs::set_permissions(other, Permissions::from_mode(0o000)).unwrap();
    let found = engine.scan(&|_| {}).unwrap();
    assert_eq!(found.report().not_compared, 0);
    assert_eq!(copies_in(&found, &engine.home.path), []);
}

#[test]
fn links_programs_and_what_is_open_stay() {
    let fixture = Fixture::new().dir("me/Documents").dir("me/Downloads");
    let documents = home(&fixture).join("Documents");
    let downloads = home(&fixture).join("Downloads");
    // One file with two names.
    let one = write(&fixture, "Documents/one", &text(b"1"));
    fs::hard_link(&one, downloads.join("one")).unwrap();
    // Links, both ways, and a folder.
    symlink(
        write(&fixture, "Downloads/two", &text(b"2")),
        documents.join("two"),
    )
    .unwrap();
    symlink(
        write(&fixture, "Documents/three", &text(b"3")),
        downloads.join("three"),
    )
    .unwrap();
    write(&fixture, "Downloads/four", &text(b"4"));
    write(&fixture, "elsewhere/four", &text(b"4"));
    symlink("../elsewhere", documents.join("link")).unwrap();
    // Not complete, empty, and of another size.
    write(&fixture, "Downloads/five", &text(b"5"));
    write(&fixture, "Documents/five", &text(b"5"));
    write(&fixture, "Documents/five.part", b"");
    write(&fixture, "Downloads/empty", b"");
    write(&fixture, "Documents/empty", b"");
    write(&fixture, "Downloads/six", &vec![6; SIZE]);
    write(&fixture, "Documents/six", &vec![6; SIZE + 1]);
    // A program and a script, also without the right to run.
    for (name, start) in [("app", &b"\x7fELF"[..]), ("script", b"#!/bin/sh")] {
        write(&fixture, &format!("Downloads/{name}"), &text(start));
        write(&fixture, &format!("Documents/{name}"), &text(start));
    }
    write(&fixture, "Downloads/menu", &text(b"menu"));
    write(&fixture, "Documents/menu", &text(b"menu"));
    let entry = ".local/share/applications/menu.desktop";
    write(&fixture, entry, b"Exec=java -jar ~/Downloads/menu");
    // Either of the two is open.
    let open = [
        "Downloads/seven",
        "Documents/seven",
        "Downloads/eight",
        "Documents/eight",
    ];
    let open = open.map(|path| {
        write(
            &fixture,
            path,
            &text(path.split('/').nth(1).unwrap().as_bytes()),
        )
    });
    let programs = [&open[0], &open[3]].map(|path| Running::holding(path));
    let found = copies(&engine(&fixture));
    drop(programs);
    assert_eq!(found, []);
    assert_eq!(copies(&engine(&fixture)).len(), 2);
}

#[test]
fn it_is_only_called_the_same_after_every_byte() {
    // In each of the parts that a scan reads.
    for at in [0, SIZE / 2, SIZE - 1] {
        let fixture = Fixture::new();
        let mut other = text(b"a");
        write(&fixture, "Downloads/a", &other);
        other[at] = 1;
        write(&fixture, "Documents/a", &other);
        assert_eq!(copies(&engine(&fixture)), [], "{at}");
    }
    // And between them.
    let fixture = Fixture::new();
    let mut other = text(b"a");
    let copy = write(&fixture, "Downloads/a", &other);
    other[SIZE / 4] = 1;
    let other = write(&fixture, "Documents/a", &other);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    assert_eq!(copies_in(&found, &engine.home.path).len(), 1);
    let report = found.report();
    let at = report.find("Downloads/a", &engine.home.path);
    let at = at
        .or_else(|_| report.find("possible-duplicate", &engine.home.path))
        .unwrap();
    let error = found.explain(&report.items[at], &|_| {}).err().unwrap();
    assert!(error.error.starts_with("It isn't the same as "), "{error}");
    let items = HashSet::from([at]);
    let actions = engine
        .clean(&found.plan(&items, true), &mut |_| {})
        .unwrap();
    assert!(matches!(&actions[0].result, Status::Failed(why) if *why == error));
    assert!(copy.exists() && other.exists());
}

/// Each change comes after the plan.
#[test]
fn the_other_one_is_checked_again_right_before_the_move() {
    type Change = fn(&Path);
    let changes: [(&str, Change, &str); 8] = [
        ("nothing", |_| {}, ""),
        (
            "removed",
            |other| fs::remove_file(other).unwrap(),
            "The other one is gone",
        ),
        (
            "one byte",
            |other| {
                let mut text = fs::read(other).unwrap();
                text[SIZE / 4] += 1;
                fs::write(other, text).unwrap();
            },
            "It isn't the same as",
        ),
        (
            "longer",
            |other| fs::write(other, vec![7; SIZE + 1]).unwrap(),
            "It isn't the same as",
        ),
        (
            "a link to the download",
            |other| {
                fs::remove_file(other).unwrap();
                symlink("../Downloads/a", other).unwrap();
            },
            "It",
        ),
        (
            "a second name of the download",
            |other| {
                fs::remove_file(other).unwrap();
                fs::hard_link(other.with_file_name("../Downloads/a"), other).unwrap();
            },
            "It isn't the same as",
        ),
        (
            "a link in the path",
            |other| {
                let folder = other.parent().unwrap();
                fs::rename(folder, folder.with_file_name("moved")).unwrap();
                symlink("moved", folder).unwrap();
            },
            "It can't be compared with",
        ),
        (
            "a pipe",
            |other| {
                fs::remove_file(other).unwrap();
                assert!(
                    Command::new("mkfifo")
                        .arg(other)
                        .status()
                        .unwrap()
                        .success()
                );
            },
            "It",
        ),
    ];
    for (name, change, expected) in changes {
        let fixture = Fixture::new();
        let copy = write(&fixture, "Downloads/a", &text(b"a"));
        let other = write(&fixture, "Documents/a", &text(b"a"));
        let engine = engine(&fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let items = report.items.iter();
        let at = items
            .clone()
            .position(|item| item.finding.path == copy)
            .unwrap();
        let items = HashSet::from([at]);
        let plan = found.plan(&items, false);
        assert_eq!(plan.items[0].step, Step::Refused(Reason::NeedsLook));
        let plan = found.plan(&items, true);
        assert_eq!(plan.items[0].step, Step::Ready);
        change(&other);
        let actions = engine.clean(&plan, &mut |_| {}).unwrap();
        let error = match &actions[0].result {
            Status::Failed(why) => why.to_string(),
            _ => String::new(),
        };
        assert!(error.starts_with(expected), "{name}: {error}");
        assert_eq!(
            (error.is_empty(), copy.exists()),
            (name == "nothing", name != "nothing"),
            "{name}"
        );
        if name == "nothing" {
            assert_eq!(fs::read(&other).unwrap(), text(b"a"));
            let trash = engine.trash().unwrap();
            assert_eq!(trash[0].name.as_deref(), Some("Exact duplicate"));
            engine.restore(&[&trash[0]], &mut |_| {}).unwrap();
            assert_eq!(fs::read(&copy).unwrap(), text(b"a"));
        }
    }
}

#[test]
fn an_open_one_a_new_rule_or_a_stop_leaves_both() {
    let fixture = Fixture::new();
    let copy = write(&fixture, "Downloads/a", &text(b"a"));
    let other = write(&fixture, "Documents/a", &text(b"a"));
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = report
        .items
        .iter()
        .position(|item| item.finding.path == copy)
        .unwrap();
    let items = HashSet::from([at]);
    let plan = found.plan(&items, true);
    let clean = || engine.clean(&plan, &mut |_| {}).unwrap();

    let program = Running::holding(&other);
    let actions = clean();
    drop(program);
    assert!(matches!(&actions[0].result, Status::Failed(why) if why.error.contains("sleep")));

    let rules = "[[entry]]\npath = '~/Documents/a'\nprotect = true\n";
    let rules = write(&fixture, ".config/purgd/rules.toml", rules.as_bytes());
    assert!(matches!(&clean()[0].result, Status::Failed(_)));
    fs::remove_file(rules).unwrap();

    engine.stop.store(true, Ordering::Relaxed);
    assert!(clean().is_empty());
    let result = found.compare(&report.items[at], &|_| {});
    assert_eq!(result.unwrap_err().error, "Stopped. Nothing was changed.");
    assert!(copy.exists() && other.exists());
    engine.stop.store(false, Ordering::Relaxed);
    assert_eq!(clean()[0].result, Status::Done);
}

#[test]
fn reading_does_not_change_when_it_was_read() {
    let fixture = Fixture::new();
    write(&fixture, "Downloads/a", &text(b"a"));
    let other = write(&fixture, "Documents/a", &text(b"a"));
    let file = File::options().write(true).open(&other).unwrap();
    file.set_times(FileTimes::new().set_accessed(SystemTime::UNIX_EPOCH))
        .unwrap();
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let copy = report
        .items
        .iter()
        .find(|item| item.finding.may_be_duplicate_of.is_some());
    found.compare(copy.unwrap(), &|_| {}).unwrap();
    assert_eq!(fs::metadata(&other).unwrap().atime(), 0);
}

/// The one outside of Downloads differs in its first byte, or not.
#[test]
fn each_byte_counts_once_and_an_old_installer_is_listed_once() {
    let sums = |start: &[u8]| {
        let fixture = Fixture::new();
        write(&fixture, "Downloads/a.deb", &text(DEB));
        write(&fixture, "Downloads/letter", b"x");
        write(&fixture, "Documents/a.deb", &text(start));
        let mut engine = engine(&fixture);
        engine.now = || now() + 40 * DAY;
        // The first one also makes purgd's own database, in this home.
        engine.scan(&|_| {}).unwrap().report();
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let items = report
            .items
            .iter()
            .filter(|item| item.finding.path.ends_with("Downloads/a.deb"));
        let names: Vec<_> = items.map(|item| item.finding.entry.name.clone()).collect();
        let (review, copies) = (report.review.bytes, report.duplicates.bytes);
        let sums = [report.scanned_bytes, review + copies, report.kept_bytes];
        (names, sums, [report.review.items, report.duplicates.items])
    };
    let (installer, copy) = (sums(b"?"), sums(DEB));
    assert_eq!(installer.0, ["a.deb"]);
    assert_eq!(copy.0, ["Possible duplicate"]);
    assert_eq!(installer.1, copy.1);
    assert_eq!((installer.2, copy.2), ([1, 0], [0, 1]));
}

/// Sets when it was changed, so that a test doesn't depend on how fast it is.
fn written(fixture: &Fixture, path: &str, text: &[u8], second: u64) -> PathBuf {
    let path = write(fixture, path, text);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + second);
    let file = File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    path
}

#[test]
fn in_one_folder_a_number_and_then_the_age_decide() {
    // The oldest first, and then the one that stays.
    for (names, kept) in [
        (vec!["a (1).deb", "a(2).deb", "a.deb"], "a.deb"),
        (vec!["a (10).deb", "a (2).deb"], "a (2).deb"),
        (vec!["a (1).tar.gz", "b.tar.gz"], "b.tar.gz"),
        (vec!["b", "a"], "b"),
        // No numbers of a browser.
        (vec!["film (2010).mkv", "film.mkv"], "film (2010).mkv"),
        (vec!["a (copy).deb", "a.deb"], "a (copy).deb"),
        (vec!["a (1)b.deb", "a.deb"], "a (1)b.deb"),
    ] {
        let fixture = Fixture::new();
        for (name, second) in names.iter().zip(0..) {
            written(&fixture, &format!("Downloads/{name}"), &text(b"a"), second);
        }
        let inside = |name: &str| format!("Downloads/{name}");
        let copies_of = names.iter().filter(|name| **name != kept);
        let mut expected: Vec<_> = copies_of.map(|name| (inside(name), inside(kept))).collect();
        expected.sort();
        assert_eq!(copies(&engine(&fixture)), expected);
    }
}

/// As from a USB stick, which knows no rights.
#[test]
fn a_photo_that_may_be_run_is_no_program() {
    let fixture = Fixture::new();
    for folder in ["Pictures", "Downloads"] {
        let photo = write(&fixture, &format!("{folder}/a.jpg"), &text(b"\xff\xd8\xff"));
        fs::set_permissions(photo, Permissions::from_mode(0o755)).unwrap();
    }
    let expected = [pair("Downloads/a.jpg", "Pictures/a.jpg")];
    assert_eq!(copies(&engine(&fixture)), expected);
}

#[test]
fn small_files_are_read_whole() {
    let fixture = Fixture::new();
    // Up to three parts, and one byte more.
    for length in [1, 4096, 5000, 3 * 4096, 3 * 4096 + 1] {
        let mut text = vec![7; length];
        // So many that they take more than 1 MB together.
        for i in 0..SMALL_COPIES {
            write(&fixture, &format!("Desktop/{length}-{i}"), &text);
        }
        write(&fixture, &format!("Documents/{length}"), &text);
        // Of the last one, right between two parts.
        text[if length > 3 * 4096 {
            2 * 4096
        } else {
            length * 2 / 5
        }] = 8;
        write(&fixture, &format!("Music/{length}"), &text);
    }
    let found = copies(&engine(&fixture));
    let on_desktop = found.iter().filter(|(copy, _)| copy.starts_with("Desktop"));
    assert_eq!(on_desktop.count(), 5 * SMALL_COPIES);
    // Only of the largest a part was left out.
    let others: Vec<_> = found
        .iter()
        .filter(|(copy, _)| copy.starts_with("Music"))
        .collect();
    assert_eq!(others, [&pair("Music/12289", "Documents/12289")]);
}

/// What counts is what is free once all but one of a file are gone.
#[test]
fn what_frees_less_than_1_mb_is_left_out() {
    let fixture = Fixture::new();
    for (copies, name) in [(1, "one"), (4, "many")] {
        write(
            &fixture,
            &format!("Documents/{name}"),
            &text(name.as_bytes())[..300_000],
        );
        for i in 0..copies {
            let path = format!("Downloads/{i}/{name}");
            write(&fixture, &path, &text(name.as_bytes())[..300_000]);
        }
    }
    let engine = engine(&fixture);
    let expected = [0, 1, 2, 3].map(|i| pair(&format!("Downloads/{i}/many"), "Documents/many"));
    assert_eq!(copies(&engine), expected);
    assert_eq!(engine.scan(&|_| {}).unwrap().report().duplicates.items, 4);
}

#[test]
fn whole_folders_that_are_there_twice_are_left_out() {
    let fixture = Fixture::new();
    for name in ["a", "in/b", "in/deep/c"] {
        for folder in ["Pictures/2020", "Documents/Backup/2020", "Desktop"] {
            write(
                &fixture,
                &format!("{folder}/{name}"),
                &text(name.as_bytes()),
            );
        }
    }
    let engine = engine(&fixture);
    // Of what is right on the Desktop every one counts.
    let expected = [
        pair("Desktop/a", "Documents/Backup/2020/a"),
        pair("Desktop/in/b", "Documents/Backup/2020/in/b"),
        pair("Desktop/in/deep/c", "Documents/Backup/2020/in/deep/c"),
    ];
    assert_eq!(copies(&engine), expected);
    // Two are no folder yet.
    fs::remove_file(home(&fixture).join("Pictures/2020/a")).unwrap();
    assert_eq!(copies(&engine).len(), 5);
}

/// What the user ticked, by the paths of all of them, and what of it can go.
fn plan(found: &Found, home: &Path, ticked: &[&str]) -> (Plan, Vec<PathBuf>) {
    let report = found.report();
    let at = |path: &Path| {
        report
            .items
            .iter()
            .position(|item| item.finding.path == path)
    };
    let downloads = &report.items[at(&home.join("Downloads")).unwrap()];
    let parts = found.parts(downloads).unwrap();
    let (mut items, mut picked) = (HashSet::new(), Vec::new());
    let parts = parts.iter().map(|part| &part.finding);
    let copies = found.copies(&report);
    let inside = copies.iter().flat_map(|row| match row {
        Row::Around(all) => &all.rows[..],
        _ => &[],
    });
    let best = inside.filter_map(|row| match row {
        Row::Best(best) => Some(*best),
        _ => None,
    });
    let parts = parts.chain(best);
    let parts: Vec<_> = parts.collect();
    for path in ticked.iter().map(|path| home.join(path)) {
        match at(&path) {
            Some(item) => drop(items.insert(item)),
            None => picked.push(*parts.iter().find(|part| part.path == path).unwrap()),
        }
    }
    let plan = found.plan_with_parts(&items, &picked, true, &|| {});
    let mut ready: Vec<_> = plan.ready().map(|item| item.path.clone()).collect();
    ready.sort();
    (plan, ready)
}

/// The same with the folder in the list itself, and inside Downloads.
#[test]
fn one_always_stays() {
    for is_folder in [false, true] {
        let fixture = Fixture::new();
        let home = home(&fixture);
        written(&fixture, "Downloads/in/kept", &text(b"a"), 0);
        written(&fixture, "Downloads/in/second", &text(b"a"), 1);
        written(&fixture, "Downloads/third", &text(b"a"), 2);
        written(&fixture, "Downloads/fourth", &text(b"a"), 3);
        let engine = engine(&fixture);
        let found = match is_folder {
            false => engine.scan(&|_| {}).unwrap(),
            true => engine
                .scan_folder(&home.join("Downloads"), &|_| {})
                .unwrap(),
        };
        let kept = "Downloads/in/kept";
        let expected = ["fourth", "in/second", "third"];
        let expected = expected.map(|name| pair(&format!("Downloads/{name}"), kept));
        assert_eq!(copies_in(&found, &home), expected);
        let ready = |ticked: &[&str]| plan(&found, &home, ticked).1;
        let paths = |all: &[&str]| all.iter().map(|path| home.join(path)).collect::<Vec<_>>();
        // Two of them.
        let two = ["Downloads/fourth", "Downloads/third"];
        assert_eq!(ready(&two), paths(&two));
        // All of them, as a list with a mistake would have it.
        let every = ["Downloads/in/kept", "Downloads/in/second", two[0], two[1]];
        let (all, moves) = plan(&found, &home, &every);
        assert!(moves.is_empty() && all.items.len() == 4, "{all:?}");
        assert_eq!(ready(&every[..3]), paths(&[two[0], every[0], every[1]]));
        // The folder of the one that stays: it goes with the copy in it, and all others stay.
        let (all, moves) = plan(&found, &home, &["Downloads/in", two[0], two[1]]);
        assert_eq!(moves, paths(&["Downloads/in"]));
        let refused = all.items.iter().filter_map(|item| match &item.step {
            Step::Refused(Reason::Other(why)) => Some(&why.error),
            _ => None,
        });
        let refused: Vec<_> = refused.collect();
        assert_eq!(refused.len(), 2);
        let why = "~/Downloads/in goes with its last other copy, and one has to stay.";
        assert_eq!(refused[0], why);
        // A folder around both is a folder like any other, ticked with the copy or alone.
        for ticked in [
            &["Downloads/in"][..],
            &["Downloads/in", "Downloads/in/second"],
        ] {
            let (all, moves) = plan(&found, &home, ticked);
            assert_eq!(moves, paths(&["Downloads/in"]));
            assert_eq!(all.items.len(), 1);
            assert!(all.items[0].bytes >= 2 * SIZE as u64);
        }
        assert_eq!(common::moved(&engine, &all), paths(&["Downloads/in"]));
        // Now nothing is there to compare with.
        let (all, moves) = plan(&found, &home, &two);
        assert_eq!(moves.len(), 2);
        assert!(common::moved(&engine, &all).is_empty());
    }
}

/// Then the user picked the folders, and not the files.
#[test]
fn two_folders_with_a_copy_each_are_folders_like_any_other() {
    let fixture = Fixture::new();
    let home = home(&fixture);
    written(&fixture, "Downloads/in/a", &text(b"a"), 0);
    written(&fixture, "Downloads/out/a", &text(b"a"), 1);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let folders = ["Downloads/in", "Downloads/out"];
    let (all, moves) = plan(&found, &home, &folders);
    assert_eq!(moves, folders.map(|path| home.join(path)));
    assert_eq!(common::moved(&engine, &all).len(), 2);
}

/// Any of a set can go, also the one in the best place, but only while another one is there that
/// isn't in the plan. Each change comes after the plan.
#[test]
fn the_last_one_has_to_be_there_and_the_same() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 5] = [
        ("removed", |last| fs::remove_file(last).unwrap()),
        ("changed", |last| {
            let mut text = fs::read(last).unwrap();
            text[SIZE / 4] += 1;
            fs::write(last, text).unwrap();
        }),
        ("a link to one that goes", |last| {
            fs::remove_file(last).unwrap();
            symlink("../Documents/a", last).unwrap();
        }),
        ("a second name of one that goes", |last| {
            fs::remove_file(last).unwrap();
            fs::hard_link(last.with_file_name("../Documents/a"), last).unwrap();
        }),
        ("nothing", |_| {}),
    ];
    let going = ["Documents/a", "Music/a"];
    for (name, change) in changes {
        let fixture = Fixture::new();
        let home = home(&fixture);
        let last = write(&fixture, "Downloads/a", &text(b"a"));
        for path in going {
            write(&fixture, path, &text(b"a"));
        }
        let engine = engine(&fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let (all, moves) = plan(&found, &home, &going);
        assert_eq!(moves, going.map(|path| home.join(path)));
        change(&last);
        let moved = common::moved(&engine, &all).len();
        // The second name is still the same for the other one, so that one can go.
        let expected = match name {
            "nothing" => 2,
            "a second name of one that goes" => 1,
            _ => 0,
        };
        assert_eq!(moved, expected, "{name}");
        let left = ["Downloads/a", "Documents/a", "Music/a"].map(|path| fs::read(home.join(path)));
        assert!(
            left.iter().flatten().any(|left| *left == text(b"a")),
            "{name}"
        );
    }
}

/// With several that stay, one is enough.
#[test]
fn another_one_that_stays_is_enough() {
    let fixture = Fixture::new();
    let home = home(&fixture);
    for folder in ["Documents", "Music", "Downloads"] {
        write(&fixture, &format!("{folder}/a"), &text(b"a"));
    }
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let (all, _) = plan(&found, &home, &["Downloads/a"]);
    fs::remove_file(home.join("Documents/a")).unwrap();
    assert_eq!(common::moved(&engine, &all), [home.join("Downloads/a")]);
}

#[test]
fn one_on_another_drive_is_not_enough() {
    if !common::can_mount() {
        return;
    }
    let fixture = Fixture::new();
    let home = home(&fixture);
    write(&fixture, "Documents/a", &text(b"a"));
    write(&fixture, "Downloads/a", &text(b"a"));
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let (all, moves) = plan(&found, &home, &["Downloads/a"]);
    assert_eq!(moves.len(), 1);
    let documents = home.join("Documents");
    common::run("mount -t tmpfs tmpfs", &[&documents]);
    let _mounted = common::Mounted(documents);
    write(&fixture, "Documents/a", &text(b"a"));
    assert!(common::moved(&engine, &all).is_empty());
}

#[test]
fn two_downloads_never_go_together() {
    let fixture = Fixture::new();
    let first = write(&fixture, "Downloads/a.deb", &text(DEB));
    let copy = write(&fixture, "Downloads/a (1).deb", &text(DEB));
    let mut engine = engine(&fixture);
    engine.now = || now() + 40 * DAY;
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = |path: &Path| {
        report
            .items
            .iter()
            .position(|item| item.finding.path == path)
            .unwrap()
    };
    let both = HashSet::from([at(&first), at(&copy)]);
    let plan = found.plan(&both, true);
    assert!(plan.ready().next().is_none() && plan.items.len() == 2);

    // Two plans from one scan.
    let plan = found.plan(&HashSet::from([at(&first)]), true);
    engine.clean(&plan, &mut |_| {}).unwrap();
    assert!(!first.exists());
    let plan = found.plan(&HashSet::from([at(&copy)]), true);
    let actions = engine.clean(&plan, &mut |_| {}).unwrap_or_default();
    assert!(actions.iter().all(|action| action.result != Status::Done));
    assert!(copy.exists());
}
