//! Versions that Codex and VS Code replaced, by what they wrote down themselves.

mod common;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use common::{engine, home, moved, write, write_rules};
use purgd_core::engine::{Engine, Found, Group};
use purgd_core::platform::{OpenFiles, PlatformError};
use purgd_fixtures::{Fixture, Running};

const CODEX: &str = "me/.codex/packages/app-server-daemon";
const VS_CODE: &str = "me/.vscode/extensions";

fn nothing_runs() -> Result<OpenFiles, PlatformError> {
    Ok(OpenFiles::default())
}

fn vs_code_runs() -> Result<OpenFiles, PlatformError> {
    let mut open = OpenFiles::default();
    open.in_use.insert((0, 0), ["code".into()].into());
    Ok(open)
}

/// It can't be looked into.
fn hidden_vs_code_runs() -> Result<OpenFiles, PlatformError> {
    let mut open = OpenFiles::default();
    open.unchecked.insert("code".into());
    Ok(open)
}

fn alone(fixture: &Fixture) -> Engine {
    let mut engine = engine(fixture);
    engine.open_files = nothing_runs;
    engine
}

fn scan(engine: &Engine) -> Found<'_> {
    let found = engine.scan(&|_| {}).unwrap();
    found.save(&found.report()).unwrap();
    found
}

fn is_version(path: &Path) -> bool {
    let folder = path.parent().unwrap();
    folder.ends_with("releases") || folder.ends_with("extensions")
}

/// The folders of the versions in this group.
fn versions_in(found: &Found, group: Group) -> BTreeSet<String> {
    let report = found.report();
    let paths = report.in_group(group).into_iter();
    let paths = paths.map(|i| report.items[i].finding.path.clone());
    let names = paths.filter(|path| is_version(path));
    let names = names.map(|path| path.file_name().unwrap().to_str().unwrap().to_owned());
    names.collect()
}

fn offered(fixture: &Fixture) -> BTreeSet<String> {
    let engine = alone(fixture);
    let found = scan(&engine);
    assert!(versions_in(&found, Group::Review).is_empty());
    versions_in(&found, Group::Safe)
}

