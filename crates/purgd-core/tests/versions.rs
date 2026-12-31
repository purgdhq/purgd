//! Older versions of tools that nothing names.

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use common::{engine, home, moved, write, write_rules};
use purgd_core::engine::{Engine, Found, Group};
use purgd_fixtures::Fixture;

const NODE: &str = "me/.nvm/versions/node";

fn installed(place: &str, versions: &[&str]) -> Fixture {
    versions.iter().fold(Fixture::new(), |fixture, version| {
        let file = format!("{place}/{version}/bin/tool");
        fixture.file(&file, 2_000_000, SystemTime::now())
    })
}

fn scan(engine: &Engine) -> Found<'_> {
    let found = engine.scan(&|_| {}).unwrap();
    found.save(&found.report()).unwrap();
    found
}

/// The names of the versions that have a row of their own to tick.
fn old_in(found: &Found) -> Vec<String> {
    let report = found.report();
    let items = report.items.iter();
    let items = items.filter(|item| {
        let is_environment = item.finding.path.ends_with(".venv");
        item.group == Group::Review && !is_environment
    });
    let names = items.map(|item| item.finding.path.file_name().unwrap());
    names
        .map(|name| name.to_str().unwrap().to_owned())
        .collect()
}

fn old(fixture: &Fixture) -> Vec<String> {
    old_in(&scan(&engine(fixture)))
}

/// With these versions, and one file in the home with this text.
fn old_with(place: &str, versions: &[&str], file: &str, text: &str) -> Vec<String> {
    let fixture = installed(place, versions);
    write(&home(&fixture).join(file), text);
    old(&fixture)
}

/// Where the versions are, a file in the home, its text, and what shows.
type Case<'a> = (&'a str, &'a [&'a str], &'a str, &'a str, &'a [&'a str]);

#[test]
fn every_tool_shows_only_what_nothing_names() {
    let rust = [
        "1.75.0-x86_64",
        "1.80.0-x86_64",
        "1.90.0-x86_64",
        "stable-x86_64",
    ];
    let python = ["3.11.2", "3.12.1", "3.12.9"];
    let uv = [
        "cpython-3.12.1-linux",
        "cpython-3.12.9-linux",
        "pypy-3.10.1-linux",
    ];
    let java = ["17.0.1-tem", "21.0.2-tem", "8.0.1-zulu"];
    let nodes = ["v18.1.0", "v20.1.0", "v20.9.0", "v22.1.0"];
    let cases: &[Case] = &[
        (
            NODE,
            &nodes,
            "dev/a/.nvmrc",
            "20\n",
            &["v18.1.0", "v20.1.0"],
        ),
        (
            NODE,
            &nodes,
            "dev/a/.nvmrc",
            "v20.1.0 # old",
            &["v18.1.0", "v20.9.0"],
        ),
        (
            NODE,
            &nodes,
            ".nvm/alias/default",
            "18\n",
            &["v20.1.0", "v20.9.0"],
        ),
        (
            "me/.rustup/toolchains",
            &rust,
            "dev/a/rust-toolchain",
            "1.75.0",
            &["1.80.0-x86_64"],
        ),
        (
            "me/.rustup/toolchains",
            &rust,
            "dev/a/rust-toolchain.toml",
            "[toolchain]\nchannel = \"1.80\"\n",
            &["1.75.0-x86_64"],
        ),
        (
            "me/.rustup/toolchains",
            &rust,
            ".rustup/settings.toml",
            "default_toolchain = \"1.75.0-x86_64\"\n",
            &["1.80.0-x86_64"],
        ),
        (
            "me/.pyenv/versions",
            &python,
            ".pyenv/version",
            "3.11.2\n3.12.9\n",
            &["3.12.1"],
        ),
        (
            "me/.pyenv/versions",
            &python,
            ".python-version",
            "3.12",
            &["3.11.2", "3.12.1"],
        ),
        (
            "me/.local/share/uv/python",
            &uv,
            "dev/a/x",
            "",
            &["cpython-3.12.1-linux"],
        ),
        (
            "me/.rbenv/versions",
            &["3.2.2", "3.3.0"],
            "dev/a/.ruby-version",
            "ruby-3.3",
            &["3.2.2"],
        ),
        (
            "me/.sdkman/candidates/java",
            &java,
            "dev/a/.sdkmanrc",
            "java=21.0.2-tem",
            &["17.0.1-tem"],
        ),
        (
            "me/.sdkman/candidates/java",
            &java,
            "dev/a/.sdkmanrc",
            "java=17.0.1-tem",
            &[],
        ),
    ];
    for (place, versions, file, text, expected) in cases {
        assert_eq!(
            old_with(place, versions, file, text),
            *expected,
            "{file}: {text}"
        );
    }
}

