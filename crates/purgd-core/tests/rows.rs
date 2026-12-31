//! What a list shows: items, and rows with others inside.

mod common;

use std::path::Path;
use std::time::SystemTime;

use common::{MB, engine, home};
use purgd_core::engine::{Around, Engine, Found, Group, Holds, Report, Row};
use purgd_fixtures::{Fixture, Running};

fn files(files: &[(&str, u64)]) -> Fixture {
    let now = SystemTime::now();
    let files = files.iter();
    files.fold(Fixture::new(), |fixture, (path, size)| {
        fixture.file(&format!("me/{path}"), *size, now)
    })
}

/// All that a scan shows.
fn rows<'f>(found: &'f Found, report: &Report) -> Vec<Row<'f>> {
    let items = report.choose(&[], true).items;
    let mut rows = found.grouped(report, &items);
    let more = [
        found.in_use(report),
        found.duplicates(report),
        found.kept_by_apps(report),
    ];
    rows.extend(more.into_iter().flatten());
    rows
}

fn around<'r>(rows: &'r [Row<'r>], name: &str) -> &'r Around<'r> {
    let mut all = rows.iter().filter_map(|row| match row {
        Row::Around(all) => Some(&**all),
        _ => None,
    });
    all.find(|all| all.finding.entry.name == name).expect(name)
}

/// As a list calls them.
fn names<'r>(rows: &'r [Row], report: &'r Report) -> Vec<&'r str> {
    let names = rows.iter().map(|row| match row {
        Row::Item(item) => &*report.items[*item].finding.entry.name,
        Row::Around(all) => &all.finding.entry.name,
        Row::Best(best) => &best.entry.name,
        Row::Shared(shared) => &shared.finding.entry.name,
        Row::Kept(kept) => &kept.finding.entry.name,
    });
    let mut names: Vec<_> = names.collect();
    names.sort_unstable();
    names
}

fn bytes(rows: &[Row], report: &Report) -> u64 {
    let sizes = rows.iter().map(|row| match row {
        Row::Item(item) => report.items[*item].finding.freed,
        Row::Around(all) => all.finding.freed,
        Row::Best(_) | Row::Shared(_) | Row::Kept(_) => 0,
    });
    sizes.sum()
}

#[test]
fn a_kind_has_one_row_for_what_is_safe_and_one_for_what_needs_a_look() {
    let fixture = files(&[
        (".cache/pip/a", 3 * MB),
        (".npm/_cacache/a", 2 * MB),
        ("go/pkg/mod/a", 4 * MB),
        (".cache/pypoetry/a", 2 * MB),
        // One alone, one that is never in a group, and what purgd doesn't know.
        (".cache/ms-playwright/a", 2 * MB),
        (".claude/projects/a", 2 * MB),
        ("Games/a", 2 * MB),
        ("Recordings/a", 2 * MB),
    ]);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let rows = rows(&found, &report);
    let expected = [
        "Claude Code sessions",
        "Games",
        "Package caches",
        "Package caches",
        "Playwright browsers",
        "Recordings",
    ];
    assert_eq!(names(&rows, &report), expected);
    for row in &rows {
        let Row::Around(all) = row else { continue };
        let inside = all.rows.iter().map(|row| match row {
            Row::Item(item) => &report.items[*item],
            _ => panic!("{}", all.finding.entry.name),
        });
        let inside: Vec<_> = inside.collect();
        if all.holds == Holds::Kind {
            assert_eq!(inside.len(), 2);
            assert!(inside.iter().all(|item| item.group == all.group));
            let bytes: u64 = inside.iter().map(|item| item.finding.freed).sum();
            assert_eq!(all.finding.freed, bytes);
        }
    }
}

/// Space that only goes with several items is in one of their groups, but in no size.
#[test]
fn shared_files_have_a_row_that_says_when_they_go() {
    let mut fixture = files(&[(".cache/uv/archive/a", 3 * MB), (".cache/uv/b", MB)]);
    for (project, when) in [("harbor", "both"), ("tides", "all 3")] {
        fixture = fixture
            .file(
                &format!("me/{project}/pyproject.toml"),
                10,
                SystemTime::now(),
            )
            .file(&format!("me/{project}/.venv/own"), MB, SystemTime::now())
            .hardlink(&format!("me/{project}/.venv/a"), "me/.cache/uv/archive/a");
        let engine = engine(&fixture);
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let rows = rows(&found, &report);
        // Even of one environment, as it isn't alone in there.
        let all = around(&rows, "Python environments");
        let Some(Row::Shared(shared)) = all.rows.last() else {
            panic!("no shared row");
        };
        assert_eq!(shared.finding.entry.name, "Shared with the uv cache");
        assert_eq!(shared.when, format!("only free if {when} go"));
        assert!((3 * MB..4 * MB).contains(&shared.finding.freed));
        assert!(shared.finding.clean.is_none());
        let environments = all.rows.len() as u64 - 1;
        assert!(all.finding.freed < (environments + 1) * MB);
        assert!(names(&rows, &report).contains(&"uv cache"));
        // Nothing counts twice or is missing: only small files have no row.
        let left = report.scanned_bytes - bytes(&rows, &report) - shared.finding.freed;
        assert!(left < MB, "{left}");
    }
}

