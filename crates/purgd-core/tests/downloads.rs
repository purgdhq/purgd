use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use purgd_core::clean::Step;
use purgd_core::engine::{Engine, Failure, Group, Reason};
use purgd_core::platform::Home;
use purgd_core::store::Status;
use purgd_fixtures::Fixture;

const DAY: i64 = 24 * 60 * 60;
const DEB: &[u8] = b"!<arch>\ndebian-binary   0           0     0     100644  4         `\n2.0\n";
const LARGE: usize = 3_000_000;

/// The home is `me`. What is in it arrived 40 days ago, as far as the engine knows.
fn engine(fixture: &Fixture) -> Engine {
    let mut engine = Engine::new(Home::new(home(fixture)), Vec::new()).unwrap();
    engine.root = fixture.root();
    engine.now = || now() + 40 * DAY;
    engine
}

fn now() -> i64 {
    let time = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    time.as_secs() as i64
}

fn home(fixture: &Fixture) -> PathBuf {
    fixture.root().join("me")
}

fn write(fixture: &Fixture, path: &str, start: &[u8]) -> PathBuf {
    let path = home(fixture).join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = start.to_vec();
    text.resize(LARGE, 1);
    fs::write(&path, text).unwrap();
    path
}

/// Names of the installers it offers.
fn offered(engine: &Engine) -> Vec<String> {
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let items = report.items.iter();
    let items = items.filter(|item| {
        ["old-installer:", "old-disk", "unused-"]
            .iter()
            .any(|start| item.id.starts_with(start))
    });
    let mut names: Vec<_> = items
        .map(|item| {
            assert_eq!(item.group, Group::Review);
            let name = item.finding.path.file_name().unwrap();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

fn at_end(end: &[u8], from_end: usize) -> Vec<u8> {
    let mut text = vec![1; LARGE];
    text[LARGE - from_end..][..end.len()].copy_from_slice(end);
    text
}

fn iso() -> Vec<u8> {
    [&[0; 32769], &b"CD001"[..]].concat()
}

#[test]
fn only_what_is_an_installer_by_name_and_content_is_offered() {
    let fixture = Fixture::new().dir("me/Downloads");
    let add = |name: &str, start: &[u8]| write(&fixture, &format!("Downloads/{name}"), start);
    add("a.deb", DEB);
    add("b.RPM", b"\xed\xab\xee\xdb\x03");
    add("c.flatpak", b"flatpak\0\x01\0\x89\xe5");
    add("d.snap", b"hsqs");
    add("e.msi", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1");
    add("f.dmg", &at_end(b"koly", 512));
    add("g.iso", &iso());
    // Not what the name says, or only a name says it.
    add("text.deb", b"Dear Sir");
    add("koly.dmg", b"koly");
    add("deb.txt", DEB);
    add("photo.rpm.jpg", b"\xed\xab\xee\xdb");
    // On purpose: any of these can be the only one.
    for name in [
        "tool.exe",
        "tool.run",
        "backup.img",
        "backup.zip",
        "backup.tar.gz",
    ] {
        add(name, b"MZ");
    }
    fs::write(home(&fixture).join("Downloads/empty.deb"), "").unwrap();
    fs::write(home(&fixture).join("Downloads/short.iso"), "CD001").unwrap();
    // Somewhere else, or in a folder.
    write(&fixture, "Downloads/unpacked/x.deb", DEB);
    write(&fixture, "work/x.deb", DEB);
    let expected = [
        "a.deb",
        "b.RPM",
        "c.flatpak",
        "d.snap",
        "e.msi",
        "f.dmg",
        "g.iso",
    ];
    assert_eq!(offered(&engine(&fixture)), expected);
}

#[test]
fn nothing_is_followed_and_nothing_hangs() {
    let fixture = Fixture::new()
        .dir("me/Downloads")
        .dir("me/Downloads/folder.deb");
    let real = write(&fixture, "work/real.deb", DEB);
    let downloads = home(&fixture).join("Downloads");
    symlink(&real, downloads.join("link.deb")).unwrap();
    fs::hard_link(&real, downloads.join("second-name.deb")).unwrap();
    let pipe = CString::new(downloads.join("pipe.deb").as_os_str().as_bytes()).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(pipe.to_str().unwrap())
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(offered(&engine(&fixture)), [""; 0]);

    // The folder itself is a link.
    let fixture = Fixture::new().dir("me");
    write(&fixture, "elsewhere/a.deb", DEB);
    symlink("elsewhere", home(&fixture).join("Downloads")).unwrap();
    assert_eq!(offered(&engine(&fixture)), [""; 0]);
}

#[test]
fn new_and_unfinished_ones_stay() {
    let fixture = Fixture::new();
    let old = write(&fixture, "Downloads/a.deb", DEB);
    write(&fixture, "Downloads/b.iso", &iso());
    write(&fixture, "Downloads/b.iso.part", b"");
    let mut engine = engine(&fixture);
    // Its own date can be the one it had on the server.
    let file = fs::File::options().write(true).open(old).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
    engine.now = || now() + 29 * DAY;
    assert_eq!(offered(&engine), [""; 0]);
    engine.now = || now() + 31 * DAY;
    assert_eq!(offered(&engine), ["a.deb"]);
    // A clock that was wrong.
    engine.now = || now() - 400 * DAY;
    assert_eq!(offered(&engine), [""; 0]);
}

#[test]
fn what_is_open_or_mounted_stays() {
    let fixture = Fixture::new()
        .dir("sys/block/loop3/loop")
        .dir("sys/block/loop4/loop");
    let open = write(&fixture, "Downloads/open.iso", &iso());
    write(&fixture, "Downloads/mounted.iso", &iso());
    write(&fixture, "Downloads/free.iso", &iso());
    let backing = fixture.root().join("sys/block/loop3/loop/backing_file");
    fs::write(backing, "/me/Downloads/mounted.iso\n").unwrap();
    // Another one with the name of a download, which is free.
    let elsewhere = write(&fixture, "elsewhere/free.iso", &iso());
    let backing = fixture.root().join("sys/block/loop4/loop/backing_file");
    fs::write(backing, format!("{}\n", elsewhere.display())).unwrap();
    let mut program = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::from(fs::File::open(open).unwrap()))
        .spawn()
        .unwrap();
    let engine = engine(&fixture);
    let names = offered(&engine);
    let found = engine.scan(&|_| {}).unwrap();
    program.kill().unwrap();
    program.wait().unwrap();
    assert_eq!(names, ["free.iso"]);

    // It says why, for its path and for its name.
    let report = found.report();
    let find = |text: &str| report.find(text, &home(&fixture)).map(|_| ());
    for text in ["~/Downloads/open.iso", "open.iso"] {
        let error = format!("{text} is in use by sleep, so purgd didn't look at it.");
        let why = Failure::new(error, "Close it, then run again.");
        assert_eq!(find(text), Err(why));
    }
    let error = "mounted.iso is mounted as a disk, so purgd didn't look at it.";
    let why = Failure::new(error, "Unmount it, then run again.");
    assert_eq!(find("mounted.iso"), Err(why));
    assert_eq!(find("free.iso"), Ok(()));
    let unknown = find("other.iso").unwrap_err().error;
    assert!(
        unknown.starts_with("purgd knows nothing about other.iso"),
        "{unknown}"
    );
}

#[test]
fn a_synced_folder_is_left_alone() {
    for mark in [
        "Downloads/.stfolder",
        ".sync_0a1b2c.db",
        "cloud/.dropbox.cache",
        "OneDrive/x",
        // Only settings, and names that are a bit like it.
        "cloud/Downloads/x",
        ".dropbox",
        ".synced",
    ] {
        let is_synced = !["cloud/Downloads/x", ".dropbox", ".synced"].contains(&mark);
        let folder = match mark.split_once('/') {
            Some((top, _)) if top != "Downloads" => format!("{top}/Downloads"),
            _ => "Downloads".to_owned(),
        };
        let fixture = Fixture::new();
        write(&fixture, &format!("{folder}/a.deb"), DEB);
        write(&fixture, mark, b"");
        user_dirs(&fixture, &folder);
        let expected: &[&str] = if is_synced { &[] } else { &["a.deb"] };
        assert_eq!(offered(&engine(&fixture)), expected, "{mark}");
    }
}

fn user_dirs(fixture: &Fixture, folder: &str) {
    let path = home(fixture).join(".config/user-dirs.dirs");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("XDG_DOWNLOAD_DIR=\"$HOME/{folder}\"\n")).unwrap();
}

#[test]
fn the_folder_is_where_the_user_says() {
    let fixture = Fixture::new();
    write(&fixture, "Meine Dateien/a.deb", DEB);
    write(&fixture, "Downloads/b.deb", DEB);
    write(&fixture, "c.deb", DEB);
    user_dirs(&fixture, "Meine Dateien");
    assert_eq!(offered(&engine(&fixture)), ["a.deb"]);
    // The home itself means that there is none.
    for folder in ["", "/"] {
        user_dirs(&fixture, folder);
        assert_eq!(offered(&engine(&fixture)), [""; 0], "{folder}");
    }
}

#[test]
fn a_rule_of_the_user_counts_first() {
    let rule = |path: &str, rest: &str| format!("[[entry]]\npath = '{path}'\n{rest}\n");
    for (rules, expected) in [
        (rule("~/Downloads/a.deb", "protect = true"), vec!["b.deb"]),
        (rule("~/Downloads/a.deb", "verdict = 'keep'"), vec!["b.deb"]),
        (rule("~/Downloads", "protect = true"), vec![]),
        (
            rule("~/Downloads", "verdict = 'safe'\nolder-than-days = 900"),
            vec![],
        ),
        ("broken".to_owned(), vec!["a.deb", "b.deb"]),
    ] {
        let fixture = Fixture::new().dir("me/.config/purgd");
        write(&fixture, "Downloads/a.deb", DEB);
        write(&fixture, "Downloads/b.deb", DEB);
        fs::write(home(&fixture).join(".config/purgd/rules.toml"), &rules).unwrap();
        assert_eq!(offered(&engine(&fixture)), expected, "{rules}");
    }
}

fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

/// A real program, so that it can run. These bytes of it mean nothing to Linux.
fn app_image(fixture: &Fixture, name: &str, mode: u32) -> PathBuf {
    let mut program = fs::read("/bin/sh").unwrap();
    program[8..11].copy_from_slice(b"AI\x02");
    let path = home(fixture).join("Downloads").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, program).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    path
}

#[test]
fn an_app_image_that_can_start_is_an_app() {
    let fixture = Fixture::new();
    for (name, mode) in [
        ("all.AppImage", 0o755),
        ("mine.AppImage", 0o744),
        ("group.AppImage", 0o654),
        ("never.AppImage", 0o644),
    ] {
        app_image(&fixture, name, mode);
    }
    write(
        &fixture,
        "Downloads/first.appimage",
        b"\x7fELF\x02\x01\x01\0AI\x01",
    );
    write(
        &fixture,
        "Downloads/other.AppImage",
        b"\x7fELF\x02\x01\x01\0\0\0\0",
    );
    let expected = ["first.appimage", "never.AppImage"];
    assert_eq!(offered(&engine(&fixture)), expected);
}

#[test]
fn a_running_app_image_stays() {
    let fixture = Fixture::new();
    let path = app_image(&fixture, "a.AppImage", 0o755);
    // Waits for a line that never comes.
    let mut program = Command::new(&path);
    let program = program.args(["-c", "read line"]).stdin(Stdio::piped());
    let mut program = program.spawn().unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let found = offered(&engine(&fixture));
    assert!(program.try_wait().unwrap().is_none(), "it has to run");
    program.kill().unwrap();
    program.wait().unwrap();
    assert_eq!(found, [""; 0]);
    assert_eq!(offered(&engine(&fixture)), ["a.AppImage"]);
}

#[test]
fn an_app_image_in_a_menu_stays() {
    for (folder, line, is_named) in [
        (
            "me/.local/share/applications",
            "Exec=/x/My 100% App.AppImage %U",
            true,
        ),
        (
            "me/.local/share/applications",
            r#"Exec="/x/My 100%% App.AppImage" %U"#,
            true,
        ),
        (
            "me/.config/autostart",
            r"TryExec=/x/My\s100%\sApp.AppImage",
            true,
        ),
        (
            "usr/share/applications",
            "Exec=/x/My 100% App.AppImage",
            true,
        ),
        (
            "usr/local/share/applications",
            "Exec=/x/My 100% App.AppImage",
            true,
        ),
        (
            "me/.local/share/applications",
            "Exec=/x/Other.AppImage",
            false,
        ),
        ("me/notes", "Exec=/x/My 100% App.AppImage", false),
    ] {
        let fixture = Fixture::new().dir(folder);
        app_image(&fixture, "My 100% App.AppImage", 0o644);
        let folder = fixture.root().join(folder);
        fs::write(
            folder.join("a.desktop"),
            format!("[Desktop Entry]\n{line}\n"),
        )
        .unwrap();
        // Usual after an app was removed.
        symlink("/nowhere/b.desktop", folder.join("b.desktop")).unwrap();
        let found = offered(&engine(&fixture));
        assert_eq!(found.is_empty(), is_named, "{} {line}", folder.display());

        // One that can't be read could name it.
        let entry = folder.join("a.desktop");
        fs::set_permissions(&entry, Permissions::from_mode(0o000)).unwrap();
        if !folder.ends_with("notes") {
            assert_eq!(offered(&engine(&fixture)), [""; 0]);
        }
    }
}

/// Its size moves out of "Downloads", so all sums stay what they were.
#[test]
fn each_byte_counts_once() {
    let fixture = Fixture::new();
    let deb = write(&fixture, "Downloads/a.deb", DEB);
    let iso = write(&fixture, "Downloads/b.iso", &iso());
    write(&fixture, "Downloads/letter", b"");
    write(&fixture, "Documents/x", b"mine");
    write(&fixture, ".cache/pip/x", b"");
    let mut engine = engine(&fixture);
    let sums = |engine: &Engine| {
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let downloads = report.items.iter().find(|item| item.id == "downloads");
        let (safe, review) = (report.safe.bytes, report.review.bytes);
        let sums = [report.scanned_bytes, safe, review, report.kept_bytes];
        (sums, report.review.items, downloads.unwrap().finding.freed)
    };
    // The first one also makes purgd's own database, in this home.
    sums(&engine);
    let after = sums(&engine);
    engine.now = now;
    let before = sums(&engine);
    assert_eq!(after.0, before.0);
    assert_eq!((before.1, after.1), (1, 3));
    assert_eq!(before.2 - after.2, disk(&deb) + disk(&iso));
}

#[test]
fn it_moves_only_after_a_look_and_comes_back() {
    let fixture = Fixture::new();
    let path = write(&fixture, "Downloads/a.deb", DEB);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = |text: &str| report.find(text, &engine.home.path).unwrap();
    // The folder is still found by its name, also from elsewhere.
    assert_eq!(report.items[at("Downloads")].id, "downloads");
    let item = at("a.deb");
    let items = HashSet::from([item]);
    let plan = found.plan(&items, &HashSet::new());
    assert_eq!(plan.items[0].step, Step::Refused(Reason::NeedsLook));
    assert!(engine.clean(&plan, &mut |_| {}).unwrap().is_empty());

    let plan = found.plan(&items, &items);
    assert_eq!(
        (&plan.items[0].step, plan.bytes),
        (&Step::Ready, disk(&path))
    );
    engine.clean(&plan, &mut |_| {}).unwrap();
    assert!(!path.exists());
    let trash = engine.trash().unwrap();
    assert_eq!(trash[0].name.as_deref(), Some("Old installer"));
    engine.restore(&[&trash[0]], &mut |_| {}).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), LARGE as u64);

    // Another file with that name since the scan.
    fs::rename(&path, home(&fixture).join("moved")).unwrap();
    fs::write(&path, "new").unwrap();
    let actions = engine.clean(&plan, &mut |_| {}).unwrap();
    let why = Failure::new("It's something else now.", "Scan again.");
    assert_eq!(actions[0].result.to_string(), why.to_string());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
}

