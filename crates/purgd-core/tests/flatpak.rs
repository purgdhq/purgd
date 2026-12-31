mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::time::SystemTime;

use common::{disk, engine, write};
use purgd_core::assess::Finding;
use purgd_core::catalog::Verdict;
use purgd_core::engine::Group;
use purgd_core::leftovers::unused_runtimes;
use purgd_fixtures::Fixture;

const ALL: &str = "var/lib/flatpak";
const MINE: &str = "home/me/.local/share/flatpak";
const THEIRS: &str = "home/you/.local/share/flatpak";

/// Installs these, each with its metadata. `base` is one of the above.
fn install(fixture: &Fixture, base: &str, parts: &[(&str, &str)]) {
    let base = fixture.root().join(base);
    fs::create_dir_all(base.join("repo/objects")).unwrap();
    fs::write(base.join("repo/config"), "[core]\nrepo_version=1\n").unwrap();
    for (name, metadata) in parts {
        let folder = base.join(name);
        fs::create_dir_all(folder.join("c1/files")).unwrap();
        symlink("c1", folder.join("active")).unwrap();
        fs::write(folder.join("c1/metadata"), metadata).unwrap();
        fs::write(folder.join("c1/files/lib"), [1; 5000]).unwrap();
    }
}

fn find_with(fixture: &Fixture, rules: &str) -> Vec<Finding<'static>> {
    let homes = ["home/me", "home/you"];
    common::leftovers(fixture, homes, &[], rules, unused_runtimes)
}

/// What would go, with the last part of the command.
fn found(fixture: &Fixture) -> Vec<String> {
    let found = find_with(fixture, "").into_iter().map(|found| {
        let is_for_all = found.path.starts_with(fixture.root().join("var"));
        let option = if is_for_all { "--system" } else { "--user" };
        assert!(found.parts.iter().all(|part| part.starts_with("runtime/")));
        let what = found.entry.what.split_once("these: ").unwrap().1;
        format!("{option} {what}")
    });
    found.collect()
}

fn app(runtime: &str) -> String {
    format!("[Application]\nname=a\nruntime={runtime}\n")
}

#[test]
fn only_runtimes_that_nothing_needs_are_offered() {
    let app =
        "[Application]\nruntime=P/x/1\nsdk=S/x/1\n[Extension A.Plugin]\nsubdirectories=true\n";
    let runtime = "
        [Runtime]
        name = P
        [Extension P.Locale]
        directory = share/locale
        [Extension P.GL@two]
        versions = 1;1-extra
        version = 9
        subdirectories = true
        [Extension Theme]
        version = 3
        [Context]
        shared = Extension No;";
    let fixture = Fixture::new();
    let used = [
        "P.Locale/x/1",
        "P.GL.default/x/1",
        "P.GL.default/x/1-extra",
        "Theme/x/3",
        "A.Plugin.One/x/stable",
    ];
    let unused = [
        "P/x/0",
        "P/arm/1",
        "P.Locale/x/0",
        "P.GL.default/x/9",
        "P.GLX/x/1",
        "Theme.More/x/3",
    ];
    install(
        &fixture,
        ALL,
        &[
            ("app/A/x/stable", app),
            ("runtime/P/x/1", runtime),
            ("runtime/S/x/1", ""),
        ],
    );
    for name in used.iter().chain(&unused) {
        install(
            &fixture,
            ALL,
            &[(&format!("runtime/{name}"), "[Runtime]\n")],
        );
    }
    // What flatpak leaves of a removed one.
    fs::create_dir_all(fixture.root().join(ALL).join("runtime/Gone/x/1")).unwrap();
    // More than five are only counted, by name.
    let all = "--system P.GL.default 9, P.GLX 1, P.Locale 0, P 1, P 0, Theme.More 3";
    assert_eq!(found(&fixture), [all]);
    let found = find_with(&fixture, "").remove(0);
    assert_eq!(found.path, fixture.root().join(ALL).join("runtime"));
    assert_eq!(found.verdict, Verdict::Review);

    install(&fixture, ALL, &[("runtime/Z/x/1", "")]);
    let shown = &self::found(&fixture)[0];
    assert!(shown.ends_with("P 1, P 0, 2 more"), "{shown}");
}

