use std::collections::BTreeSet;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::SystemTime;

use purgd_core::hidden::{Disk, Hidden, OtherSwap, explain};
use purgd_core::platform::{Mount, OpenFiles, Space, current_mounts, parse_mounts, space};
use purgd_core::walker::Scan;
use purgd_fixtures::Fixture;

mod common;
use common::walk;

const GB: u64 = 1_000_000_000;

/// One line for each folder: its type, source and options.
fn mounts(root: &Path, lines: &[(&str, &str, &str)]) -> Vec<Mount> {
    let lines = lines
        .iter()
        .enumerate()
        .map(|(i, (folder, disk, options))| {
            let place = root.join(folder);
            let inside = options.strip_prefix("subvol=").unwrap_or("/");
            let place = place.to_str().unwrap().trim_end_matches('/').to_owned();
            format!("{i} 0 8:{i} {inside} {place} rw - {disk} rw,{options}\n")
        });
    parse_mounts(lines.collect::<String>().as_bytes()).unwrap()
}

fn numbers(used: u64, reserved: u64, available: u64) -> Option<Space> {
    Some(Space {
        used,
        reserved,
        available,
    })
}

fn ten(_: &Path) -> Option<Space> {
    numbers(10 * GB, GB, 100 * GB)
}

/// Everything in the fixture is on one disk.
fn one_disk(fixture: &Fixture, open: &OpenFiles, fs_type: &str) -> (Scan, Hidden) {
    let root = fixture.root();
    let mounts = mounts(&root, &[("", &format!("{fs_type} /dev/a"), "")]);
    let scan = walk(std::slice::from_ref(&root), &[], &mounts);
    let hidden = explain(&scan, open, &mounts, &root, ten);
    (scan, hidden)
}

#[test]
fn what_is_left_is_worked_out_for_each_disk() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("ext/a", 5000, now)
        .file("top/a", 5000, now)
        .file("top/home/a", 5000, now)
        .file("pool/a", 5000, now)
        .file("pool/data/a", 5000, now)
        .file("box/a", 5000, now);
    let root = fixture.root();
    let mounts = mounts(
        &root,
        &[
            ("ext", "ext4 /dev/a", ""),
            ("top", "btrfs /dev/b", "subvol=/@"),
            ("top/home", "btrfs /dev/b", "subvol=/@home"),
            ("pool", "zfs tank", ""),
            ("pool/data", "zfs tank/data", ""),
            ("box", "overlay overlay", ""),
        ],
    );
    let roots: Vec<PathBuf> = mounts.iter().map(|m| m.mount_point.clone()).collect();
    let scan = walk(&roots, &[], &mounts);
    let hidden = explain(&scan, &OpenFiles::default(), &mounts, &root, |path| {
        match path.file_name()?.to_str()? {
            // Less than the scan saw, but only by a little.
            "ext" => numbers(0, 7, 5),
            "top" | "home" => numbers(20 * GB, 7, 5),
            "pool" => numbers(5 * GB, 7, 5),
            "data" => numbers(6 * GB, 7, 5),
            _ => numbers(100 * GB, 7, 5),
        }
    });
    let size = |name: &str| {
        let top = scan
            .folders
            .iter()
            .find(|f| *f.name == *root.join(name).as_os_str());
        top.unwrap().totals.disk
    };
    let [btrfs, zfs, ext] = &hidden.disks[..] else {
        panic!("{hidden:#?}")
    };
    let of = |disk: &Disk| (disk.used_bytes, disk.not_visible_bytes, disk.places.len());
    let seen = size("top") + size("top/home");
    assert_eq!(of(btrfs), (20 * GB, Some(20 * GB - seen), 2));
    let seen = size("pool") + size("pool/data");
    assert_eq!(of(zfs), (11 * GB, Some(11 * GB - seen), 2));
    assert_eq!(of(ext), (0, Some(0), 1));
    assert!(btrfs.is_partly_mounted && !zfs.is_partly_mounted && !ext.is_partly_mounted);
    // Only on ext the difference is what is kept for root.
    assert_eq!(
        [btrfs, zfs, ext].map(|disk| disk.kept_free_bytes),
        [0, 0, 7]
    );
}

