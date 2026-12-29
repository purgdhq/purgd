mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::{disk, walk};
use purgd_core::assess::{About, Assessment, Finding, Rows, Source, assess};
use purgd_core::catalog::{Catalog, Clean, Verdict};
use purgd_core::platform::{Family, Home, OpenFiles};
use purgd_core::walker::{LARGE_FILE, Scan};
use purgd_fixtures::Fixture;

fn days_ago(days: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60)
}

/// Files of 5000 bytes, last changed 100 days ago, in a home folder.
fn home_with(files: &str) -> Fixture {
    let files = files.split_whitespace();
    files.fold(Fixture::new(), |fixture, file| {
        fixture.file(&format!("me/{file}"), 5000, days_ago(100))
    })
}

fn scan(fixture: &Fixture) -> Scan {
    let home = Home::new(fixture.root().join("me"));
    walk(&[fixture.root()], &[home], &[])
}

fn catalog(fixture: &Fixture, rules: &str) -> Catalog {
    let home = Home::new(fixture.root().join("me"));
    let mut catalog = Catalog::new(&home, Family::Apt);
    let path = fixture.outside().join("rules.toml");
    fs::write(&path, rules).unwrap();
    catalog.load_rules(&path);
    let error = catalog.rules_error();
    assert!(error.is_none(), "{error:?}");
    catalog
}

fn rule(path: &str, rest: &str) -> String {
    format!("[[entry]]\npath = \"{path}\"\n{rest}\n")
}

/// Also checks that every byte is in one finding at most.
fn list<'f>(scan: &Scan, findings: &'f [Finding]) -> Vec<(&'f str, Verdict, Source)> {
    let home = scan.path(0).join("me");
    let outermost = findings.iter().filter(|f| f.outer.is_none());
    let whole = outermost.map(|finding| match finding.about {
        Some(About::Folder(folder)) => scan.folders[folder as usize].totals.disk,
        Some(About::File(file)) => scan.large_files[file].disk,
        None => 0,
    });
    let each: u64 = findings.iter().map(|finding| finding.freed).sum();
    assert_eq!(each, whole.sum::<u64>());
    for finding in findings {
        let stays = matches!(finding.verdict, Verdict::Keep | Verdict::Protected);
        let is_explained = finding.reason.is_some();
        let result = (finding.clean.is_none(), stays && is_explained);
        assert_eq!(result, (stays || is_explained, false), "{finding:?}");
    }
    let list = findings.iter().map(|f| {
        let path = f.path.strip_prefix(&home).unwrap().to_str().unwrap();
        (path, f.verdict, f.source)
    });
    let mut list: Vec<_> = list.collect();
    list.sort_by_key(|(path, ..)| *path);
    list
}

fn find<'f, 'a>(findings: &'f [Finding<'a>], path: PathBuf) -> &'f Finding<'a> {
    let mut findings = findings.iter();
    findings
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("no finding for {path:?}"))
}

/// The space of a folder with everything inside.
fn whole(path: &Path) -> u64 {
    let inside = fs::read_dir(path).into_iter().flatten();
    let inside = inside.map(|entry| whole(&entry.unwrap().path()));
    disk(path) + inside.sum::<u64>()
}

