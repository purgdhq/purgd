//! What a list shows: items, and rows with others inside.

mod common;

use std::path::Path;
use std::time::SystemTime;

use common::{MB, engine, home};
use purgd_core::engine::{Around, Found, Holds, Report, Row};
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
    let rest = found.rest(report, &rows);
    rows.extend(
        [found.in_use(report), found.duplicates(report), rest]
            .into_iter()
            .flatten(),
    );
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
    });
    let mut names: Vec<_> = names.collect();
    names.sort_unstable();
    names
}

fn bytes(rows: &[Row], report: &Report) -> u64 {
    let sizes = rows.iter().map(|row| match row {
        Row::Item(item) => report.items[*item].finding.freed,
        Row::Around(all) => all.finding.freed,
        Row::Best(_) | Row::Shared(_) => 0,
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
    let shown: Vec<_> = names(&rows, &report)
        .into_iter()
        .filter(|name| *name != "The rest")
        .collect();
    assert_eq!(shown, expected);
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
        // Nothing counts twice or is missing.
        let unseen = report.scanned_bytes - bytes(&rows, &report);
        assert_eq!(
            unseen,
            report.no_row_bytes().filter(|rest| *rest < MB).unwrap_or(0)
        );
    }
}

/// Nobody can close the desktop, so what it uses is only in the number of the rest.
#[test]
fn what_the_desktop_uses_has_no_row() {
    let desktop = ".cache/mesa_shader_cache/a";
    let fixture = files(&[(desktop, 3 * MB), (".cache/pip/a", 2 * MB)]);
    let engine = engine(&fixture);
    let show = || {
        let found = engine.scan(&|_| {}).unwrap();
        let report = found.report();
        let rows = rows(&found, &report);
        let names = names(&rows, &report).join(", ");
        // The rest is what tells whether it is counted at all.
        (names, report.scanned_bytes - bytes(&rows, &report))
    };
    assert_eq!(show().0, "Graphics cache, pip cache");
    let paths = [desktop, ".cache/pip/a"].map(|path| home(&fixture).join(path));
    let _programs = paths.each_ref().map(|path| Running::holding(path));
    assert_eq!(show(), ("In use, The rest".to_owned(), 0));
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