#[test]
fn equal_disks_are_listed_by_path() {
    let now = SystemTime::now();
    let fixture = Fixture::new().file("a/a", 5000, now).file("b/a", 5000, now);
    let root = fixture.root();
    let (one, two) = (("a", "ext4 /dev/a", ""), ("b", "ext4 /dev/b", ""));
    for lines in [[one, two], [two, one]] {
        let mounts = mounts(&root, &lines);
        let roots: Vec<PathBuf> = mounts.iter().map(|m| m.mount_point.clone()).collect();
        let scan = walk(&roots, &[], &mounts);
        let hidden = explain(&scan, &OpenFiles::default(), &mounts, &root, ten);
        let places: Vec<_> = hidden.disks.iter().map(|disk| &disk.places[0]).collect();
        assert_eq!(
            places,
            [
                &*root.join("a").to_string_lossy(),
                &*root.join("b").to_string_lossy()
            ]
        );
    }
}

#[test]
fn only_worth_showing_if_it_is_much() {
    let fixture = Fixture::new();
    let (_, mut hidden) = one_disk(&fixture, &OpenFiles::default(), "ext4");
    let disk = &mut hidden.disks[0];
    for (used, rest, expected) in [
        (10 * GB, GB, true),
        (10 * GB, GB - 1, false),
        (200 * GB, 2 * GB, true),
        (200 * GB, 2 * GB - 1, false),
    ] {
        (disk.used_bytes, disk.not_visible_bytes) = (used, Some(rest));
        assert_eq!(disk.is_worth_showing(), expected, "{used} {rest}");
    }
    for (kept, available, expected) in [
        (GB, 5 * GB - 1, true),
        (GB, 5 * GB, false),
        (0, 0, false),
        (GB, 0, true),
    ] {
        disk.used_bytes = 100 * GB - kept - available;
        (disk.kept_free_bytes, disk.available_bytes) = (kept, available);
        assert_eq!(disk.has_little_left(), expected, "{kept} {available}");
    }
}

#[test]
fn seeing_more_than_is_used_gives_no_number() {
    let fixture = Fixture::new();
    let mut open = OpenFiles::default();
    let id = (fs::metadata(fixture.root()).unwrap().dev(), 1);
    open.deleted.insert(id, 12 * GB);
    let (_, hidden) = one_disk(&fixture, &open, "btrfs");
    assert_eq!(hidden.disks[0].not_visible_bytes, None);
    // One on a disk that wasn't scanned.
    let open = OpenFiles {
        deleted: [((id.0 + 1, 1), 12 * GB)].into(),
        ..OpenFiles::default()
    };
    let (_, hidden) = one_disk(&fixture, &open, "btrfs");
    assert_eq!(hidden.disks[0].deleted_bytes, 0);
}

#[test]
fn a_folder_needs_root_only_if_it_was_refused() {
    let fixture = Fixture::new()
        .dir("fine")
        .unreadable_dir("a/deep/locked")
        .unreadable_dir("locked");
    let (_, hidden) = one_disk(&fixture, &OpenFiles::default(), "xfs");
    let expected = ["locked", "a/deep/locked"].map(|path| fixture.root().join(path));
    assert_eq!(
        hidden.disks[0].need_root,
        expected.map(|path| path.display().to_string())
    );

    // This one is only gone: another took its place.
    let root = fixture.root();
    let scan = walk(&[root.join("nothing")], &[], &[]);
    assert_eq!((scan.unreadable.len(), scan.refused.len()), (1, 0));

    // Only a number, as what is inside is never listed.
    let fixture = Fixture::new().unreadable_dir("me/.ssh/locked");
    let root = fixture.root();
    let home = purgd_core::platform::Home::new(root.join("me"));
    let mounts = mounts(&root, &[("", "ext4 /dev/a", "")]);
    let scan = walk(std::slice::from_ref(&root), &[home], &mounts);
    let hidden = explain(&scan, &OpenFiles::default(), &mounts, &root, ten);
    let disk = &hidden.disks[0];
    assert_eq!((disk.need_root.len(), disk.need_root_private), (0, 1));
}

struct Running(Vec<Child>);