#[test]
fn what_an_extension_needs_to_download_its_data_stays() {
    let of = "[ExtensionOf]\nruntime=runtime/Q/x/1\n";
    let driver = format!("{of}[Extra Data]\nsize=1\n");
    let fixture = Fixture::new();
    let runtime = "[Extension D]\n[Extension E]\n";
    install(
        &fixture,
        ALL,
        &[
            ("app/A/x/1", &app("P/x/1")),
            ("runtime/P/x/1", runtime),
            ("runtime/Q/x/1", ""),
            ("runtime/R/x/1", ""),
            ("runtime/D/x/1", &driver),
            ("runtime/E/x/1", &of.replace('Q', "R")),
        ],
    );
    assert_eq!(found(&fixture), ["--system R 1"]);
}

#[test]
fn pinned_runtimes_and_what_they_need_stay() {
    let fixture = Fixture::new();
    install(
        &fixture,
        ALL,
        &[
            ("runtime/P/x/1", "[Runtime]\nsdk=S/x/1\n"),
            ("runtime/S/x/1", ""),
            ("runtime/P/x/2", ""),
            ("runtime/Q.a/x/1", ""),
            ("runtime/Q.b/x/1", ""),
            ("runtime/R/x/1", ""),
        ],
    );
    let config = "[core]\nxa.pinned=runtime/P/x/1;Q.*;runtime/R//2;\n";
    fs::write(fixture.root().join(ALL).join("repo/config"), config).unwrap();
    assert_eq!(found(&fixture), ["--system P 2, R 1"]);
}

#[test]
fn nothing_is_offered_if_something_is_not_clear() {
    let start = || {
        let fixture = Fixture::new();
        install(
            &fixture,
            ALL,
            &[
                ("app/A/x/1", &app("P/x/1")),
                ("runtime/P/x/1", ""),
                ("runtime/Q/x/1", ""),
            ],
        );
        install(&fixture, MINE, &[("runtime/M/x/1", "")]);
        fixture
    };
    assert_eq!(found(&start()), ["--system Q 1", "--user M 1"]);
    let break_it: [(&str, &str, Option<&str>); 9] = [
        ("app/A/x/1/c1/metadata", "", None),
        (
            "app/A/x/1/c1/metadata",
            "",
            Some("../../../../runtime/P/x/1/c1/metadata"),
        ),
        ("app/A/x/1/active", "", Some("../../../../runtime/P/x/1/c1")),
        ("app/A/x/1/active", "", Some("..")),
        ("app/A/x/1/active", "", Some("missing")),
        ("app", "", Some("runtime")),
        ("repo/config", "", None),
        (
            "../../../etc/flatpak/installations.d/more.conf",
            "[Installation \"more\"]",
            None,
        ),
        ("../../../etc/flatpak/installations.d", "", Some("missing")),
    ];
    for (path, text, link) in break_it {
        let fixture = start();
        let place = fixture.root().join(ALL).join(path);
        match fs::symlink_metadata(&place) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&place).unwrap(),
            Ok(_) => fs::remove_file(&place).unwrap(),
            Err(_) => fs::create_dir_all(place.parent().unwrap()).unwrap(),
        }
        match link {
            Some(link) => symlink(link, &place).unwrap(),
            None if text.is_empty() => {}
            None => fs::write(&place, text).unwrap(),
        }
        assert_eq!(found(&fixture), [""; 0], "{path} {link:?}");
    }
}

#[test]
fn runtimes_that_other_installations_need_stay() {
    let runtimes = [("runtime/P/x/1", ""), ("runtime/Q/x/1", "")];
    // An app of this user. flatpak knows of it too.
    let fixture = Fixture::new().dir("home/you");
    install(&fixture, ALL, &runtimes);
    install(&fixture, MINE, &[("app/A/x/1", &app("P/x/1"))]);
    assert_eq!(found(&fixture), ["--system Q 1"]);

    // flatpak would remove P, which an app for all users needs.
    let fixture = Fixture::new();
    install(&fixture, ALL, &[("app/A/x/1", &app("P/x/1"))]);
    install(&fixture, MINE, &runtimes);
    assert_eq!(found(&fixture), [""; 0]);
    // Not if there is another P.
    install(&fixture, ALL, &runtimes[..1]);
    assert_eq!(found(&fixture), ["--user P 1, Q 1"]);

    // And here, the app of another user.
    let fixture = Fixture::new();
    install(&fixture, ALL, &runtimes);
    install(&fixture, THEIRS, &[("app/A/x/1", &app("P/x/1"))]);
    assert_eq!(found(&fixture), [""; 0]);
}