#[test]
fn known_folders_are_findings_and_unknown_ones_are_not() {
    let fixture = home_with(
        ".cache/pip/a/b .cache/unknown/a work/notes \
         .claude/projects/a .ssh/keys/id .config/chromium/p/key Documents/app/target/a",
    )
    // A sensitive folder that only the walker can recognise.
    .file("disk/mozilla/key", 5000, days_ago(1))
    .symlink("me/.var/app/x/config", "../../../../disk");
    let scan = scan(&fixture);
    let catalog = catalog(&fixture, "");
    let Assessment { mut findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    let moved = fixture.root().join("disk/mozilla");
    let moved = findings.iter().position(|f| f.path == moved);
    let moved = findings.swap_remove(moved.unwrap());
    assert_eq!(moved.verdict, Verdict::Protected);

    use {Source::BuiltIn, Verdict::*};
    let expected = [
        (".cache/pip", Safe),
        (".claude", Keep),
        (".claude/projects", Review),
        (".config/chromium", Protected),
        (".ssh", Protected),
        ("Documents", Protected),
    ];
    let expected = expected.map(|(path, verdict)| (path, verdict, BuiltIn));
    assert_eq!(list(&scan, &findings), expected);
    // The inner one is not counted in the outer one.
    let home = fixture.root().join("me");
    let outer = find(&findings, home.join(".claude"));
    let inner = find(&findings, home.join(".claude/projects"));
    assert_eq!(inner.freed, whole(&inner.path));
    assert_eq!(outer.freed, whole(&outer.path) - whole(&inner.path));
    assert_eq!(findings[inner.outer.unwrap()].path, outer.path);
}

#[test]
fn build_output_belongs_to_the_innermost_project() {
    let fixture = home_with(
        "rust/Cargo.toml rust/target/debug/a rust/src/target/a rust/src/node_modules/a \
         web/package.json web/node_modules/dep/package.json web/node_modules/dep/node_modules/a \
         web/packages/ui/package.json web/packages/ui/node_modules/a web/packages/ui/.next/a \
         web/packages/target/a py/pyproject.toml py/.venv/pyvenv.cfg py/.tox/py3/pyvenv.cfg py/__pycache__/a py/build/a \
         go/go.mod go/target/a \
         .nvm/node/lib/node_modules/npm/package.json .nvm/node/lib/node_modules/npm/node_modules/a \
         node/lib/node_modules/npm/package.json node/lib/node_modules/npm/node_modules/a \
         .local/share/app/package.json .local/share/app/node_modules/a \
         Documents/rust/Cargo.toml Documents/rust/target/a kept/Cargo.toml kept/target/a \
         .password-store/x/Cargo.toml .password-store/x/target/a",
    )
    // Not in the home, so not a project of this user.
    .file("srv/Cargo.toml", 1, days_ago(1))
    .dir("srv/target");
    let scan = scan(&fixture);
    let catalog = catalog(&fixture, &rule("~/kept", "protect = true"));
    let Assessment { findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    let builds = list(&scan, &findings)
        .into_iter()
        .filter(|f| f.2 == Source::Build);
    let builds: Vec<_> = builds.map(|(path, verdict, _)| (path, verdict)).collect();
    use Verdict::Review;
    let expected = [
        ("py/.tox", Review),
        ("py/.venv", Review),
        ("py/__pycache__", Review),
        ("rust/target", Review),
        ("web/node_modules", Review),
        ("web/packages/ui/.next", Review),
        ("web/packages/ui/node_modules", Review),
    ];
    assert_eq!(builds, expected);
    let target = find(&findings, fixture.root().join("me/rust/target"));
    assert_eq!(target.clean, Some(Clean::Trash));
    assert!(target.entry.comes_back && target.entry.condition.is_some());
}

/// The scan takes its markers from the catalog, so a new one works right away.
#[test]
fn every_build_folder_in_the_catalog_is_found() {
    let file: toml::Table = include_str!("../catalog.toml").parse().unwrap();
    for build in file["build"].as_array().unwrap() {
        let marker = build["marker"].as_str().unwrap();
        for folder in build["folders"].as_array().unwrap() {
            let folder = folder.as_str().unwrap();
            let fixture = home_with(&format!("p/{marker} p/{folder}/a").replace("/./", "/"));
            let (scan, catalog) = (scan(&fixture), catalog(&fixture, ""));
            let Assessment { findings, .. } =
                assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
            assert_eq!(findings.len(), 1, "{marker} {folder}");
            let entry = &build["entry"];
            let name = entry["name"].as_str().unwrap();
            assert_eq!(findings[0].entry.name, name, "{marker} {folder}");
            let is_environment = matches!(folder, "." | ".venv" | ".tox");
            assert_eq!(findings[0].verdict, Verdict::Review, "{folder}");
            assert_eq!(entry.get("condition").is_none(), is_environment, "{folder}");
        }
    }
}

#[test]
fn rules_only_count_while_their_conditions_hold() {
    let fixture = home_with("old/a new/a small/a large/a .cache/uv/a Downloads/a both/a")
        .file("me/new/b", 5000, days_ago(10))
        .file("me/large/b", 2_000_000, days_ago(100))
        .file("me/Downloads/disk.iso", LARGE_FILE, days_ago(100));
    // A folder changes when something is put in it.
    for folder in ["old", "new", "small", "large", ".cache/uv", "both"] {
        let folder = fs::File::open(fixture.root().join("me").join(folder)).unwrap();
        folder.set_modified(days_ago(100)).unwrap();
    }
    let rules = [
        rule("~/old", "verdict = 'safe'\nolder-than-days = 90"),
        rule("~/new", "verdict = 'safe'\nolder-than-days = 90"),
        rule("~/small", "verdict = 'safe'\nlarger-than = '1 MB'"),
        rule("~/large", "verdict = 'safe'\nlarger-than = '1 MB'"),
        rule(
            "~/both",
            "verdict = 'safe'\nlarger-than = '1 MB'\nolder-than-days = 90",
        ),
        rule("~/.cache/uv", "verdict = 'review'\nolder-than-days = 200"),
        rule(
            "~/Downloads/*.iso",
            "verdict = 'safe'\nolder-than-days = 90",
        ),
    ];
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, &rules.concat()));
    let Assessment { findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    use {Source::*, Verdict::*};
    let expected = [
        // The next match counts instead.
        (".cache/uv", SafeIf, BuiltIn),
        ("Downloads", Review, BuiltIn),
        ("Downloads/disk.iso", Safe, UserRule),
        ("large", Safe, UserRule),
        ("old", Safe, UserRule),
    ];
    assert_eq!(list(&scan, &findings), expected);
    let iso = find(&findings, fixture.root().join("me/Downloads/disk.iso"));
    assert!(iso.freed >= LARGE_FILE);
}

#[test]
fn a_folder_with_something_that_stays_is_not_cleaned_as_a_whole() {
    let files = "go/pkg/mod/mine/a .cache/pip/a .cargo/registry/kept/a rust/Cargo.toml \
        rust/target/keep/a .npm/_cacache/a .npm/_npx/a";
    let fixture = home_with(files);
    let rules = [
        rule("~/go/pkg/mod/mine", "protect = true"),
        rule("~/.cargo/registry/kept", "verdict = 'keep'"),
        rule("~/rust/target/keep", "protect = true"),
        // Not in the scan: it could be a small file.
        rule("~/.npm/_cacache/note", "protect = true\nname = 'My note'"),
        rule("~/.npm/_npx/note", "verdict = 'keep'"),
    ];
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, &rules.concat()));
    let Assessment { findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    list(&scan, &findings);
    for (path, reason) in [
        ("go/pkg/mod", "me/go/pkg/mod/mine"),
        (".cargo/registry", "me/.cargo/registry/kept"),
        ("rust/target", "me/rust/target/keep"),
        (".npm/_cacache", "My note"),
        (".npm/_npx", "Your rule on line 14"),
    ] {
        let finding = find(&findings, fixture.root().join("me").join(path));
        let result = (finding.verdict, finding.clean);
        assert_eq!(result, (Verdict::Review, None), "{path}");
        let given = finding.reason.as_ref().unwrap();
        assert!(given.ends_with(reason), "{finding:?}");
    }
    let pip = find(&findings, fixture.root().join("me/.cache/pip"));
    assert_eq!(pip.clean, Some(Clean::Trash));
}

