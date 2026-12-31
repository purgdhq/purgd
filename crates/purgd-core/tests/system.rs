//! What belongs to the system: only what its own tool would remove is found.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::SystemTime;

use common::{MB, days_ago, disk, engine};
use purgd_core::engine::{Found, Group};
use purgd_fixtures::Fixture;

const LOG: &str = "var/log/journal/0123456789abcdef0123456789abcdef";

/// The names of what is in the row with this name, and its size. `None` without a row.
fn row(fixture: &Fixture, name: &str) -> Option<(Vec<String>, u64)> {
    let engine = engine(fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let findings = report.items.iter().map(|item| item.finding);
    let mut findings = findings.filter(|finding| finding.entry.name == name);
    let found = findings.next()?;
    assert!(findings.next().is_none());
    let names = found.parts.iter().map(|path| {
        let path = Path::new(path).strip_prefix(fixture.root());
        path.unwrap().to_str().unwrap().to_owned()
    });
    Some((names.collect(), found.freed))
}

fn size(fixture: &Fixture, paths: &[&str]) -> u64 {
    let sizes = paths.iter().map(|path| disk(&fixture.root().join(path)));
    sizes.sum()
}

fn all(found: &Found, group: Group) -> Vec<String> {
    let report = found.report();
    let items = report.items.iter().filter(|item| item.group == group);
    items.map(|item| item.finding.entry.name.clone()).collect()
}

#[test]
fn package_files_count_only_as_far_as_their_tool_removes_them() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .with_apps()
        .with_tool("dnf5")
        .file("var/cache/apt/archives/a_1_all.deb", 2 * MB, now)
        .file("var/cache/apt/archives/lock", 3 * MB, now)
        .symlink("var/cache/apt/archives/b_1_all.deb", "lock")
        .file("var/cache/libdnf5/fedora-1/packages/a.rpm", 4 * MB, now)
        .file("var/cache/libdnf5/fedora-1/repodata/b.xml", 5 * MB, now)
        // Of the older dnf, which isn't the one that runs.
        .file("var/cache/dnf/fedora-1/packages/a.rpm", 6 * MB, now);
    for (name, path) in [
        ("APT package files", "var/cache/apt/archives/a_1_all.deb"),
        (
            "DNF package files",
            "var/cache/libdnf5/fedora-1/packages/a.rpm",
        ),
    ] {
        assert_eq!(row(&fixture, name).unwrap().1, size(&fixture, &[path]));
    }
}

#[test]
fn pacman_keeps_what_is_installed_and_other_settings_have_no_row() {
    let now = SystemTime::now();
    let folder = "var/cache/pacman/pkg";
    let old = [
        "tool-kit-0.9-1-any.pkg.tar.zst",
        "tool-kit-0.9-1-any.pkg.tar.zst.sig",
        "gone-1.0-1-x86_64.pkg.tar.xz",
    ];
    let mut fixture = Fixture::new()
        .with_apps()
        .with_pacman_package("tool-kit", &["usr/bin/tool-kit"])
        .file(&format!("{folder}/tool-kit-1.0-1-any.pkg.tar.zst"), MB, now)
        .file(&format!("{folder}/notes.txt"), MB, now);
    for name in old {
        fixture = fixture.file(&format!("{folder}/{name}"), MB, now);
    }
    let paths = old.map(|name| format!("{folder}/{name}"));
    let expected = size(&fixture, &paths.each_ref().map(|path| &**path));
    let name = "Pacman package files";
    // Nobody knows its settings.
    assert_eq!(row(&fixture, name), None);
    for (text, has_row) in [
        (
            "[options]\n#CacheDir = /x\nInclude = /etc/pacman.d/*.conf\n",
            true,
        ),
        ("[options]\nCacheDir = /x\n", false),
        ("[options]\n  CleanMethod=KeepCurrent\n", false),
        ("[core]\nInclude = /etc/pacman.d/gone\n", false),
    ] {
        fixture = fixture.text("etc/pacman.conf", text);
        let row = row(&fixture, name).map(|(_, size)| size);
        assert_eq!(row, has_row.then_some(expected), "{text}");
    }
    let fixture = fixture
        .text("etc/pacman.conf", "Include = /etc/pacman.d/*.conf\n")
        .text("etc/pacman.d/a.conf", "CacheDir = /x\n");
    assert_eq!(row(&fixture, name), None);
}

#[test]
fn of_the_log_the_oldest_finished_files_go() {
    // No blocks are needed to be large, but these count what they take.
    let id = "0123456789abcdef0123456789abcdef";
    let part = 1 << 20;
    let file = |name: String, mega: u64| (format!("{LOG}/{name}"), mega * part);
    let archived = |time: u32| format!("system@{id}-0000000000000001-{time:016x}.journal");
    let files = [
        file("system.journal".into(), 300),
        file(archived(30), 150),
        file(archived(20), 100),
        file(
            "user-1000@0000000000000010-0123456789abcdef.journal~".into(),
            40,
        ),
    ];
    let mut fixture = Fixture::new().with_apps();
    for (path, bytes) in &files {
        fixture = fixture.dir(LOG);
        let file = fs::File::create(fixture.root().join(path)).unwrap();
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, *bytes).unwrap();
    }
    // 590 MiB: without the oldest it is 550, and without the next 450.
    let goes = size(&fixture, &[&files[3].0, &files[2].0]);
    assert_eq!(row(&fixture, "System log").unwrap().1, goes);
    fs::remove_file(fixture.root().join(&files[1].0)).unwrap();
    assert_eq!(row(&fixture, "System log"), None);
}

