use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use purgd_core::platform::{Home, Mount, current_mounts, parse_mounts};
use purgd_core::walker::{Folder, LARGE_FILE, Scan, Walk};
use purgd_fixtures::Fixture;

fn walk(roots: &[PathBuf], homes: &[PathBuf], mounts: &[Mount]) -> Scan {
    let homes: Vec<_> = homes.iter().cloned().map(Home::new).collect();
    walk_homes(roots, &homes, mounts)
}

fn walk_homes(roots: &[PathBuf], homes: &[Home], mounts: &[Mount]) -> Scan {
    let scan = Walk {
        roots,
        mounts,
        homes,
        stop: &AtomicBool::new(false),
        progress: &|_| {},
    }
    .run();
    assert!(!scan.stopped);
    scan
}

fn walk_root(fixture: &Fixture) -> Scan {
    walk(&[fixture.root()], &[], &[])
}

fn folder<'a>(scan: &'a Scan, path: &Path) -> &'a Folder {
    let mut folders = (0..).zip(&scan.folders);
    let found = folders.find(|(i, _)| scan.path(*i) == path);
    found.unwrap_or_else(|| panic!("{path:?} not listed")).1
}

fn paths(scan: &Scan) -> Vec<PathBuf> {
    let mut paths: Vec<_> = (0..scan.folders.len() as u32)
        .map(|i| scan.path(i))
        .collect();
    paths.sort();
    paths
}