#[test]
fn a_program_working_inside_uses_all_findings_around_it() {
    let fixture = home_with("go/pkg/mod/a/b/c go/pkg/mod/mine/x .cache/pip/a");
    let rules = rule("~/go/pkg/mod/a", "verdict = 'safe'");
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, &rules));
    let home = fixture.root().join("me");
    let mut folders = (0..).zip(&scan.folders);
    let (_, folder) = folders
        .find(|(i, _)| scan.path(*i) == home.join("go/pkg/mod/a/b"))
        .unwrap();
    let mut open = OpenFiles::default();
    let programs = BTreeSet::from(["bash".to_owned()]);
    open.in_use.insert(folder.id, programs.clone());
    let Assessment { findings, .. } = assess(&Rows::default(), &scan, &catalog, &open);
    assert_eq!(find(&findings, home.join("go/pkg/mod/a")).in_use, programs);
    assert_eq!(find(&findings, home.join("go/pkg/mod")).in_use, programs);
    assert!(find(&findings, home.join(".cache/pip")).in_use.is_empty());
}

#[test]
fn environments_are_found_anywhere_in_the_home() {
    let fixture = home_with(
        ".virtualenvs/x/pyvenv.cfg code/env/pyvenv.cfg code/env/lib/venv/pyvenv.cfg \
         rust/Cargo.toml rust/target/env/pyvenv.cfg rust/target/package/Cargo.toml \
         rust/target/package/target/a .local/share/pipx/venvs/tool/pyvenv.cfg \
         .ssh/env/pyvenv.cfg Documents/env/pyvenv.cfg",
    )
    .file("srv/env/pyvenv.cfg", 1, days_ago(1));
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, ""));
    let Assessment { findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    use {Source::*, Verdict::*};
    let expected = [
        (".local/share/pipx", Keep, BuiltIn),
        (".ssh", Protected, BuiltIn),
        (".virtualenvs/x", Review, Build),
        ("Documents", Protected, BuiltIn),
        ("code/env", Review, Build),
        ("rust/target", Review, Build),
    ];
    assert_eq!(list(&scan, &findings), expected);
}