impl Drop for Running {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Two programs have it open. Returns how much space it takes.
fn hold_deleted(path: &Path, bytes: usize) -> (Running, u64) {
    fs::write(path, vec![1; bytes]).unwrap();
    let file = File::open(path).unwrap();
    file.sync_all().unwrap();
    fs::remove_file(path).unwrap();
    let held = file.metadata().unwrap().blocks() * 512;
    let start = |name: &str, words: &[&str]| {
        let file = file.try_clone().unwrap();
        Command::new(name).args(words).stdin(file).spawn().unwrap()
    };
    let children = [start("sleep", &["60"]), start("tail", &["-f", "/dev/null"])];
    (Running(children.into()), held)
}

#[test]
fn deleted_files_that_are_still_open_count_once() {
    let fixture = Fixture::new()
        .file("two", 700_000, SystemTime::now())
        .hardlink("names", "two");
    let root = fixture.root();
    let (_running, held) = hold_deleted(&root.join("held"), 300_000);
    // This one still has a name, so the scan sees it.
    let file = File::open(root.join("two")).unwrap();
    fs::remove_file(root.join("two")).unwrap();
    let _named = Running(vec![
        Command::new("sleep").arg("60").stdin(file).spawn().unwrap(),
    ]);

    let open = OpenFiles::current().unwrap();
    let mounts = mounts(&root, &[("", "ext4 /dev/a", "")]);
    let scan = walk(std::slice::from_ref(&root), &[], &mounts);
    // Other tests can have deleted files on this disk too.
    let mut mine = OpenFiles::default();
    let is_mine = |names: &BTreeSet<String>| names.contains("tail") && names.contains("sleep");
    for (id, bytes) in &open.deleted {
        let names = open.in_use[id].clone();
        if is_mine(&names) && *bytes == held {
            mine.deleted.insert(*id, *bytes);
            mine.in_use.insert(*id, names);
        }
    }
    let named = fs::metadata(root.join("names")).unwrap();
    assert!(!open.deleted.contains_key(&(named.dev(), named.ino())));
    let hidden = explain(&scan, &mine, &mounts, &root, ten);
    let disk = &hidden.disks[0];
    assert!(held >= 300_000);
    assert_eq!(disk.deleted_bytes, held);
    assert_eq!(disk.programs, ["sleep", "tail"]);
    let seen = scan.folders[0].totals.disk;
    assert_eq!(disk.not_visible_bytes, Some(10 * GB - seen - held));
}

#[test]
fn swap_files_count_only_if_the_scan_missed_them() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("swap file", 300_000, now)
        .dir("proc")
        .unreadable_dir("locked");
    let root = fixture.root();
    let shown = root.display();
    let text = format!(
        "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority
{shown}/swap\\040file                    file\t\t8388604\t\t365172\t\t-1
{shown}/locked/swap                     file\t\t2000\t\t0\t\t-2
{shown}/gone\\040(deleted)              file\t\t1000\t\t0\t\t-2
/elsewhere/swap                         file\t\t3000\t\t0\t\t-2
/dev/zram0                              partition\t4000\t\t0\t\t100
/dev/dm-1                               partition\t5000\t\t0\t\t-3
"
    );
    fs::write(root.join("proc/swaps"), text).unwrap();
    let (scan, hidden) = one_disk(&fixture, &OpenFiles::default(), "ext4");
    let disk = &hidden.disks[0];
    let found = disk.swap_files.iter();
    let found: Vec<_> = found.map(|s| (&*s.path, s.bytes, s.is_scanned)).collect();
    let on_disk = fs::metadata(root.join("swap file")).unwrap().blocks() * 512;
    let (seen, missed) = (format!("{shown}/swap file"), format!("{shown}/locked/swap"));
    let gone = format!("{shown}/gone (deleted)");
    let expected = [
        (&*seen, on_disk, true),
        (&*missed, 2000 * 1024, false),
        (&*gone, 1000 * 1024, false),
    ];
    assert_eq!(found, expected);
    let rest = 10 * GB - scan.folders[0].totals.disk - 3000 * 1024;
    assert_eq!(disk.not_visible_bytes, Some(rest));
    let swap = |path: &str, is_memory| OtherSwap {
        path: path.to_owned(),
        is_memory,
    };
    let expected = [swap("/dev/zram0", true), swap("/dev/dm-1", false)];
    assert_eq!(hidden.other_swap, expected);
}

