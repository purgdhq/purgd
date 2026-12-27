mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

use common::walk;
use purgd_core::assess::Finding;
use purgd_core::catalog::{Catalog, Clean, Verdict};
use purgd_core::leftovers::{Places, old_snaps};
use purgd_core::platform::{Family, Home, Mount, OpenFiles, parse_mounts};
use purgd_fixtures::Fixture;

const SNAPS: &str = "var/lib/snapd/snaps";

/// A system with these snap files of 5000 bytes, and these links to active versions.
fn system(files: &str, active: &[(&str, &str)]) -> Fixture {
    let now = SystemTime::now();
    let files = files.split_whitespace();
    let fixture = files.fold(Fixture::new().dir("home/me"), |fixture, file| {
        fixture.file(&format!("{SNAPS}/{file}.snap"), 5000, now)
    });
    active.iter().fold(fixture, |fixture, (name, active)| {
        fixture.symlink(&format!("snap/{name}/current"), active)
    })
}

fn find(
    system: &Fixture,
    rules: &str,
    mounts: &[Mount],
    open: &OpenFiles,
) -> Vec<Finding<'static>> {
    let root = system.root();
    let home = Home::new(root.join("home/me"));
    let mut catalog = Catalog::new(&home, Family::Apt);
    let path = system.outside().join("rules.toml");
    fs::write(&path, rules).unwrap();
    catalog.load_rules(&path);
    assert!(catalog.rules_error().is_none());
    let homes = [home.clone(), home];
    let scan = walk(std::slice::from_ref(&root), &homes, &[]);
    let places = Places {
        root: &root,
        homes: &homes,
        mounts,
    };
    let mut found = old_snaps(&places, &scan, &catalog, open);
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// The commands for what was found.
fn commands(system: &Fixture) -> Vec<String> {
    let found = find(system, "", &[], &OpenFiles::default()).into_iter();
    found
        .map(|found| found.entry.tool_command.clone().unwrap())
        .collect()
}

fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

#[test]
fn only_snap_versions_older_than_the_active_one_are_offered() {
    let files = "firefox_90 firefox_100 firefox_110 firefox_x1 core22_7 off_1 off_2 \
        dev_1 dev_x2 pc-kernel_1 pc-kernel_2 tool_two_3 tool_two_4";
    let active = [
        ("firefox", "100"),
        ("core22", "7"),
        ("dev", "x2"),
        ("pc-kernel", "2"),
        ("tool_two", "4"),
    ];
    let system = system(files, &active);
    let expected = [
        "sudo snap remove firefox --revision 90",
        "sudo snap remove tool_two --revision 3",
    ];
    assert_eq!(commands(&system), expected);

    let found = find(&system, "", &[], &OpenFiles::default()).remove(0);
    assert_eq!(
        found.path,
        system.root().join(SNAPS).join("firefox_90.snap")
    );
    assert_eq!(
        (found.verdict, found.clean),
        (Verdict::Safe, Some(Clean::Tool))
    );
    assert_eq!(found.entry.name, "Older Firefox snap");
    assert!(!found.entry.what.contains('<'));
}

#[test]
fn snaps_are_also_found_where_fedora_mounts_them() {
    let system = system("a_1 a_2", &[]).symlink("var/lib/snapd/snap/a/current", "2");
    assert_eq!(commands(&system), ["sudo snap remove a --revision 1"]);
}

#[test]
fn names_and_links_that_are_not_from_snapd_are_ignored() {
    let system = system(
        "a_1 b_1 c_1 d_1 e_+1 f_1",
        &[
            ("a", "../b/2"),
            ("b", "/snap/b/2"),
            ("c", "2 "),
            ("e", "2"),
            ("f", "+2"),
        ],
    );
    let odd = ["$(id)", "a;b", "-a", "a b", "a'b", ""];
    let system = odd.into_iter().fold(system, |system, name| {
        let system = system.file(&format!("{SNAPS}/{name}_1.snap"), 1, SystemTime::now());
        system.symlink(&format!("snap/{name}/current"), "2")
    });
    // A file is what snapd has there, never a link or a folder.
    let system = system
        .symlink("snap/g/current", "2")
        .symlink("snap/h/current", "2");
    let system = system
        .symlink_outside(&format!("{SNAPS}/g_1.snap"))
        .dir(&format!("{SNAPS}/h_1.snap"));
    assert_eq!(commands(&system), [""; 0]);
}

#[test]
fn a_snap_version_counts_with_its_data_and_all_of_its_file() {
    let now = SystemTime::now();
    let system = system("a_1 a_2", &[("a", "2")])
        // snapd's own copy.
        .hardlink("var/lib/snapd/cache/abc", &format!("{SNAPS}/a_1.snap"))
        .file("var/snap/a/1/data", 5000, now)
        .file("var/snap/a/2/data", 50_000, now)
        .file("var/snap/a/common/data", 50_000, now)
        .file("home/me/snap/a/1/data", 5000, now);
    let found = find(&system, "", &[], &OpenFiles::default()).remove(0);
    let root = system.root();
    let parts = [
        &format!("{SNAPS}/a_1.snap"),
        "var/snap/a/1",
        "var/snap/a/1/data",
        "home/me/snap/a/1",
        "home/me/snap/a/1/data",
    ];
    assert_eq!(
        found.freed,
        parts.iter().map(|part| disk(&root.join(part))).sum::<u64>()
    );
}

#[test]
fn a_snap_version_in_use_is_never_offered() {
    let system = system("a_1 a_2 b_1 b_2", &[("a", "2"), ("b", "2")]);
    let mount = |name: &str, device: &str| {
        let point = system.root().join("snap").join(name);
        format!(
            "5 1 {device} / {} ro - squashfs /dev/loop1 ro\n",
            point.display()
        )
    };
    let mounts = mount("a/1", "7:1") + &mount("a/2", "7:2") + &mount("b/1", "7:3");
    let mounts = parse_mounts(mounts.as_bytes()).unwrap();
    let mut open = OpenFiles::default();
    // Major 7, minor 1 and 2, as `stat` joins them.
    for device in [0x701, 0x702] {
        open.in_use
            .insert((device, 42), BTreeSet::from(["a".to_owned()]));
    }
    let found = find(&system, "", &mounts, &open);
    assert_eq!(found.len(), 1);
    assert!(found[0].path.ends_with("b_1.snap"));
}

#[test]
fn a_snap_version_with_protected_data_is_never_offered() {
    let now = SystemTime::now();
    let system = system("a_1 a_2 brave_1 brave_2", &[("a", "2"), ("brave", "2")])
        .file("home/me/snap/a/1/notes/x", 1, now)
        .file("home/me/snap/brave/1/.config/BraveSoftware/p/key", 1, now);
    let offered = |rule: &str| {
        let rules = format!("[[entry]]\npath = '{rule}'\nprotect = true\n");
        find(&system, &rules, &[], &OpenFiles::default()).len()
    };
    assert_eq!(offered("~/Documents"), 1);
    for rule in [
        "~/snap",
        "~/snap/a/1",
        "~/snap/a/1/notes",
        "~/snap/*/*/notes",
    ] {
        assert_eq!(offered(rule), 0, "{rule}");
    }
}
