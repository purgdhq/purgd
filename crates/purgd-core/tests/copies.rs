use std::collections::HashSet;
use std::fs::{self, File, FileTimes, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use purgd_core::clean::Step;
use purgd_core::engine::{Engine, Found, Group, Reason};
use purgd_core::platform::Home;
use purgd_core::store::Status;
use purgd_fixtures::Fixture;

const DAY: i64 = 24 * 60 * 60;
const SIZE: usize = 1_200_000;
const DEB: &[u8] = b"!<arch>\ndebian-binary   ";

/// The home is `me`.
fn engine(fixture: &Fixture) -> Engine {
    let mut engine = Engine::new(Home::new(home(fixture)), Vec::new()).unwrap();
    engine.root = fixture.root();
    engine
}

fn now() -> i64 {
    let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    time.as_secs() as i64
}

fn home(fixture: &Fixture) -> PathBuf {
    fixture.root().join("me")
}

fn text(start: &[u8]) -> Vec<u8> {
    let mut text = start.to_vec();
    text.resize(SIZE, 7);
    text
}

fn write(fixture: &Fixture, path: &str, text: &[u8]) -> PathBuf {
    let path = home(fixture).join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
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
        let other = item.finding.may_be_copy_of.as_ref()?;
        assert_eq!(
            (item.group, &*item.finding.entry.name),
            (Group::Review, "Possible copy")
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
fn only_the_download_is_offered() {
    let fixture = Fixture::new();
    for (name, other) in [
        ("a.pdf", "Documents/work/letter.pdf"),
        ("b.jpg", "Pictures/2026/b.jpg"),
        ("c.mkv", "Videos/c.mkv"),
        ("d.mp3", "Music/d.mp3"),
        ("e.bin", "elsewhere/e.bin"),
        ("f.bin", "Downloads/folder/f.bin"),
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
    ];
    assert_eq!(copies(&engine), expected);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let item = &report.items[report.find("a.pdf", &engine.home.path).unwrap()];
    let details = found.explain(item, &|_| {}).unwrap();
    let other = home(&fixture).join("Documents/work/letter.pdf");
    assert_eq!(details.exact_copy_of, Some(other.display().to_string()));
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
    // The home, Downloads itself, inside it, and hidden.
    write(&fixture, "Geladen/in/a", &text(b"a"));
    write(&fixture, ".in/a", &text(b"a"));
    for folder in ["", "Geladen", "Geladen/in", ".in"] {
        assert_eq!(set(folder), [], "{folder}");
    }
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
    let expected = [pair("Papiere/Geladen/b", "Papiere/b")];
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
        ("Documents/a", "Documents/a.part", String::new(), false),
        ("Documents/a", "Documents/x", rule("Documents/a"), false),
        ("Documents/a", "Documents/x", rule("Documents"), false),
        ("Documents/a", "Documents/x", rule("Downloads/a"), false),
        (
            "Documents/a",
            "Downloads/a.crdownload",
            String::new(),
            false,
        ),
        ("Music/a", "Documents/x", String::new(), false),
        (".ssh/a", "Documents/x", String::new(), false),
    ] {
        let fixture = Fixture::new();
        write(&fixture, "Downloads/a", &text(b"a"));
        write(&fixture, also, b"");
        let path = write(&fixture, other, &text(b"a"));
        write(&fixture, ".config/purgd/rules.toml", rules.as_bytes());
        let engine = engine(&fixture);
        let expected = [pair("Downloads/a", other)];
        let expected = if is_opened { &expected[..] } else { &[] };
        assert_eq!(copies(&engine), expected, "{other} {also} {rules}");
        fs::set_permissions(path, Permissions::from_mode(0o000)).unwrap();
        let found = engine.scan(&|_| {}).unwrap();
        let not_compared = found.report().not_compared.len();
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
    assert!(found.report().not_compared.is_empty());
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
    // Too small, and of another size.
    write(&fixture, "Downloads/five", &vec![5; 999_999]);
    write(&fixture, "Documents/five", &vec![5; 999_999]);
    write(&fixture, "Downloads/six", &vec![6; SIZE]);
    write(&fixture, "Documents/six", &vec![6; SIZE + 1]);
    // Can be the app itself, which its menu entry starts.
    let app = write(&fixture, "Downloads/app", &text(b"app"));
    write(&fixture, "Documents/app", &text(b"app"));
    fs::set_permissions(app, Permissions::from_mode(0o755)).unwrap();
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
    let program = |path: &Path| {
        let file = File::open(path).unwrap();
        Command::new("sleep")
            .arg("60")
            .stdin(Stdio::from(file))
            .spawn()
            .unwrap()
    };
    let programs = [program(&open[0]), program(&open[3])];
    let found = copies(&engine(&fixture));
    for mut program in programs {
        program.kill().unwrap();
        program.wait().unwrap();
    }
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
        .or_else(|_| report.find("possible-copy", &engine.home.path))
        .unwrap();
    let error = found.explain(&report.items[at], &|_| {}).err().unwrap();
    assert!(error.error.starts_with("It isn't the same as "), "{error}");
    let items = HashSet::from([at]);
    let actions = engine
        .clean(&found.plan(&items, &items), &mut |_| {})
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
        let plan = found.plan(&items, &HashSet::new());
        assert_eq!(plan.items[0].step, Step::Refused(Reason::NeedsLook));
        let plan = found.plan(&items, &items);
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
            assert_eq!(trash[0].name.as_deref(), Some("Exact copy"));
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
    let plan = found.plan(&items, &items);
    let clean = || engine.clean(&plan, &mut |_| {}).unwrap();

    let file = File::open(&other).unwrap();
    let mut program = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::from(file))
        .spawn()
        .unwrap();
    let actions = clean();
    program.kill().unwrap();
    program.wait().unwrap();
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
        .find(|item| item.finding.may_be_copy_of.is_some());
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
        let sums = [report.scanned_bytes, report.review.bytes, report.kept_bytes];
        (names, sums, report.review.items)
    };
    let (installer, copy) = (sums(b"?"), sums(DEB));
    assert_eq!(installer.0, ["Old installer"]);
    assert_eq!(copy.0, ["Possible copy"]);
    assert_eq!((installer.1, installer.2), (copy.1, copy.2));
}

#[test]
fn too_many_of_one_size_end_the_search_and_are_named() {
    let fixture = Fixture::new();
    write(&fixture, "Downloads/small", &text(b"small"));
    for i in 0..1100 {
        let other = write(&fixture, &format!("Documents/{i:04}"), b"other");
        File::options()
            .write(true)
            .open(other)
            .unwrap()
            .set_len(SIZE as u64)
            .unwrap();
    }
    // Last in the alphabet, but the largest is looked at first.
    write(&fixture, "Downloads/z-large", &vec![3; 2 * SIZE]);
    write(&fixture, "Videos/z", &vec![3; 2 * SIZE]);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let expected = [pair("Downloads/z-large", "Videos/z")];
    assert_eq!(copies_in(&found, &engine.home.path), expected);
    let small = home(&fixture).join("Downloads/small").display().to_string();
    assert_eq!(found.report().not_compared, &[small].into());
}

#[test]
fn in_downloads_the_numbered_one_goes() {
    for (names, expected) in [
        (
            vec!["a.deb", "a (1).deb", "a(2).deb"],
            vec![("a (1).deb", "a.deb"), ("a(2).deb", "a.deb")],
        ),
        // Only numbered ones are left.
        (
            vec!["a (10).deb", "a (2).deb"],
            vec![("a (10).deb", "a (2).deb")],
        ),
        (vec!["a (1).deb"], vec![]),
        (
            vec!["a (1).tar.gz", "a.tar.gz"],
            vec![("a (1).tar.gz", "a.tar.gz")],
        ),
        (vec!["a", "a (1)"], vec![("a (1)", "a")]),
        (
            vec!["a (1) (1).deb", "a (1).deb"],
            vec![("a (1) (1).deb", "a (1).deb")],
        ),
        // Not the same name.
        (vec!["a.deb", "b.deb"], vec![]),
        (vec!["a.deb", "b (1).deb"], vec![]),
        (vec!["a.deb", "A (1).deb"], vec![]),
        (vec!["a.deb", "a (1).rpm"], vec![]),
        (vec!["a.deb", "a-1.deb"], vec![]),
        (vec!["a.deb", "a (copy).deb"], vec![]),
        (vec!["a.deb", "a (1)b.deb"], vec![]),
        (vec!["(1).deb", ".deb"], vec![]),
        // A year.
        (vec!["film.mkv", "film (2010).mkv"], vec![]),
    ] {
        let fixture = Fixture::new();
        for name in &names {
            write(&fixture, &format!("Downloads/{name}"), &text(b"a"));
        }
        let inside = |name: &str| format!("Downloads/{name}");
        let expected = expected
            .into_iter()
            .map(|(copy, other)| (inside(copy), inside(other)));
        let expected: Vec<_> = expected.collect();
        assert_eq!(copies(&engine(&fixture)), expected, "{names:?}");
        // One outside is the better one to keep.
        write(&fixture, "Documents/z", &text(b"a"));
        let found = copies(&engine(&fixture));
        assert!(
            found.iter().all(|(_, other)| other == "Documents/z"),
            "{found:?}"
        );
        assert_eq!(
            found.len(),
            names.iter().filter(|name| !name.starts_with('.')).count()
        );
    }

    // The one without a number is something else, the other two are the same.
    let fixture = Fixture::new();
    write(&fixture, "Downloads/a.deb", &text(b"b"));
    write(&fixture, "Downloads/a (1).deb", &text(b"a"));
    write(&fixture, "Downloads/a (2).deb", &text(b"a"));
    let expected = [pair("Downloads/a (2).deb", "Downloads/a (1).deb")];
    assert_eq!(copies(&engine(&fixture)), expected);
}

#[test]
fn versions_are_not_copies() {
    let fixture = Fixture::new();
    write(&fixture, "Downloads/app_1.0.deb", &text(DEB));
    write(
        &fixture,
        "Downloads/app_1.1.deb",
        &text(&[DEB, b"1.1"].concat()),
    );
    let mut engine = engine(&fixture);
    let installers = |engine: &Engine| {
        let found = engine.scan(&|_| {}).unwrap();
        assert_eq!(copies_in(&found, &engine.home.path), []);
        let report = found.report();
        let items = report.items.iter();
        items
            .filter(|item| item.finding.entry.name == "Old installer")
            .count()
    };
    assert_eq!(installers(&engine), 0);
    engine.now = || now() + 40 * DAY;
    assert_eq!(installers(&engine), 2);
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
    let plan = found.plan(&both, &both);
    let step = |path: &Path| {
        &plan
            .items
            .iter()
            .find(|item| item.path == path)
            .unwrap()
            .step
    };
    assert_eq!(step(&first), &Step::Ready);
    assert!(
        matches!(step(&copy), Step::Refused(Reason::Other(why)) if why.next == "Choose only one.")
    );
    engine.clean(&plan, &mut |_| {}).unwrap();
    assert!(!first.exists() && copy.exists());

    // Two plans from one scan.
    let plan = found.plan(&HashSet::from([at(&copy)]), &both);
    let actions = engine.clean(&plan, &mut |_| {}).unwrap_or_default();
    assert!(actions.iter().all(|action| action.result != Status::Done));
    assert!(copy.exists());
}