#[test]
fn snapshots_are_named_with_the_command_that_shows_them() {
    let commands = |fixture: &Fixture, fs_type: &str| -> Vec<String> {
        let (_, hidden) = one_disk(fixture, &OpenFiles::default(), fs_type);
        let commands = hidden.snapshots.into_iter().map(|found| found.command);
        commands.collect()
    };
    let now = SystemTime::now();
    // The folder is there as soon as the package is.
    let fixture = Fixture::new()
        .dir("etc/snapper/configs")
        .dir("etc/timeshift");
    assert!(commands(&fixture, "ext4").is_empty());
    assert_eq!(commands(&fixture, "zfs"), ["zfs list -o space"]);
    let fixture = fixture.file("etc/snapper/configs/root", 10, now).file(
        "etc/timeshift/timeshift.json",
        10,
        now,
    );
    let expected = ["sudo snapper list -a", "sudo timeshift --list"];
    assert_eq!(commands(&fixture, "btrfs"), expected);

    // Without them, the subvolumes that the scan met.
    let fixture = Fixture::new();
    let root = fixture.root();
    for (fs_type, count) in [("btrfs", 1), ("ext4", 0)] {
        let mounts = mounts(&root, &[("", &format!("{fs_type} /dev/a"), "")]);
        let mut scan = walk(std::slice::from_ref(&root), &[], &mounts);
        scan.subvolumes = vec![root.join(".snapshots"), root.join("machines")];
        let hidden = explain(&scan, &OpenFiles::default(), &mounts, &root, ten);
        assert_eq!(hidden.snapshots.len(), count, "{fs_type}");
        for found in &hidden.snapshots {
            assert!(found.about.contains(" 2 subvolumes "), "{found:?}");
            let expected = format!("sudo btrfs subvolume list -s {}", root.display());
            assert_eq!(found.command, expected);
        }
    }
}

struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(&self.0).status();
    }
}

fn run(command: &str, paths: &[&Path]) {
    let mut words = command.split(' ');
    let mut command = Command::new(words.next().unwrap());
    let status = command.args(words).args(paths).status();
    assert!(status.unwrap().success(), "{command:?}");
}

/// CI runs this as root.
#[test]
fn hidden_space_on_real_disks() {
    if fs::metadata("/proc/self").unwrap().uid() != 0 {
        eprintln!("skipped: mounting needs root");
        return;
    }
    const MB: u64 = 1 << 20;
    for fs_type in ["btrfs", "xfs"] {
        let disk = Fixture::new()
            .dir("mount")
            .sparse_file("image", 4 << 30, SystemTime::now());
        let (image, root) = (disk.root().join("image"), disk.root().join("mount"));
        run(&format!("mkfs.{fs_type} -q"), &[&image]);
        run("mount -o loop", &[&image, &root]);
        let mounted = Mounted(root.clone());
        let write = |name: &str, bytes: u64| {
            fs::write(root.join(name), vec![1; bytes as usize]).unwrap();
        };
        let look = || {
            run("sync -f", &[&root]);
            let (open, mounts) = (OpenFiles::current().unwrap(), current_mounts().unwrap());
            let scan = walk(std::slice::from_ref(&root), &[], &mounts);
            let mut hidden = explain(&scan, &open, &mounts, &disk.root(), space);
            (hidden.disks.remove(0), hidden.snapshots)
        };
        write("file", 50 * MB);
        let (before, snapshots) = look();
        assert!(before.scanned_bytes >= 50 * MB, "{before:?}");
        // What the filesystem needs for itself.
        let own = before.not_visible_bytes.unwrap();
        assert!(own < 300 * MB, "{before:?}");
        assert!(snapshots.is_empty() && !before.is_partly_mounted);
        assert_eq!(before.kept_free_bytes, 0);

        let (running, held) = hold_deleted(&root.join("held"), (30 * MB) as usize);
        let (after, _) = look();
        assert_eq!(after.deleted_bytes, held, "{after:?}");
        assert_eq!(after.programs, ["sleep", "tail"]);
        assert!(after.not_visible_bytes.unwrap().abs_diff(own) < 10 * MB);
        drop(running);

        if fs_type == "btrfs" {
            run("btrfs subvolume snapshot", &[&root, &root.join("snapshot")]);
            // Now only the snapshot has it.
            fs::remove_file(root.join("file")).unwrap();
            let (after, snapshots) = look();
            assert_eq!(snapshots.len(), 1);
            let rest = after.not_visible_bytes.unwrap();
            assert!(rest > own + 40 * MB, "{after:?}");
        }
        drop(mounted);
    }
}