/// Nobody can close the desktop.
#[test]
fn what_the_desktop_uses_has_no_row() {
    let desktop = ".cache/mesa_shader_cache/a";
    let fixture = files(&[(desktop, 3 * MB), (".cache/pip/a", 2 * MB)]);
    let engine = engine(&fixture);
    let show = || {
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let rows = rows(&found, &report);
        names(&rows, &report).join(", ")
    };
    assert_eq!(show(), "Graphics cache, pip cache");
    let paths = [desktop, ".cache/pip/a"].map(|path| home(&fixture).join(path));
    let _programs = paths.each_ref().map(|path| Running::holding(path));
    assert_eq!(show(), "In use");
}

/// Whatever share of the disk it is.
#[test]
fn what_purgd_does_not_know_has_a_row_from_1_mb() {
    let fixture = files(&[
        ("huge/a", 120 * MB),
        ("one/a", MB + 100_000),
        ("two.iso", MB + 100_000),
        ("small/a", MB / 2),
    ]);
    let engine = engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let items = report.choose(&[], true).items.into_iter();
    let mut items: Vec<_> = items
        .map(|i| {
            report.items[i]
                .finding
                .path
                .strip_prefix(home(&fixture))
                .unwrap()
        })
        .collect();
    items.sort_unstable();
    assert_eq!(items, ["huge", "one", "two.iso"].map(Path::new));
    assert_eq!(report.unknown.items, 3);
}

/// Of each: its name, its place, and what removes it.
fn kept(engine: &Engine) -> Vec<(String, String, Option<String>)> {
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let Some(Row::Around(all)) = found.kept_by_apps(&report) else {
        return Vec::new();
    };
    assert_eq!((all.holds, all.group), (Holds::Apps, Group::Kept));
    let rows = all.rows.iter().map(|row| {
        let Row::Kept(kept) = row else {
            panic!("another row");
        };
        let finding = &kept.finding;
        // Nothing ticks it, and its card says why.
        assert!(finding.clean.is_none() && finding.reason.is_some());
        let path = finding.path.strip_prefix(&engine.home.path);
        let place = match path {
            Ok(path) => path.display().to_string(),
            Err(_) => finding.entry.what.clone(),
        };
        (finding.entry.name.clone(), place, kept.command.clone())
    });
    rows.collect()
}

fn row(name: &str, place: &str, command: Option<&str>) -> (String, String, Option<String>) {
    (name.into(), place.into(), command.map(str::to_owned))
}

#[test]
fn what_apps_keep_has_one_row_for_each_app() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .with_apps()
        // Two parts of one folder, and one that is too small.
        .file("me/.rustup/toolchains/stable/a", 9 * MB, now)
        .file("me/.rustup/downloads/a", 2 * MB, now)
        .file("me/.config/small/a", MB / 2, now)
        // The user's own, the system, and apps themselves.
        .file("me/Games/a", 5 * MB, now)
        .file("usr/lib/a", 5 * MB, now)
        .file("me/.local/share/flatpak/repo/a", 5 * MB, now)
        .file("me/.local/share/Trash/files/a", 5 * MB, now)
        .file("me/.var/app/org.example.Clock/data/b", 4 * MB, now);
    let expected = [
        row(".rustup", ".rustup", None),
        row(
            "Slack",
            "What Slack keeps in ~/.cache/slack and ~/.config/Slack",
            Some("purgd remove slack"),
        ),
        row(
            "Clock",
            ".var/app/org.example.Clock",
            Some("purgd remove clock"),
        ),
    ];
    assert_eq!(kept(&engine(&fixture)), expected);
}

/// Two that could be meant are never one row, and without a way to become root there is no command.
#[test]
fn an_app_is_only_named_if_that_is_certain() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .with_package("slack-desktop", "", &["/usr/bin/slack"])
        .with_entry("slack", "Name=Slack\nExec=/usr/bin/slack")
        .file("me/.config/slack/a", 3 * MB, now);
    let one = [row("Slack", ".config/slack", None)];
    assert_eq!(kept(&engine(&fixture)), one);
    // Another program with that name.
    let fixture = fixture.text("me/.local/bin/slack", "");
    let two = [row("slack", ".config/slack", None)];
    assert_eq!(kept(&engine(&fixture)), two);
}

/// Safety rule 6.
#[test]
fn private_places_are_only_a_size() {
    let fixture = files(&[
        (".config/google-chrome/Default/Login Data", 4 * MB),
        (".ssh/id_secret", 3 * MB),
        (".local/share/keyrings/login", 2 * MB),
    ]);
    let expected = [
        row("google-chrome", ".config/google-chrome", None),
        row("SSH keys", ".ssh", None),
        row("Keyrings", ".local/share/keyrings", None),
    ];
    assert_eq!(kept(&engine(&fixture)), expected);
}