#[test]
fn files_with_names_elsewhere_may_not_free_space() {
    let fixture = home_with(
        ".cache/uv/shared .cache/uv/alone .cache/uv/twice \
         rust/Cargo.toml rust/target/deps/app .cache/pip/a .npm/_npx/mine/a .npm/_npx/b",
    )
    .hardlink("me/.local/share/uv/tools/x/shared", "me/.cache/uv/shared")
    .hardlink("me/.cache/uv/again/twice", "me/.cache/uv/twice")
    .hardlink("me/rust/target/app", "me/rust/target/deps/app")
    // A name that is not in the scan.
    .hardlink("me/.cache/pip/b", "me/.cache/pip/a");
    let home = fixture.root().join("me");
    fs::hard_link(home.join(".cache/pip/a"), fixture.outside().join("a")).unwrap();
    // One name in a finding inside, which may stay when the outer one goes.
    fs::hard_link(home.join(".npm/_npx/b"), home.join(".npm/_npx/mine/b")).unwrap();
    let fixture = fixture
        .file("me/Downloads/big.iso", LARGE_FILE, days_ago(1))
        .hardlink("me/work/big.iso", "me/Downloads/big.iso")
        .dir("me/work/empty");
    let rules = rule("~/.npm/_npx/mine", "verdict = 'review'")
        + &rule("~/Downloads/*.iso", "verdict = 'safe'");
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, &rules));
    let found = assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    let at = |path: &str| {
        let mut findings = found.findings.iter();
        findings.position(|f| f.path == home.join(path)).unwrap()
    };
    let file = whole(&home.join(".cache/uv/alone"));
    let iso = whole(&home.join("Downloads/big.iso"));
    let folders = |count: u64| count * whole(&home.join("work/empty"));
    for (path, freed, shared) in [
        (".cache/uv", folders(2) + 2 * file, file),
        (".local/share/uv/tools", folders(2), file),
        ("rust/target", folders(2) + file, 0),
        (".cache/pip", folders(1), file),
        (".npm/_npx", folders(1), file),
        (".npm/_npx/mine", folders(1) + file, file),
        ("Downloads", folders(1), 0),
        ("Downloads/big.iso", 0, iso),
    ] {
        let finding = &found.findings[at(path)];
        let result = (finding.freed, finding.shared);
        assert_eq!(result, (freed, shared), "{path}");
        assert_eq!(found.freed([at(path)]), freed, "{path}");
    }
    // Together they free what they share, but only once.
    let (cache, tools) = (at(".cache/uv"), at(".local/share/uv/tools"));
    assert_eq!(found.freed([cache, tools, tools]), folders(4) + 3 * file);
    let npx = [at(".npm/_npx"), at(".npm/_npx/mine")];
    assert_eq!(found.freed(npx), folders(2) + 2 * file);
    // The other name is in no finding, or was not found.
    let all = 0..found.findings.len();
    let each: u64 = found.findings.iter().map(|finding| finding.freed).sum();
    assert_eq!(found.freed(all), each + 2 * file);
    assert_eq!(found.shared_with(cache), [Some(tools)]);
    assert_eq!(found.shared_with(at(".cache/pip")), [None]);
}

#[test]
fn a_size_is_incomplete_if_something_inside_could_not_be_read() {
    let fixture = home_with(".cache/pip/a .cargo/registry/kept/a .claude/projects/x/a .ssh/a")
        .unreadable_dir("me/.claude/projects/locked")
        .unreadable_dir("me/.ssh/locked")
        .unreadable_dir("me/work");
    let (scan, catalog) = (scan(&fixture), catalog(&fixture, ""));
    let Assessment { findings, .. } =
        assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
    for (path, is_incomplete) in [
        (".claude/projects", true),
        (".claude", true),
        (".ssh", true),
        (".cache/pip", false),
        (".cargo/registry", false),
    ] {
        let finding = find(&findings, fixture.root().join("me").join(path));
        assert_eq!(finding.size_incomplete, is_incomplete, "{path}");
    }
}

#[test]
fn a_large_file_with_a_name_in_a_sensitive_folder_counts_once() {
    // It counts under the smallest path: once the sensitive one, once the other.
    for folder in ["Downloads", ".cache/uv"] {
        let fixture = Fixture::new()
            .file("me/.config/chromium/big", LARGE_FILE, days_ago(1))
            .hardlink(&format!("me/{folder}/big.iso"), "me/.config/chromium/big");
        let rules = rule(&format!("~/{folder}/*.iso"), "verdict = 'safe'");
        let (scan, catalog) = (scan(&fixture), catalog(&fixture, &rules));
        let found = assess(&Rows::default(), &scan, &catalog, &OpenFiles::default());
        let home = fixture.root().join("me");
        let own = |path: &str| fs::metadata(home.join(path)).unwrap().blocks() * 512;
        let sizes = [folder, ".config/chromium"].map(|path| {
            let freed = find(&found.findings, home.join(path)).freed;
            assert_eq!(freed, own(path), "{path}");
            freed
        });
        // Both names together free it.
        let both = found.freed(0..found.findings.len());
        let file = own(".config/chromium/big");
        assert_eq!(both, sizes.iter().sum::<u64>() + file, "{folder}");
    }
}