/// The folders as the system has them, whatever the user running this lets others write.
fn close(fixture: &Fixture, folder: &str) {
    for path in Path::new(folder).ancestors() {
        let path = fixture.root().join(path);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Everybody can write in `/var/crash`.
#[test]
fn only_crash_reports_right_in_their_folders_are_found() {
    let now = SystemTime::now();
    let (crash, dumps) = ("var/crash", "var/lib/systemd/coredump");
    let odd = [
        "-rf.crash",
        "a b.crash",
        "a\nb.crash",
        "a;b.crash",
        "$(id).crash",
        "é.crash",
    ];
    let mut fixture = Fixture::new()
        .with_apps()
        .file(&format!("{crash}/_usr_bin_a.1000.crash"), 2 * MB, now)
        .file(&format!("{crash}/-rf.crash"), MB, now)
        .file(&format!("{crash}/notes.txt"), MB, now)
        .file(&format!("{crash}/folder.crash/inside.crash"), MB, now)
        .file("me/mine.crash", MB, now)
        .symlink(&format!("{crash}/link.crash"), "../../me/mine.crash")
        .hardlink(&format!("{crash}/second-name.crash"), "me/mine.crash")
        .file(&format!("{dumps}/core.a.1000.zst"), 3 * MB, now)
        .file(&format!("{dumps}/other"), MB, now);
    for name in &odd[1..] {
        fixture = fixture.file(&format!("{crash}/{name}"), MB, now);
    }
    close(&fixture, crash);
    close(&fixture, dumps);
    let paths = [
        "var/lib/systemd/coredump/core.a.1000.zst",
        "var/crash/_usr_bin_a.1000.crash",
        // With its whole path it is no option.
        "var/crash/-rf.crash",
    ];
    let (names, bytes) = row(&fixture, "Crash reports").unwrap();
    assert_eq!(
        (&*names, bytes),
        (&paths.map(String::from)[..], size(&fixture, &paths))
    );

    // Somebody else could put a link in the place of these.
    let root = fixture.root();
    let set = |path: &str, mode| {
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(mode)).unwrap();
    };
    set("var/crash", 0o1777);
    assert_eq!(row(&fixture, "Crash reports").unwrap().0.len(), 3);
    set("var/lib/systemd", 0o777);
    assert_eq!(row(&fixture, "Crash reports").unwrap().0, paths[1..]);
    set("var", 0o777);
    assert_eq!(row(&fixture, "Crash reports"), None);
    set("var", 0o755);
    fs::rename(root.join(crash), root.join("var/real")).unwrap();
    std::os::unix::fs::symlink("real", root.join(crash)).unwrap();
    assert_eq!(row(&fixture, "Crash reports"), None);
}

#[test]
fn when_the_system_deletes_crash_reports_is_read_from_its_rules() {
    let fixture =
        Fixture::new()
            .with_apps()
            .file("var/lib/systemd/coredump/core.a", MB, days_ago(1));
    close(&fixture, "var/lib/systemd/coredump");
    let rule = |age: &str| format!("# a rule\nd /var/lib/systemd/coredump 0755 root root {age}\n");
    let fixture = fixture.text("usr/lib/tmpfiles.d/systemd.conf", &rule("2w"));
    let says = |fixture: &Fixture, text: &str| {
        let engine = engine(fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let mut findings = report.items.iter().map(|item| item.finding);
        let reports = findings.find(|finding| finding.entry.name == "Crash reports");
        let entry = &reports.unwrap().entry;
        assert!(entry.if_removed.ends_with(text), "{}", entry.if_removed);
        assert!(!entry.what.contains('<') && !entry.if_removed.contains('<'));
    };
    says(&fixture, ". The system deletes them itself after 14 days");
    // The one in /etc is used instead.
    let fixture = fixture.text("etc/tmpfiles.d/systemd.conf", &rule("-"));
    says(&fixture, " any more");
    let fixture = fixture
        .text("etc/tmpfiles.d/systemd.conf", &rule("3d"))
        .file("var/crash/a.crash", MB, days_ago(1))
        .text(
            "etc/cron.daily/apport",
            "find /var/crash/. -type f -mtime +7 -exec rm\n",
        );
    says(
        &fixture,
        ". The system deletes them itself after 3 to 7 days",
    );
}

#[test]
fn without_its_tool_or_a_way_to_ask_it_has_no_box() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .with_apps()
        .file("var/cache/apt/archives/a.deb", 2 * MB, now);
    let tools = fixture.root().join("usr/bin");
    for (missing, why) in [
        ("pkexec", "Nothing here can ask for the password."),
        ("apt-get", "apt-get isn't there to do it."),
    ] {
        let can_go = |expected: bool| {
            let engine = engine(&fixture);
            let found = engine.scan(&|_| {}).unwrap();
            assert_eq!(all(&found, Group::System), ["APT package files"]);
            let report = found.report();
            let at = report.find("apt-package-files", &engine.home.path);
            let item = &report.items[at.unwrap()];
            assert_eq!(item.finding.clean.is_some(), expected);
            let why_not = found.explain(item, &|_| {}).unwrap().why_not;
            assert_eq!(why_not.as_deref(), (!expected).then_some(why));
            // It is never in what a clean takes without a question.
            assert!(report.choose(&[], true).ticked.is_empty());
            assert!(report.choose(&[], false).items.is_empty());
        };
        can_go(true);
        let away = tools.with_file_name("away");
        fs::rename(tools.join(missing), &away).unwrap();
        can_go(false);
        fs::rename(&away, tools.join(missing)).unwrap();
    }
}