fn safe(found: &Found) -> HashSet<usize> {
    found.report().in_group(Group::Safe).into_iter().collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

// ---- Codex ----

fn codex_with(versions: &[&str]) -> Fixture {
    let fixture = versions.iter().fold(Fixture::new(), |fixture, version| {
        let place = format!("{CODEX}/releases/{version}-linux");
        fixture.file(&format!("{place}/bin/codex"), 2_000_000, SystemTime::now())
    });
    for version in versions {
        let text = format!(r#"{{"version": "{version}", "target": "linux"}}"#);
        write(&release(&fixture, version).join("codex-package.json"), text);
    }
    let last = versions.last().unwrap();
    symlink(release(&fixture, last), root(&fixture).join("current")).unwrap();
    fixture
}

fn root(fixture: &Fixture) -> PathBuf {
    fixture.root().join(CODEX)
}

fn release(fixture: &Fixture, version: &str) -> PathBuf {
    root(fixture).join(format!("releases/{version}-linux"))
}

/// Device, number and time of `current`, as Codex writes them down.
fn link_of(fixture: &Fixture) -> String {
    let link = fs::symlink_metadata(root(fixture).join("current")).unwrap();
    let (time, rest) = (link.ctime(), link.ctime_nsec());
    format!("{} {} {time}.{rest:09}", link.dev(), link.ino())
}

fn write_history(fixture: &Fixture, text: &str) {
    write(&root(fixture).join("selection-history"), text);
}

/// 1.3.0 is the one in use, and 1.2.0 was the one before it.
fn codex() -> Fixture {
    let fixture = codex_with(&["1.0.0", "1.1.0", "1.2.0", "1.3.0"]);
    let link = link_of(&fixture);
    write_history(&fixture, &format!("1.3.0-linux\n1.2.0-linux\n{link}\n"));
    fixture
}

#[test]
fn codex_keeps_the_current_one_and_the_one_before() {
    assert_eq!(offered(&codex()), set(&["1.0.0-linux", "1.1.0-linux"]));
    // Also after going back to an older one.
    let fixture = codex_with(&["1.0.0", "1.3.0", "1.1.0"]);
    let link = link_of(&fixture);
    write_history(&fixture, &format!("1.1.0-linux\n1.3.0-linux\n{link}\n"));
    assert_eq!(offered(&fixture), set(&["1.0.0-linux"]));
}

#[test]
fn codex_offers_none_without_a_history_of_this_link() {
    let fixture = codex();
    let link = link_of(&fixture);
    let (id, nanoseconds) = link.split_once('.').unwrap();
    let (place, seconds) = id.rsplit_once(' ').unwrap();
    let other_time = seconds.parse::<i64>().unwrap() - 1;
    for history in [
        String::new(),
        "1.3.0-linux\n1.2.0-linux\n".into(),
        format!("1.2.0-linux\n1.1.0-linux\n{link}\n"),
        format!("1.3.0-linux\n../1.2.0-linux\n{link}\n"),
        format!("1.3.0-linux\n1.2.0-linux\n{place} {other_time}.{nanoseconds}\n"),
        format!("1.3.0-linux\n1.2.0-linux\n0 0 {seconds}.{nanoseconds}\n"),
        format!("1.3.0-linux\n1.2.0-linux\n{link}\nmore\n"),
    ] {
        write_history(&fixture, &history);
        assert!(offered(&fixture).is_empty(), "{history}");
    }
    // Some versions of `stat` round it.
    write_history(
        &fixture,
        &format!("1.3.0-linux\n1.2.0-linux\n{id}.000000000\n"),
    );
    assert_eq!(offered(&fixture).len(), 2);
    fs::remove_file(root(&fixture).join("selection-history")).unwrap();
    assert!(offered(&fixture).is_empty());
}

#[test]
fn codex_offers_none_if_the_current_one_is_somewhere_else() {
    let fixture = codex();
    let current = root(&fixture).join("current");
    let other = root(&fixture).join("other/1.3.0-linux");
    fs::create_dir_all(&other).unwrap();
    for target in [other, root(&fixture).join("releases/gone")] {
        fs::remove_file(&current).unwrap();
        symlink(target, &current).unwrap();
        let link = link_of(&fixture);
        write_history(&fixture, &format!("1.3.0-linux\n1.2.0-linux\n{link}\n"));
        assert!(offered(&fixture).is_empty());
    }
}

#[test]
fn codex_offers_none_while_it_moves_its_versions() {
    let fixture = codex();
    symlink("gone", root(&fixture).join(".migration-current")).unwrap();
    assert!(offered(&fixture).is_empty());
}

#[test]
fn only_real_releases_of_codex_count() {
    let fixture = codex();
    let releases = root(&fixture).join("releases");
    // Not named after its version, as someone made a copy.
    let copy = releases.join("my-copy");
    fs::rename(release(&fixture, "1.0.0"), &copy).unwrap();
    // A link to one.
    symlink(&copy, release(&fixture, "1.0.0")).unwrap();
    // Without its own file.
    fs::remove_file(release(&fixture, "1.1.0").join("codex-package.json")).unwrap();
    assert!(offered(&fixture).is_empty());
}

#[test]
fn a_codex_that_runs_stays() {
    let fixture = codex();
    let running = Running::holding(&release(&fixture, "1.0.0").join("bin/codex"));
    let engine = engine(&fixture);
    let found = scan(&engine);
    let report = found.report();
    let in_use = report.in_use().into_iter();
    let in_use = in_use.map(|i| report.items[i].finding.path.clone());
    assert!(
        in_use
            .collect::<Vec<_>>()
            .contains(&release(&fixture, "1.0.0"))
    );
    let plan = found.plan(&safe(&found), false).unwrap();
    assert_eq!(moved(&engine, &plan), [release(&fixture, "1.1.0")]);
    drop(running);
}

#[test]
fn codex_is_asked_again_right_before_the_move() {
    let fixture = codex();
    let engine = alone(&fixture);
    let found = scan(&engine);
    let plan = found.plan(&safe(&found), false).unwrap();
    assert_eq!(plan.ready().count(), 2);
    // The user went back to 1.0.0.
    let current = root(&fixture).join("current");
    fs::remove_file(&current).unwrap();
    symlink(release(&fixture, "1.0.0"), current).unwrap();
    let link = link_of(&fixture);
    write_history(&fixture, &format!("1.0.0-linux\n1.3.0-linux\n{link}\n"));
    assert_eq!(moved(&engine, &plan), [release(&fixture, "1.1.0")]);
}

// ---- VS Code ----

fn extension(version: &str) -> String {
    format!("ann.tool-{version}")
}

/// What VS Code writes about an extension that it needs.
fn listed(id: &str, version: &str) -> String {
    let folder = format!("{}-{version}", id.to_lowercase());
    format!(
        r#"{{"identifier": {{"id": "{id}"}}, "version": "{version}",
        "location": {{"$mid": 1, "path": "/x/{folder}", "scheme": "file"}},
        "relativeLocation": "{folder}"}}"#
    )
}