/// A list on the screen follows this.
#[test]
fn each_item_from_the_trash_is_reported_before_the_next() {
    let fixture = Fixture::new();
    for name in ["a", "b", "c"] {
        write(&fixture, &format!("Downloads/{name}.deb"), DEB);
    }
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let all: HashSet<_> = (0..found.report().items.len()).collect();
    let plan = found.plan(&all, &all);
    engine.clean(&plan, &mut |_| {}).unwrap();
    let trash = engine.trash().unwrap();
    assert_eq!(trash.len(), 3);
    // The second one can't go back, as something else is there now.
    fs::write(&trash[1].path, "new").unwrap();

    let items: Vec<_> = trash.iter().collect();
    let mut seen = Vec::new();
    let results = engine.restore(&items, &mut |action| {
        let next = items.get(seen.len() + 1);
        assert!(next.is_none_or(|next| next.path == trash[1].path || !next.path.exists()));
        assert_eq!(action.path, items[seen.len()].path);
        assert_eq!(action.result == Status::Done, seen.len() != 1);
        seen.push(action.path.clone());
    });
    assert_eq!((results.unwrap().len(), seen.len()), (3, 3));

    let mut deleted = 0;
    let left = engine.trash().unwrap();
    let left: Vec<_> = left.iter().collect();
    engine.delete(&left, &mut |_| deleted += 1).unwrap();
    assert_eq!(
        (left.len(), deleted, engine.trash().unwrap().len()),
        (1, 1, 0)
    );
}