#[test]
fn what_is_not_clear_shows_none() {
    let nodes = ["v18.1.0", "v22.1.0"];
    assert_eq!(old_with(NODE, &nodes, "dev/a/x", ""), ["v18.1.0"]);
    let long = "x ".repeat(100_000);
    for text in [">=18", "lts/-1", "--lts=hydrogen", &long, "\0\u{1}^18"] {
        let found = old_with(NODE, &nodes, "dev/a/.nvmrc", text);
        assert!(found.is_empty(), "{text:.20}");
    }
    let bytes = installed(NODE, &nodes);
    write(&home(&bytes).join("dev/a/.nvmrc"), b"\xff\xfe");
    assert!(old(&bytes).is_empty());
    // It would lead out of the scan.
    let link = installed(NODE, &nodes)
        .dir("me/dev/a")
        .symlink_outside("me/dev/a/.nvmrc");
    assert!(old(&link).is_empty());
    let alias = installed(NODE, &nodes)
        .dir("me/.nvm/alias")
        .symlink_outside("me/.nvm/alias/default");
    assert!(old(&alias).is_empty());
    // A project with that name is no such file.
    let folder = installed("me/.rustup/toolchains", &["1.75.0", "1.90.0"]);
    assert_eq!(old(&folder.dir("me/dev/rust-toolchain")), ["1.75.0"]);
}

#[test]
fn names_links_and_environments_count_too() {
    let nodes = ["v18.1.0", "v20.1.0", "v22.1.0"];
    let named = installed(NODE, &nodes);
    let nvm = home(&named).join(".nvm/alias");
    write(&nvm.join("default"), "lts/*");
    write(&nvm.join("lts/*"), "lts/iron");
    write(&nvm.join("lts/iron"), "v20.1.0");
    // nvm itself writes these, for each line.
    write(&nvm.join("lts/hydrogen"), "v18.1.0");
    assert_eq!(old(&named), ["v18.1.0"]);
    write(&nvm.join("lts/iron"), "lts/*");
    assert!(old(&named).is_empty(), "a circle");

    let pythons = ["3.11.2", "3.12.1", "3.13.1", "3.14.1"];
    let place = "me/.pyenv/versions";
    let fixture = installed(place, &pythons)
        .file(
            &format!("{place}/3.11.2/envs/mine/a"),
            10,
            SystemTime::now(),
        )
        .dir("me/.local/bin")
        .symlink(
            "me/.local/bin/python",
            "../../.pyenv/versions/3.12.1/bin/tool",
        );
    assert_eq!(old(&fixture), ["3.13.1"]);
    let text = format!(
        "home = {}/.pyenv/versions/3.13.1/bin\n",
        home(&fixture).display()
    );
    write(
        &home(&fixture).join("dev/with space/.venv/pyvenv.cfg"),
        text,
    );
    assert!(old(&fixture).is_empty());

    let linked = installed("me/.sdkman/candidates/java", &["17.0.1-tem", "21.0.2-tem"])
        .symlink("me/.sdkman/candidates/java/current", "17.0.1-tem");
    assert!(old(&linked).is_empty());
}