fn write_package(fixture: &Fixture, version: &str, metadata: &str) {
    let place = fixture.root().join(VS_CODE).join(extension(version));
    let text =
        format!(r#"{{"publisher": "Ann", "name": "tool", "version": "{version}"{metadata}}}"#);
    write(&place.join("package.json"), text);
}

/// 1.0.0 and 1.1.0 were replaced by 1.2.0.
fn vs_code() -> Fixture {
    let versions = ["1.0.0", "1.1.0", "1.2.0"];
    let fixture = versions.iter().fold(Fixture::new(), |fixture, version| {
        let file = format!("{VS_CODE}/{}/main.js", extension(version));
        fixture.file(&file, 2_000_000, SystemTime::now())
    });
    for version in versions {
        write_package(&fixture, version, INSTALLED);
    }
    write_in(
        &fixture,
        ".obsolete",
        r#"{"ann.tool-1.0.0": true, "ann.tool-1.1.0": true}"#,
    );
    let list = listed("Ann.tool", "1.2.0");
    write_in(&fixture, "extensions.json", &format!("[{list}]"));
    fixture
}

const INSTALLED: &str = r#", "__metadata": {"installedTimestamp": 1795523001706}"#;

fn write_in(fixture: &Fixture, file: &str, text: &str) {
    write(&fixture.root().join(VS_CODE).join(file), text);
}

fn profile(fixture: &Fixture, name: &str) -> PathBuf {
    let profiles = home(fixture).join(".config/Code/User/profiles");
    profiles.join(name).join("extensions.json")
}

#[test]
fn what_vs_code_replaced_is_safe() {
    assert_eq!(
        offered(&vs_code()),
        set(&["ann.tool-1.0.0", "ann.tool-1.1.0"])
    );
}

#[test]
fn only_what_vs_code_marked_counts() {
    let fixture = vs_code();
    write_in(
        &fixture,
        ".obsolete",
        r#"{"ann.tool-1.0.0": true, "ann.tool-1.1.0": false}"#,
    );
    assert_eq!(offered(&fixture), set(&["ann.tool-1.0.0"]));
    fs::remove_file(fixture.root().join(VS_CODE).join(".obsolete")).unwrap();
    assert!(offered(&fixture).is_empty());
}

#[test]
fn what_a_list_names_stays_although_it_is_marked() {
    let fixture = vs_code();
    let both = [listed("ann.tool", "1.1.0"), listed("ann.tool", "1.2.0")];
    write_in(
        &fixture,
        "extensions.json",
        &format!("[{}]", both.join(",")),
    );
    assert_eq!(offered(&fixture), set(&["ann.tool-1.0.0"]));
    for name in ["-3a5b", "builtin/agents"] {
        let fixture = vs_code();
        let list = format!("[{}]", listed("ann.tool", "1.0.0"));
        write(&profile(&fixture, name), list);
        assert_eq!(offered(&fixture), set(&["ann.tool-1.1.0"]), "{name}");
    }
}

#[test]
fn what_the_user_removed_is_not_offered() {
    let fixture = vs_code();
    let other = listed("ann.other", "1.2.0");
    write_in(&fixture, "extensions.json", &format!("[{other}]"));
    assert!(offered(&fixture).is_empty());
}

#[test]
fn vs_code_offers_none_if_a_file_is_not_clear() {
    let broken = ["", "[", "{}", r#"[{"version": "1.0.0"}]"#];
    for text in broken {
        for file in [".obsolete", "extensions.json"] {
            let fixture = vs_code();
            // An empty object is a right `.obsolete`, which marks nothing.
            write_in(&fixture, file, text);
            assert!(offered(&fixture).is_empty(), "{file}: {text}");
        }
        for name in ["-3a5b", "builtin/agents"] {
            let fixture = vs_code();
            write(&profile(&fixture, name), text);
            assert!(offered(&fixture).is_empty(), "{name}: {text}");
        }
    }
    // A profile without its own list uses the one in the folder.
    let fixture = vs_code();
    fs::create_dir_all(profile(&fixture, "-3a5b").parent().unwrap()).unwrap();
    assert_eq!(offered(&fixture).len(), 2);
    // Can't be read, as it is a folder.
    fs::create_dir_all(profile(&fixture, "-3a5b")).unwrap();
    assert!(offered(&fixture).is_empty());
}

#[test]
fn only_what_vs_code_installed_itself_counts() {
    let fixture = vs_code();
    for metadata in ["", r#", "__metadata": {}"#] {
        write_package(&fixture, "1.0.0", metadata);
        assert_eq!(offered(&fixture), set(&["ann.tool-1.1.0"]));
    }
    // Another one than the name of the folder says.
    let place = fixture.root().join(VS_CODE).join(extension("1.1.0"));
    let text = format!(r#"{{"publisher": "ann", "name": "tool", "version": "1.0.0"{INSTALLED}}}"#);
    write(&place.join("package.json"), text);
    assert!(offered(&fixture).is_empty());
}

#[test]
fn nothing_goes_while_vs_code_runs() {
    for runs in [vs_code_runs, hidden_vs_code_runs] {
        let fixture = vs_code();
        let mut engine = alone(&fixture);
        let found = scan(&engine);
        let plan = found.plan(&safe(&found), false).unwrap();
        assert_eq!(plan.ready().count(), 2);
        // It started since the scan.
        engine.open_files = runs;
        assert!(moved(&engine, &plan).is_empty());
        let saved = engine.saved(None).unwrap().unwrap();
        assert_eq!(saved.plan(&safe(&saved), false).unwrap().ready().count(), 0);
        let found = scan(&engine);
        assert!(safe(&found).is_empty());
        assert_eq!(found.report().in_use().len(), 3);
    }
}

#[test]
fn vs_code_is_asked_again_right_before_the_move() {
    let fixture = vs_code();
    let engine = alone(&fixture);
    let found = scan(&engine);
    let plan = found.plan(&safe(&found), false).unwrap();
    write(
        &profile(&fixture, "-3a5b"),
        format!("[{}]", listed("ann.tool", "1.0.0")),
    );
    let folder = fixture.root().join(VS_CODE);
    assert_eq!(moved(&engine, &plan), [folder.join("ann.tool-1.1.0")]);
}

#[test]
fn a_rule_of_the_user_counts() {
    let fixture = vs_code();
    let rule = "[[entry]]\npath = '~/.vscode/extensions/ann.tool-1.0.0'\n";
    for text in ["protect = true\n", "name = 'Mine'\nverdict = 'review'\n"] {
        write_rules(&fixture, &format!("{rule}{text}"));
        let found = alone(&fixture);
        let found = scan(&found);
        let safe = versions_in(&found, Group::Safe);
        assert_eq!(safe, set(&["ann.tool-1.1.0"]), "{text}");
        let report = found.report();
        let names = report.items.iter().map(|item| &*item.finding.entry.name);
        assert!(
            !names.collect::<Vec<_>>().contains(&"Ann.tool 1.0.0"),
            "{text}"
        );
    }
}

#[test]
fn vscodium_and_code_oss_share_a_folder() {
    for app in ["VSCodium", "Code - OSS"] {
        let fixture = vs_code();
        let home = home(&fixture);
        fs::rename(home.join(".vscode"), home.join(".vscode-oss")).unwrap();
        assert_eq!(offered(&fixture).len(), 2);
        let profile = home.join(format!(".config/{app}/User/profiles/a/extensions.json"));
        write(&profile, format!("[{}]", listed("ann.tool", "1.0.0")));
        assert_eq!(offered(&fixture), set(&["ann.tool-1.1.0"]), "{app}");
    }
}