#[test]
fn the_user_decides_if_the_apps_of_other_people_cannot_be_seen() {
    let fixture = Fixture::new();
    install(&fixture, ALL, &[("runtime/P/x/1", "")]);
    install(&fixture, MINE, &[("runtime/M/x/1", "")]);
    let fixture = fixture.unreadable_dir("home/you");
    let found = find_with(&fixture, "");
    assert_eq!(found[0].verdict, Verdict::Review);
    assert!(
        found[0]
            .entry
            .condition
            .as_ref()
            .unwrap()
            .contains("other people")
    );
    assert_eq!(
        (found[1].verdict, &found[1].reason),
        (Verdict::Review, &None)
    );
}

#[test]
fn only_files_that_are_really_gone_count() {
    let fixture = Fixture::new().dir("home/me");
    install(
        &fixture,
        ALL,
        &[
            ("app/A/x/1", &app("P/x/1")),
            ("runtime/P/x/1", ""),
            ("runtime/Q/x/1", ""),
            ("runtime/R/x/1", ""),
        ],
    );
    let base = fixture.root().join(ALL);
    let lib = |name: &str| base.join("runtime").join(name).join("x/1/c1/files/lib");
    let before = find_with(&fixture, "").remove(0).freed;
    let size = disk(&lib("Q"));
    assert!(before >= 2 * size);

    // flatpak's own store has a name for each file.
    fs::hard_link(lib("Q"), base.join("repo/objects/q")).unwrap();
    assert_eq!(find_with(&fixture, "")[0].freed, before);
    // Two unused ones share it, so it counts once.
    fs::hard_link(lib("Q"), lib("R").with_file_name("lib2")).unwrap();
    assert_eq!(find_with(&fixture, "")[0].freed, before);
    // One that is used has it too, and then a folder that isn't flatpak's.
    fs::hard_link(lib("Q"), lib("P").with_file_name("lib2")).unwrap();
    assert_eq!(find_with(&fixture, "")[0].freed, before - size);
    fs::hard_link(lib("R"), fixture.root().join("home/copy")).unwrap();
    assert_eq!(find_with(&fixture, "")[0].freed, before - 2 * size);
    // Nobody knows where this name is.
    fs::remove_file(lib("P").with_file_name("lib2")).unwrap();
    fs::rename(
        fixture.root().join("home/copy"),
        fixture.outside().join("copy"),
    )
    .unwrap();
    assert_eq!(find_with(&fixture, "")[0].freed, before - size);
}

#[test]
fn a_rule_that_protects_one_runtime_keeps_all() {
    let fixture = Fixture::new();
    install(
        &fixture,
        MINE,
        &[("runtime/P/x/1", ""), ("runtime/Q/x/1", "")],
    );
    let count = |path: &str| {
        let rules = format!("[[entry]]\npath = '{path}'\nprotect = true\n");
        find_with(&fixture, &rules).len()
    };
    assert_eq!(count("~/Documents"), 1);
    assert_eq!(count("~/.local/share/flatpak/runtime/P"), 0);
}

#[test]
fn the_cache_of_an_app_has_its_name_and_needs_a_look() {
    let now = SystemTime::now();
    let app = "var/lib/flatpak/app/org.telegram.desktop";
    let entry = "current/active/export/share/applications/org.telegram.desktop.desktop";
    let fixture = Fixture::new()
        .file("me/.var/app/org.telegram.desktop/cache/a", 2_000_000, now)
        .file("me/.var/app/org.gone.App/cache/a", 2_000_000, now)
        .file(
            "me/.var/app/org.mozilla.firefox/cache/mozilla/a",
            2_000_000,
            now,
        )
        .file("me/.var/app/app.zen_browser.zen/cache/a", 2_000_000, now)
        .dir(&format!("{app}/x86_64/stable/1"))
        .symlink(&format!("{app}/x86_64/stable/active"), "1")
        .symlink(&format!("{app}/current"), "x86_64/stable");
    let entry = fixture.root().join(app).join(entry);
    write(&entry, "[Desktop Entry]\nName=Telegram\nName[de]=Anders\n");
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let items = report.items.iter();
    let items = items.filter(|item| item.group.can_go());
    let mut items: Vec<_> = items
        .map(|item| (&*item.finding.entry.name, item.group))
        .collect();
    items.sort_by_key(|(name, _)| *name);
    let expected = [
        ("Firefox cache", Group::Safe),
        ("Org.gone.App cache", Group::Review),
        ("Org.mozilla.firefox cache", Group::Review),
        ("Telegram cache", Group::Review),
    ];
    assert_eq!(items, expected);
}