#[test]
fn installed_projects_name_nothing_and_a_rule_counts() {
    let nodes = ["v18.1.0", "v22.1.0"];
    for file in [
        "dev/a/node_modules/b/.nvmrc",
        ".cache/pip/b/.nvmrc",
        ".nvm/.nvmrc",
    ] {
        write_and_expect(&nodes, file, &["v18.1.0"]);
    }
    let fixture = installed(NODE, &nodes);
    write_rules(&fixture, "[[entry]]\npath = '~/.nvm'\nverdict = 'keep'\n");
    assert!(old(&fixture).is_empty());
}

fn write_and_expect(nodes: &[&str], file: &str, expected: &[&str]) {
    assert_eq!(old_with(NODE, nodes, file, "18"), expected, "{file}");
}

#[test]
fn a_saved_scan_and_one_alone_say_the_same() {
    let fixture = installed(NODE, &["v18.1.0", "v20.1.0", "v22.1.0"]);
    let (engine, home) = (engine(&fixture), home(&fixture));
    let pin = home.join("dev/a/.nvmrc");
    write(&pin, "20");
    assert_eq!(old_in(&scan(&engine)), ["v18.1.0"]);
    let node = home.join(".nvm/versions/node");
    let alone = |version: &str| {
        let path = node.join(version);
        let found = engine.known(path.to_str().unwrap()).unwrap().unwrap();
        old_in(&found)
    };
    for folder in [None, Some(&*node)] {
        let saved = engine.saved(folder).unwrap().unwrap();
        assert_eq!(old_in(&saved), ["v18.1.0"], "{folder:?}");
    }
    assert_eq!(alone("v18.1.0"), ["v18.1.0"]);
    assert!(alone("v20.1.0").is_empty());
    // One folder can't tell what the others name.
    let only = engine.scan_folder(&node, &|_| {}).unwrap();
    assert!(old_in(&only).iter().all(|name| name != "v18.1.0"));
    write(&pin, "18");
    // The list doesn't know yet, but the plan does.
    let saved = engine.saved(None).unwrap().unwrap();
    assert_eq!(old_in(&saved), ["v18.1.0"]);
    let items = saved.report().in_group(Group::Review).into_iter();
    let plan = saved.plan(&items.collect(), true).unwrap();
    assert_eq!((plan.items.len(), plan.ready().count()), (1, 0));
    assert_eq!(old_in(&scan(&engine)), ["v20.1.0"]);
}

#[test]
fn it_only_moves_with_a_tick_and_while_nothing_needs_it() {
    let fixture = installed(NODE, &["v18.1.0", "v20.1.0", "v22.1.0"]);
    let (engine, home) = (engine(&fixture), home(&fixture));
    let found = scan(&engine);
    let report = found.report();
    let items = report.items.iter().enumerate();
    let items = items.filter(|(_, item)| item.group == Group::Review);
    let items: HashSet<_> = items.map(|(i, _)| i).collect();
    assert_eq!(items.len(), 2);
    let kept = report
        .items
        .iter()
        .position(|item| item.finding.path.ends_with("versions"));
    let kept = kept.unwrap();
    // Counted once.
    assert!(report.items[kept].finding.freed < 3_000_000);
    assert_eq!(found.plan(&items, false).unwrap().ready().count(), 0);

    let plan = found.plan(&items, true).unwrap();
    assert_eq!(plan.ready().count(), 2);
    write(&home.join(".nvm/alias/default"), "18");
    let node = home.join(".nvm/versions/node");
    assert_eq!(moved(&engine, &plan), [node.join("v20.1.0")]);
    let left = fs::read_dir(&node).unwrap();
    let mut left: Vec<PathBuf> = left.map(|entry| entry.unwrap().path()).collect();
    left.sort();
    assert_eq!(left, [node.join("v18.1.0"), node.join("v22.1.0")]);
    let whole = found.plan(&[kept].into(), true).unwrap();
    assert_eq!(whole.ready().count(), 0);
}
