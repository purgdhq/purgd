use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use purgd_core::walker::{Folder, LARGE_FILE, Scan, Walk};
use purgd_fixtures::{Fixture, Marker};

fn walk(roots: &[PathBuf], homes: &[PathBuf], boundaries: &[PathBuf]) -> Scan {
    let scan = Walk {
        roots,
        boundaries,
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
fn hardlinks_count_once_across_roots() {
    let fixture = Fixture::new()
        .file("a/one", 50_000, at(1))
        .hardlink("a/two", "a/one")
        .hardlink("b/three", "a/one");
    let roots = ["a", "b"].map(|path| fixture.root().join(path));
    let scan = walk(&roots, &[], &[]);
    let totals: Vec<_> = scan.folders.iter().map(|f| f.totals).collect();
    assert_eq!(totals.iter().map(|t| t.files).sum::<u64>(), 1);
    let expected = disk(&roots[0]) + disk(&roots[1]) + disk(&roots[0].join("one"));
    assert_eq!(totals.iter().map(|t| t.disk).sum::<u64>(), expected);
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
        .project("home/me/.ssh/repo", Marker::Git)
        .dir("home/me/.ssh/locked")
        .unreadable_dir("home/me/.ssh/locked")
        .file("home/me/snap/firefox/common/.mozilla/p/key", 5000, at(1))
        .file("home/me/.var/app/x/config/mozilla/p/key", 5000, at(1))
        .file("home/me/.var/app/y/config/chromium/p/key", 5000, at(1))
        // Not sensitive: outside a home, and similar names.
        .file("srv/.ssh/file", 5000, at(1))
        .file("home/me/mozilla/file", 5000, at(1))
        .file("home/me/chromium-notes/file", 5000, at(1))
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
        ".ssh",
        ".var/app/x/config/mozilla",
        ".var/app/y/config/chromium",
        "snap/firefox/common/.mozilla",
    ];
    assert_eq!(
        sensitive,
        expected.map(|path| root.join("home/me").join(path))
    );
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
    let inside = [
        "",
        "keys",
        "keys/id",
        "large",
        "repo",
        "repo/.git",
        "locked",
    ];
    let expected: u64 = inside.iter().map(|path| disk(&ssh.join(path))).sum();
    assert_eq!(totals.disk, expected);
    assert!(scan.large_files.is_empty() && scan.projects.is_empty());
    assert!(scan.unreadable.is_empty());
    assert_eq!(scan.unreadable_sensitive, 1);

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
        .project("app", Marker::Git)
        .project("app", Marker::Cargo)
        .project("app/web", Marker::Npm);
    let root = fixture.root();
    let scan = walk_root(&fixture);
    let [large] = &scan.large_files[..] else {
        panic!("{:?}", scan.large_files);
    };
    assert_eq!(large.path, root.join("app/large"));
    assert_eq!((large.disk, large.modified), (disk(&large.path), 1_000));

    let mut projects: Vec<_> = scan
        .projects
        .iter()
        .map(|project| {
            let mut markers = project.markers.clone();
            markers.sort();
            (scan.path(project.folder), markers)
        })
        .collect();
    projects.sort();
    let app = (root.join("app"), vec![".git", "Cargo.toml"]);
    let web = (root.join("app/web"), vec!["package.json"]);
    assert_eq!(projects, [app, web]);
}

#[test]
fn given_boundaries_and_nested_roots_are_not_entered() {
    let fixture = Fixture::new()
        .file("bound/file", 5000, at(1))
        .file("home/file", 5000, at(1));
    let [root, bound, home] = ["", "bound", "home"].map(|path| fixture.root().join(path));
    let roots = [root.clone(), home.clone()];
    let scan = walk(&roots, &[], std::slice::from_ref(&bound));
    assert_eq!(scan.folders.len(), 2);
    assert_eq!(folder(&scan, &home).totals.files, 1);
    assert_eq!(scan.folders[0].totals.disk, disk(&root));
    let mut boundaries = scan.boundaries;
    boundaries.sort();
    assert_eq!(boundaries, [bound, home]);
}

#[test]
fn stop_flag_ends_the_walk() {
    let mut fixture = Fixture::new();
    for i in 0..1500 {
        fixture = fixture.dir(&format!("{}/{i}", i % 10));
    }
    let roots = [fixture.root()];
    let (sender, receiver) = mpsc::channel();
    let run = |stop: AtomicBool| {
        let walk = Walk {
            roots: &roots,
            boundaries: &[],
            homes: &[],
            stop: &stop,
            // Called after 1000 folders.
            progress: &|totals| {
                stop.store(true, Ordering::Relaxed);
                sender.send(totals).unwrap();
            },
        };
        walk.run()
    };
    assert!(run(AtomicBool::new(false)).stopped);
    assert!(receiver.try_recv().unwrap().apparent > 0);

    let scan = run(AtomicBool::new(true));
    assert!(scan.stopped);
    assert_eq!(
        scan.folders.len(),
        1,
        "nothing was read, only the root is listed"
    );
}

/// Every Linux system has other filesystems mounted inside `/dev`.
#[test]
fn mounts_in_dev_are_boundaries() {
    let scan = walk(&["/dev".into()], &[], &[]);
    for mount in ["/dev/pts", "/dev/shm"].map(Path::new) {
        assert!(scan.boundaries.iter().any(|b| b == mount), "{mount:?}");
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
    let scan = walk(std::slice::from_ref(&root), &[root.join("home")], &[]);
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