fn disk(path: &Path) -> u64 {
    fs::symlink_metadata(path).unwrap().blocks() * 512
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

#[test]
fn totals_add_up_and_match_du() {
    let future = 4_000_000_000;
    let fixture = Fixture::new()
        .file("a/one", 5000, at(1_000))
        .file("a/b/two", 70_000, at(future))
        .sparse_file("a/b/sparse", 1 << 30, at(2_000))
        .dir("empty");
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let all = ["", "a", "a/b", "empty"].map(|path| root.join(path));
    assert_eq!(paths(&scan), all);

    let b = folder(&scan, &root.join("a/b")).totals;
    let b_files = disk(&root.join("a/b/two")) + disk(&root.join("a/b/sparse"));
    assert_eq!(b.disk, disk(&root.join("a/b")) + b_files);
    assert_eq!((b.files, b.newest), (2, future as i64));
    let a = folder(&scan, &root.join("a")).totals;
    let own = disk(&root.join("a")) + disk(&root.join("a/one"));
    assert_eq!(a.disk, b.disk + own);
    let own = fs::metadata(root.join("a")).unwrap().len() + 5000;
    assert_eq!(a.apparent, b.apparent + own);
    assert_eq!((a.files, a.newest), (3, future as i64));

    let du = Command::new("du").args(["-sx", "-B1"]).arg(&root).output();
    let du = String::from_utf8(du.unwrap().stdout).unwrap();
    let du: u64 = du.split('\t').next().unwrap().parse().unwrap();
    assert_eq!(scan.folders[0].totals.disk, du);
    assert!(scan.boundaries.is_empty() && scan.unreadable.is_empty());
}

#[test]
fn hardlinks_count_once_in_the_smallest_path() {
    let folders = 40;
    let mut fixture = Fixture::new();
    // Every file has a name in three folders, and a different one is the smallest.
    for i in 0..folders {
        let [first, second, third] =
            [i, i + 7, i + 23].map(|n| format!("r{}/{:02}", n % 2, n % folders));
        fixture = fixture
            .file(&format!("{third}/c{i}"), 5000, at(1))
            .hardlink(&format!("{second}/b{i}"), &format!("{third}/c{i}"))
            .hardlink(&format!("{first}/a{i}"), &format!("{third}/c{i}"));
    }
    fixture = fixture
        .file("r1/large", LARGE_FILE, at(1))
        .hardlink("r0/large2", "r1/large")
        .hardlink("r0/large1", "r1/large");
    let roots = ["r0", "r1"].map(|path| fixture.root().join(path));

    let mut expected = BTreeMap::new();
    for i in 0..folders {
        let holders = [i, i + 7, i + 23].map(|n| roots[n % 2].join(format!("{:02}", n % folders)));
        *expected
            .entry(holders.into_iter().min().unwrap())
            .or_insert(0) += 1;
    }
    for _ in 0..20 {
        let scan = walk(&roots, &[], &[]);
        let folders = (0..).zip(&scan.folders);
        let with_files = folders.filter(|(_, f)| f.parent.is_some() && f.totals.files > 0);
        let found: BTreeMap<_, _> = with_files
            .map(|(i, f)| (scan.path(i), f.totals.files))
            .collect();
        assert_eq!(found, expected);
        let large: Vec<_> = scan.large_files.iter().map(|f| &f.path).collect();
        assert_eq!(large, [&roots[0].join("large1")]);
    }
}

/// Snapshots, ostree and package stores can have this many.
#[test]
#[ignore = "makes a million files: use --release, and TMPDIR on a disk with room"]
fn a_million_hardlinked_files_fit_in_150_mb() {
    let fixture = Fixture::new();
    let root = fixture.root();
    for folder in 0..1000 {
        let [a, b] = ["a", "b"].map(|side| root.join(side).join(folder.to_string()));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        for file in 0..1000 {
            let name = file.to_string();
            fs::File::create(a.join(&name)).unwrap();
            fs::hard_link(a.join(&name), b.join(&name)).unwrap();
        }
    }
    let start = Instant::now();
    let scan = walk_root(&fixture);
    let time = start.elapsed();
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let peak = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .unwrap();
    eprintln!("{time:.2?}, peak memory {}", peak.trim());
    assert_eq!(folder(&scan, &root.join("a")).totals.files, 1_000_000);
    assert_eq!(folder(&scan, &root.join("b")).totals.files, 0);
    let peak: u32 = peak.trim().trim_end_matches(" kB").parse().unwrap();
    assert!(peak < 150_000, "{peak} kB");
}

#[test]
fn symlinks_are_counted_but_never_followed() {
    let fixture = Fixture::new()
        .file("dir/file", 50_000, at(1))
        .symlink("links/to-file", "../dir/file")
        .symlink("links/to-dir", "../dir")
        .symlink("links/up", "..")
        .symlink("links/dangling", "missing")
        .symlink_outside("links/outside");
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let all = ["", "dir", "links"].map(|path| root.join(path));
    assert_eq!(paths(&scan), all);
    let links = folder(&scan, &root.join("links")).totals;
    assert_eq!(links.files, 5);
    let names = ["to-file", "to-dir", "up", "dangling", "outside"];
    let own: u64 = names
        .iter()
        .map(|n| disk(&root.join("links").join(n)))
        .sum();
    assert_eq!(links.disk, disk(&root.join("links")) + own);

    // Not even when the root itself is one.
    let link = root.join("links/to-dir");
    let scan = walk(std::slice::from_ref(&link), &[], &[]);
    assert!(scan.folders.is_empty());
    assert_eq!(scan.unreadable, [link]);
}

#[test]
fn unreadable_folders_are_listed_and_the_rest_is_walked() {
    let fixture = Fixture::new()
        .file("locked/secret", 50_000, at(1))
        .file("open/file", 5000, at(1))
        .unreadable_dir("locked");
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let locked = root.join("locked");
    assert_eq!(folder(&scan, &locked).totals.disk, disk(&locked));
    assert_eq!(scan.unreadable, [locked]);
    assert_eq!(scan.folders[0].totals.files, 1);
}

#[test]
fn sensitive_folders_are_sized_and_nothing_inside_is_listed() {
    let fixture = Fixture::new()
        .file("home/me/.ssh/keys/id", 5000, at(1))
        .file("home/me/.ssh/large", LARGE_FILE, at(1))
        .dir("home/me/.ssh/repo/.git")
        .dir("home/me/.ssh/locked")
        .unreadable_dir("home/me/.ssh/locked")
        // Settings that are a symlink count under their own name.
        .file("disk/settings/mozilla/p/key", 5000, at(1))
        .symlink("home/me/.config", "../../disk/settings")
        .file("home/me/.local/share/keyrings/login", 5000, at(1))
        .file("home/me/snap/firefox/common/.mozilla/p/key", 5000, at(1))
        .file(
            "home/me/snap/brave/12/.config/BraveSoftware/p/key",
            5000,
            at(1),
        )
        .symlink("home/me/snap/brave/current", "12")
        .file("home/me/.var/app/x/config/mozilla/p/key", 5000, at(1))
        .file("home/me/.var/app/y/config/chromium/p/key", 5000, at(1))
        .file("home/me/.var/app/z/.zen/p/key", 5000, at(1))
        // Moved to another disk, through a second symlink.
        .file("disk/profiles/thunderbird/mail", 5000, at(1))
        .symlink("moved", "disk/profiles")
        .symlink("home/me/.thunderbird", "../../moved/thunderbird")
        .symlink("home/me/.gnupg", ".gnupg")
        // Not sensitive: outside a home, caches, code, and a common name.
        .file("srv/.ssh/file", 5000, at(1))
        .file("home/me/.cache/chromium/p/file", 5000, at(1))
        .file("home/me/.var/app/y/cache/chromium/p/file", 5000, at(1))
        .file("home/me/dev/node_modules/lib/chromium/p/file", 5000, at(1))
        .file("home/me/mozilla/file", 5000, at(1))
        // The home is reached by a symlink.
        .symlink("homelink", "home");
    let root = fixture.root();
    let scan = walk(
        std::slice::from_ref(&root),
        &[root.join("homelink/me")],
        &[],
    );
    let sensitive = (0..).zip(&scan.folders).filter(|(_, f)| f.sensitive);
    let mut sensitive: Vec<_> = sensitive.map(|(i, _)| scan.path(i)).collect();
    sensitive.sort();
    let expected = [
        "disk/profiles/thunderbird",
        "disk/settings/mozilla",
        "home/me/.local/share/keyrings",
        "home/me/.ssh",
        "home/me/.var/app/x/config/mozilla",
        "home/me/.var/app/y/config/chromium",
        "home/me/.var/app/z/.zen",
        "home/me/snap/brave/12/.config/BraveSoftware",
        "home/me/snap/firefox/common/.mozilla",
    ];
    assert_eq!(sensitive, expected.map(|path| root.join(path)));
    for path in paths(&scan) {
        let above = path.ancestors().skip(1);
        assert!(
            above.into_iter().all(|p| !sensitive.contains(&p.into())),
            "{path:?}"
        );
    }

    let ssh = root.join("home/me/.ssh");
    let totals = folder(&scan, &ssh).totals;
    assert_eq!(totals.files, 2);
    let inside = ". keys keys/id large repo repo/.git locked".split(' ');
    let expected: u64 = inside.map(|path| disk(&ssh.join(path))).sum();
    assert_eq!(totals.disk, expected);
    assert!(scan.large_files.is_empty() && scan.projects.is_empty());
    assert!(scan.unreadable.is_empty());
    assert_eq!(scan.unreadable_sensitive, 1);

    // A profile on a network share isn't looked at, not even to identify it.
    let mounts = format!(
        "1 0 0:50 / {} rw - nfs4 nas:/ rw\n",
        root.join("disk").display()
    );
    let mounts = parse_mounts(mounts.as_bytes()).unwrap();
    let roots = [root.clone(), root.join("disk")];
    let scan = walk(&roots, &[root.join("home/me")], &mounts);
    assert!(!folder(&scan, &root.join("disk/profiles/thunderbird")).sensitive);
    assert!(folder(&scan, &ssh).sensitive);

    // Settings that were moved with a variable, out of the home or inside it.
    for (name, folder) in [
        ("XDG_CONFIG_HOME", "disk/settings"),
        ("XDG_DATA_HOME", "home/me/dev/node_modules/lib"),
    ] {
        let home = |value: PathBuf| {
            Home::with_variables(root.join("home/you"), |n| {
                (n == name).then(|| value.clone().into())
            })
        };
        let is_found = |home: Home| {
            let scan = walk_homes(std::slice::from_ref(&root), &[home], &[]);
            scan.folders
                .iter()
                .filter(|folder| folder.sensitive)
                .count()
                == 1
        };
        assert!(is_found(home(root.join(folder))), "{name}");
        assert!(!is_found(home(folder.into())), "{name} is relative");
        assert!(!is_found(Home::new(root.join("home/you"))));
    }

    // Nor when the walk starts inside one.
    let scan = walk(&[ssh.join("repo")], &[root.join("home/me")], &[]);
    assert_eq!(paths(&scan), [ssh.join("repo")]);
    assert!(scan.projects.is_empty());
}

#[test]
fn large_files_and_projects() {
    let fixture = Fixture::new()
        .file("app/large", LARGE_FILE, at(1_000))
        .sparse_file("app/sparse", LARGE_FILE, at(1))
        .dir("app/.git")
        .file("app/Cargo.toml", 1, at(1))
        .file("app/web/package.json", 1, at(1));
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let [large] = &scan.large_files[..] else {
        panic!("{:?}", scan.large_files);
    };
    assert_eq!(large.path, root.join("app/large"));
    assert_eq!((large.disk, large.modified), (disk(&large.path), 1_000));

    let mut projects = BTreeMap::new();
    for project in &scan.projects {
        let mut markers = project.markers.clone();
        markers.sort();
        projects.insert(scan.path(project.folder), markers);
    }
    let app = (root.join("app"), vec![".git", "Cargo.toml"]);
    let web = (root.join("app/web"), vec!["package.json"]);
    assert_eq!(projects, BTreeMap::from([app, web]));
}

#[test]
fn bind_mounts_and_nested_roots_are_not_entered() {
    let fixture = Fixture::new()
        .file("bound/file", 5000, at(1))
        .file("home/file", 5000, at(1));
    let [root, bound, home] = ["", "bound", "home"].map(|path| fixture.root().join(path));
    let roots = [root.clone(), home.clone()];
    let mounts = format!(
        "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 8:1 /x {} rw - ext4 /dev/sda1 rw\n",
        bound.display()
    );
    let scan = walk(&roots, &[], &parse_mounts(mounts.as_bytes()).unwrap());
    assert_eq!(scan.folders.len(), 2);
    assert_eq!(folder(&scan, &home).totals.files, 1);
    assert_eq!(scan.folders[0].totals.disk, disk(&root));
    let mut boundaries = scan.boundaries;
    boundaries.sort();
    assert_eq!(boundaries, [bound, home]);
}

/// As on ostree, where `/var` is a folder of the disk at `/sysroot`.
#[test]
fn files_visible_at_two_roots_count_once() {
    let fixture = Fixture::new()
        .file("sysroot/ostree/var/file", 5000, at(1))
        .file("var/file", 5000, at(1))
        .file("sysroot/covered/data/file", 5000, at(1));
    let root = fixture.root();
    let path = |name: &str| root.join(name);
    let mounts = format!(
        "1 0 8:1 / {} rw - ext4 /dev/sda1 rw\n\
         2 0 8:1 /ostree/var {} rw - ext4 /dev/sda1 rw\n\
         3 0 8:1 /covered/data {} rw - ext4 /dev/sda1 rw\n\
         4 1 8:2 / {} rw - ext4 /dev/sda2 rw\n",
        path("sysroot").display(),
        path("var").display(),
        path("data").display(),
        path("sysroot/covered").display()
    );
    let mounts = parse_mounts(mounts.as_bytes()).unwrap();
    // Another disk covers `/sysroot/covered`, so its `data` is not the one at `/data`.
    let roots = ["sysroot", "var", "data", "sysroot/covered"].map(path);
    let scan = walk(&roots[..], &[], &mounts);
    let mut boundaries = scan.boundaries.clone();
    boundaries.sort();
    assert_eq!(
        boundaries,
        [path("sysroot/covered"), path("sysroot/ostree/var")]
    );
    assert_eq!(folder(&scan, &path("sysroot")).totals.files, 0);
    assert_eq!(folder(&scan, &path("var")).totals.files, 1);
    assert_eq!(folder(&scan, &path("sysroot/covered/data")).totals.files, 1);
}

#[test]
fn stop_flag_ends_the_walk() {
    let mut fixture = Fixture::new();
    for i in 0..1500 {
        fixture = fixture.dir(&format!("{}/{i}", i % 10));
    }
    let roots = [fixture.root()];
    let run = |stop: AtomicBool| {
        let walk = Walk {
            roots: &roots,
            mounts: &[],
            homes: &[],
            stop: &stop,
            // Called after 1000 folders.
            progress: &|_| stop.store(true, Ordering::Relaxed),
        };
        walk.run()
    };
    assert!(run(AtomicBool::new(false)).stopped);
    let scan = run(AtomicBool::new(true));
    assert_eq!(scan.folders.len(), 1, "only the root is listed");
}

/// Every Linux system has other filesystems mounted inside `/dev`.
#[test]
fn mounts_in_dev_are_boundaries() {
    let scan = walk(&["/dev".into()], &[], &current_mounts().unwrap());
    // A btrfs subvolume is also another device, but not a mount point.
    let unknown = walk(&["/dev".into()], &[], &[]);
    for mount in ["/dev/pts", "/dev/shm"].map(Path::new) {
        assert!(scan.boundaries.iter().any(|b| b == mount), "{mount:?}");
        assert!(unknown.subvolumes.iter().any(|s| s == mount), "{mount:?}");
        assert!(paths(&scan).iter().all(|path| !path.starts_with(mount)));
    }
}

/// CI runs this one with sudo.
#[test]
fn nested_mounts_are_boundaries() {
    if fs::metadata("/proc/self").unwrap().uid() != 0 {
        eprintln!("skipped: mounting needs root");
        return;
    }
    let fixture = Fixture::new()
        .file("file", 5000, at(1))
        .dir("a/mount")
        .dir("home/.ssh/mount");
    let root = fixture.root();
    let mounts = Mounts(["a/mount", "a/mount/nested", "home/.ssh/mount"].map(|p| root.join(p)));
    for mount in &mounts.0 {
        fs::create_dir_all(mount).unwrap();
        let mut command = Command::new("mount");
        command.args(["-t", "tmpfs", "tmpfs"]).arg(mount);
        assert!(command.status().unwrap().success());
        fs::write(mount.join("inside"), [0; 5000]).unwrap();
    }
    let all = current_mounts().unwrap();
    let scan = walk(std::slice::from_ref(&root), &[root.join("home")], &all);
    // The one inside a sensitive folder is not entered either, and not listed.
    assert_eq!(scan.boundaries, [root.join("a/mount")]);
    let listed = ["", "a", "home", "home/.ssh"].map(|path| root.join(path));
    assert_eq!(paths(&scan), listed);
    assert_eq!(scan.folders[0].totals.files, 1);
}

/// Unmounts on drop, so that a failed test leaves nothing mounted.
struct Mounts([PathBuf; 3]);

impl Drop for Mounts {
    fn drop(&mut self) {
        for mount in self.0.iter().rev() {
            let _ = Command::new("umount").arg(mount).status();
        }
    }
}

#[test]
fn large_file_with_several_names_is_listed_where_it_counts() {
    // By path alone `a/b/file` would come first, but the size counts in `a`.
    let fixture = Fixture::new()
        .file("a/b/file", LARGE_FILE, at(1))
        .hardlink("a/other", "a/b/file");
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let [file] = &scan.large_files[..] else {
        panic!("{:?}", scan.large_files);
    };
    assert_eq!(file.path, root.join("a/other"));
    assert_eq!(scan.path(file.folder), root.join("a"));
    assert!(folder(&scan, &root.join("a/b")).totals.disk < LARGE_FILE);
}
