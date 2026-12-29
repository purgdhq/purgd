mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};

use common::walk;
use purgd_core::assess::Finding;
use purgd_core::catalog::{Catalog, Verdict};
use purgd_core::dpkg::Status;
use purgd_core::engine::Engine;
use purgd_core::leftovers::{Places, old_kernels};
use purgd_core::platform::{Family, Home, parse_mounts};
use purgd_fixtures::Fixture;

const FOUR: &str = "7.0.0-9-generic 7.0.0-10-generic 7.0.0-44-generic 7.0.0-48-generic";

/// A computer with these kernels that runs one of them, and more packages.
fn computer(versions: &str, running: &str, packages: &str) -> Fixture {
    let fixture = Fixture::new().dir("home/me");
    let write = |path: String, text: &[u8]| {
        let path = fixture.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let mut status = String::new();
    for version in versions.split_whitespace() {
        for name in ["vmlinuz", "initrd.img", "System.map", "config"] {
            write(format!("boot/{name}-{version}"), &[1; 5000]);
        }
        write(format!("usr/lib/modules/{version}/modules.dep"), b"");
        write(format!("usr/lib/modules/{version}/kernel/a.ko"), &[1; 5000]);
        write(
            format!("usr/src/linux-headers-{version}/Makefile"),
            &[1; 5000],
        );
        status += &package(
            &format!("linux-image-{version}"),
            "install",
            "linux-base (>= 4), kmod",
        );
        status += &package(
            &format!("linux-headers-{version}"),
            "install",
            "linux-headers-shared",
        );
    }
    write("var/lib/dpkg/status".into(), (status + packages).as_bytes());
    write(
        "proc/sys/kernel/osrelease".into(),
        format!("{running}\n").as_bytes(),
    );
    fixture
}

fn package(name: &str, wish: &str, needs: &str) -> String {
    format!(
        "Package: {name}\nStatus: {wish} ok installed\nDepends: {needs}\nDescription: a\n b\n\n"
    )
}

fn find_with(fixture: &Fixture, rules: &str) -> Vec<Finding<'static>> {
    let root = fixture.root();
    let homes = [Home::new(root.join("home/me"))];
    let mut catalog = Catalog::new(&homes[0], Family::Apt);
    let path = fixture.outside().join("rules.toml");
    fs::write(&path, rules).unwrap();
    catalog.load_rules(&path);
    assert!(catalog.rules_error().is_none());
    let scan = walk(std::slice::from_ref(&root), &homes, &[]);
    let places = Places {
        root: &root,
        home: &homes[0],
        homes: &homes,
        mounts: &[],
    };
    old_kernels(&places, &scan, &catalog, &Status::read(places.root))
}

/// The versions that are offered, oldest first.
fn found(fixture: &Fixture) -> Vec<String> {
    let found = find_with(fixture, "").into_iter().map(|found| {
        let command = found.entry.tool_command.clone().unwrap();
        let version = command
            .strip_prefix("sudo apt-get purge 'linux-*-")
            .unwrap();
        version.strip_suffix("'").unwrap().to_owned()
    });
    found.collect()
}

#[test]
fn the_running_kernel_and_the_two_newest_are_never_offered() {
    let (first, second) = ("7.0.0-9-generic", "7.0.0-10-generic");
    let offered = |versions, running| found(&computer(versions, running, ""));
    assert_eq!(offered(FOUR, "7.0.0-48-generic"), [first, second]);
    // A newer one waits for a restart, or the user went back.
    assert_eq!(offered(FOUR, "7.0.0-44-generic"), [first, second]);
    assert_eq!(offered(FOUR, second), [first]);
    assert_eq!(offered(FOUR, first), [second]);
    assert_eq!(
        offered("6.1.0-9-amd64 6.1.0-10-amd64", "6.1.0-10-amd64"),
        [""; 0]
    );
    let debian = "6.12.9+deb13-amd64 6.12.10+deb13-amd64 6.1.0-40-amd64";
    assert_eq!(offered(debian, "6.12.10+deb13-amd64"), ["6.1.0-40-amd64"]);
    // The running one isn't among them, so it isn't clear what this computer needs.
    for running in ["7.0.0-99-generic", "7.0.0-4", ""] {
        assert_eq!(offered(FOUR, running), [""; 0], "{running}");
    }
}

#[test]
fn a_kernel_that_cannot_start_is_no_fallback_and_is_not_offered() {
    let break_it: [&dyn Fn(&Fixture); 5] = [
        &|on| fs::remove_file(on.root().join("boot/vmlinuz-7.0.0-44-generic")).unwrap(),
        &|on| fs::remove_dir_all(on.root().join("usr/lib/modules/7.0.0-44-generic")).unwrap(),
        // Like many folders that an update leaves behind.
        &|on| {
            fs::remove_file(
                on.root()
                    .join("usr/lib/modules/7.0.0-44-generic/modules.dep"),
            )
            .unwrap()
        },
        &|on| {
            let status = on.root().join("var/lib/dpkg/status");
            let text = fs::read_to_string(&status).unwrap();
            let start = "Package: linux-image-7.0.0-44-generic\nStatus: install ok ";
            let text = text.replace(
                &format!("{start}installed"),
                &format!("{start}half-configured"),
            );
            fs::write(status, text).unwrap();
        },
        &|on| {
            let image = on.root().join("boot/vmlinuz-7.0.0-44-generic");
            fs::remove_file(&image).unwrap();
            symlink("vmlinuz-7.0.0-48-generic", image).unwrap();
        },
    ];
    for break_it in break_it {
        let fixture = computer(FOUR, "7.0.0-48-generic", "");
        break_it(&fixture);
        // 10 is the fallback now.
        assert_eq!(found(&fixture), ["7.0.0-9-generic"]);
    }
}

#[test]
fn odd_and_test_versions_are_ignored() {
    let versions = format!("1.0-$(id) 1.0-a;b 1.0-a'b 1.0-* -1.0 7.0.0-1rc7-generic {FOUR}");
    let fixture = computer(&versions, "7.0.0-48-generic", "");
    assert_eq!(found(&fixture), ["7.0.0-9-generic", "7.0.0-10-generic"]);
    // It would look newer than the final one.
    let versions = "7.0-amd64 7.0-rc7-amd64 6.9-amd64";
    assert_eq!(found(&computer(versions, "7.0-amd64", "")), [""; 0]);
    // Words and kernels of someone's own are no release candidates.
    let versions = "7.0-search 6.9-arc64 6.8-rc 6.7-src5";
    let old = ["6.7-src5", "6.8-rc"];
    assert_eq!(found(&computer(versions, "7.0-search", "")), old);
}

#[test]
fn the_newest_of_another_kind_and_held_ones_stay() {
    // Removing it would also remove the package that brings its updates.
    let kind = package(
        "linux-image-generic-6.8",
        "install",
        "a | b, linux-image-7.0.0-9-generic (= 7), c",
    );
    let fixture = computer(FOUR, "7.0.0-48-generic", &kind);
    assert_eq!(found(&fixture), ["7.0.0-10-generic"]);
    let held = package("linux-modules-7.0.0-10-generic", "hold", "a");
    let fixture = computer(FOUR, "7.0.0-48-generic", &held);
    assert_eq!(found(&fixture), ["7.0.0-9-generic"]);
}

#[test]
fn an_old_kernel_counts_with_its_modules_and_headers() {
    let fixture = computer("7.0.0-1-a 7.0.0-2-a 7.0.0-3-a", "7.0.0-3-a", "");
    let root = fixture.root();
    let shared = root.join("usr/src/linux-headers-7.0.0-1");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("a"), [1; 50_000]).unwrap();
    let found = find_with(&fixture, "").remove(0);
    let paths = [
        "boot/vmlinuz-7.0.0-1-a",
        "boot/initrd.img-7.0.0-1-a",
        "boot/System.map-7.0.0-1-a",
        "boot/config-7.0.0-1-a",
        "usr/lib/modules/7.0.0-1-a",
        "usr/lib/modules/7.0.0-1-a/modules.dep",
        "usr/lib/modules/7.0.0-1-a/kernel",
        "usr/lib/modules/7.0.0-1-a/kernel/a.ko",
        "usr/src/linux-headers-7.0.0-1-a",
        "usr/src/linux-headers-7.0.0-1-a/Makefile",
    ];
    let sizes = paths.map(|path| fs::metadata(root.join(path)).unwrap().blocks() * 512);
    assert_eq!(found.freed, sizes.iter().sum::<u64>());
    assert_eq!(found.path, root.join(paths[0]));
    assert_eq!(found.verdict, Verdict::Review);
    for version in ["7.0.0-1-a", "7.0.0-3-a"] {
        assert!(found.entry.what.contains(version), "{}", found.entry.what);
    }
}

/// Without a scan, only this path is looked at first. But modules and headers are elsewhere.
#[test]
fn alone_it_has_the_same_size_as_in_a_scan() {
    let fixture = computer(FOUR, "7.0.0-48-generic", "");
    let (root, whole) = (fixture.root(), find_with(&fixture, ""));
    let mounts = format!(
        "1 0 8:1 / / rw - ext4 /dev/a rw\n2 1 8:2 / {} rw - ext4 /dev/a rw\n",
        root.display()
    );
    let mounts = parse_mounts(mounts.as_bytes()).unwrap();
    let mut engine = Engine::new(Home::new(root.join("home/me")), mounts).unwrap();
    engine.root = root;
    let path = whole[0].path.to_str().unwrap();
    let found = engine.known(path).unwrap().unwrap();
    let report = found.report();
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].finding.freed, whole[0].freed);
}
