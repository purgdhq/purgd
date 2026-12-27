use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

use purgd_core::platform::{Distro, Family, FileId, OpenFiles, parse_mounts};
use purgd_fixtures::Fixture;

#[test]
fn known_distros() {
    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/os-release");
    let expected = "\
ubuntu: Ubuntu 26.04.1 LTS, Apt
debian: Debian GNU/Linux 13 (trixie), Apt
linuxmint: Linux Mint 22.3, Apt
fedora: Fedora Linux 43 (Container Image), Dnf
rocky: Rocky Linux 9.9 (Blue Onyx), Dnf
arch: Arch Linux, Pacman
unknown: Alpine Linux v3.23, Unknown
malformed: never closed, Apt";
    for line in expected.lines() {
        let name = line.split(':').next().unwrap();
        let distro = Distro::parse(&fs::read_to_string(samples.join(name)).unwrap());
        let found = format!("{name}: {}, {:?}", distro.pretty_name, distro.family);
        assert_eq!(found, line);
    }
}

#[test]
fn family_uses_id_before_id_like_and_id_like_in_order() {
    let family = |text| Distro::parse(text).family;
    assert_eq!(family("ID=fedora\nID_LIKE=debian"), Family::Dnf);
    assert_eq!(
        family("#ID=debian\nID='x'\nID_LIKE=\"other arch debian\""),
        Family::Pacman
    );
    assert_eq!(Distro::parse("").pretty_name, "Linux");
}

#[test]
fn os_release_falls_back_to_usr_lib() {
    let fixture = Fixture::new().dir("etc").dir("usr/lib");
    let root = fixture.root();
    let error = Distro::read(&root).unwrap_err();
    assert!(error.to_string().starts_with("Can't read"), "{error}");
    fs::write(root.join("usr/lib/os-release"), "ID=arch").unwrap();
    assert_eq!(Distro::read(&root).unwrap().family, Family::Pacman);
    fs::write(root.join("etc/os-release"), "ID=debian").unwrap();
    assert_eq!(Distro::read(&root).unwrap().family, Family::Apt);
}

/// Checks lines of `device root mount_point type source super_options => kind`,
/// with `= original` after the kind of a duplicate.
fn check_mounts(lines: &str) {
    let (mut mountinfo, mut expected) = (String::new(), Vec::new());
    for (id, line) in lines.trim().lines().enumerate() {
        let (mount, kind) = line.split_once(" => ").unwrap();
        let fields: Vec<_> = mount.split_whitespace().collect();
        let [device, root, point, fs_type, source, options] = fields[..] else {
            panic!("bad test line: {line}");
        };
        mountinfo += &format!(
            "{id} 0 {device} {root} {point} rw,relatime shared:1 - {fs_type} {source} {options}\n"
        );
        expected.push(format!("{point} {kind}"));
    }
    let mounts = parse_mounts(mountinfo.as_bytes()).unwrap();
    let found: Vec<_> = mounts
        .iter()
        .map(|m| {
            let original = m.duplicate_of.as_ref();
            let original = original.map_or(String::new(), |p| format!(" = {}", p.display()));
            let point = m.mount_point.to_str().unwrap().replace(' ', "\\040");
            format!("{point} {:?}{original}", m.kind)
        })
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn system_mount_points_are_root_and_other_disks_external() {
    check_mounts(
        r"
8:2 / / ext4 /dev/sda2 rw => Root
8:1 / /boot/efi vfat /dev/sda1 rw => Root
8:3 / /home ext4 /dev/sda3 rw => Root
8:4 / /srv xfs /dev/sda4 rw => Root
8:5 / /var ext4 /dev/sda5 rw => Root
8:17 / /home/user/usb ext4 /dev/sdb1 rw => External
8:18 / /media/user/USB\040DRIVE vfat /dev/sdb2 rw => External
8:19 / /run/media/user/backup ext4 /dev/sdb3 rw => External
0:70 / /opt nfs4 nas:/opt rw => Network
",
    );
    check_mounts("0:50 / / overlay overlay rw,lowerdir=/a => Root");
}

#[test]
fn mounts_from_the_same_source_as_a_root_are_root() {
    check_mounts(
        "
0:33 /@ / btrfs /dev/sda2 rw,subvol=/@ => Root
0:33 /@home /home btrfs /dev/sda2 rw,subvol=/@home => Root
0:34 / /mnt/other btrfs /dev/sdb1 rw,subvol=/ => External
",
    );
    check_mounts(
        "
0:40 / / zfs rpool/ROOT/os rw => Root
0:41 / /home zfs rpool/USERDATA/home rw => Root
0:42 / /rpool zfs rpool rw => Root
0:43 / /tank zfs tank/data rw => External
",
    );
}

#[test]
fn network_container_and_virtual_mounts() {
    check_mounts(
        "
0:71 / /media/share cifs //nas/share rw => Network
0:72 / /home/user/remote fuse.sshfs host:/srv rw => Network
0:73 / /run/user/1000/gvfs fuse.gvfsd-fuse gvfsd-fuse rw => Network
7:0 / /snap/core22/1122 squashfs /dev/loop0 ro => Container
0:66 / /var/lib/docker/overlay2/0123/merged overlay overlay rw => Container
8:33 / /var/lib/docker ext4 /dev/sdc1 rw => Container
0:25 / /proc proc proc rw => Virtual
0:26 / /net autofs systemd-1 rw => Network
0:47 / /tmp tmpfs tmpfs rw => Virtual
8:49 / /run/image ext4 /dev/sdd1 rw => Virtual
0:88 / /home/user/doc fuse.portal portal rw => Virtual
",
    );
}

#[test]
fn files_visible_twice_are_duplicates_of_the_shortest_mount_point() {
    check_mounts(
        "
8:3 / /srv/exports/data ext4 /dev/sda3 rw => External = /data
8:3 / /data ext4 /dev/sda3 rw => External
8:3 /projects /home/user/projects ext4 /dev/sda3 rw => External = /data
0:33 /@ / btrfs /dev/sda2 rw,subvol=/@ => Root
0:33 /@/var/log /var/log btrfs /dev/sda2 rw,subvol=/@/var/log => Root
0:33 /@/usr/share/fonts /srv/fonts btrfs /dev/sda2 rw,subvol=/@ => Root = /
",
    );
    // Not of one that is skipped, nor of one at a longer path.
    check_mounts(
        "
8:3 / /run/d ext4 /dev/sda3 rw => Virtual
8:3 / /var ext4 /dev/sda3 rw => Root
8:4 / /sysroot ext4 /dev/sda4 rw => Root
8:4 /ostree/srv /srv ext4 /dev/sda4 rw => Root
",
    );
}

#[test]
fn mount_lines_are_unescaped_and_malformed_ones_are_errors() {
    let line = b"1 0 8:1 / /a\\040b\\134040\\011\xff\\09 rw - ext4 /dev/sda1 rw\n";
    let mounts = parse_mounts(line).unwrap();
    let point = mounts[0].mount_point.as_os_str().as_bytes();
    assert_eq!(point, b"/a b\\040\t\xff\\09");

    let error = parse_mounts(b"1 0 8:1 / /mnt rw ext4\n").unwrap_err();
    assert!(error.to_string().contains("/mnt rw ext4"), "{error}");
}

/// Adds a program to a fake proc tree. It sees the mounts in `mounts`, and every
/// file in `fds` is open on the mount with that number.
fn program(
    mut proc: Fixture,
    pid: u32,
    namespace: &str,
    mounts: &str,
    maps: &str,
    fds: &[(&Path, u32)],
) -> Fixture {
    proc = proc
        .symlink(&format!("{pid}/ns/mnt"), namespace)
        .symlink(&format!("{pid}/root"), "/")
        .dir(&format!("{pid}/fdinfo"))
        .dir(&format!("{pid}/fd"));
    let dir = proc.root().join(pid.to_string());
    for (fd, (target, mount)) in fds.iter().enumerate() {
        proc = proc.symlink(&format!("{pid}/fd/{fd}"), target);
        let info = format!("pos:\t0\nflags:\t02\nmnt_id:\t{mount}\n");
        fs::write(dir.join(format!("fdinfo/{fd}")), info).unwrap();
    }
    fs::write(dir.join("comm"), format!("p{pid}\n")).unwrap();
    fs::write(dir.join("mountinfo"), mounts).unwrap();
    fs::write(dir.join("maps"), maps).unwrap();
    proc
}

fn users(open: &OpenFiles, id: FileId) -> String {
    let names = open.in_use.get(&id).cloned().unwrap_or_default();
    Vec::from_iter(names).join(" ")
}

#[test]
fn files_in_use_from_a_fake_proc() {
    let now = SystemTime::now();
    let mut files = Fixture::new().dir("work").dir("share").dir("btrfs");
    for name in ["open", "gone (deleted)", "share/data", "btrfs/lib", "stray"] {
        files = files.file(name, 700, now);
    }
    let path = |name: &str| files.root().join(name);
    let id = |name: &str| {
        let meta = fs::metadata(path(name)).unwrap();
        (meta.dev(), meta.ino())
    };
    // The share and the btrfs folder really exist here, so looking at a file in
    // the share would show.
    let mounts = format!(
        "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
         2 1 0:50 / {} rw - nfs4 nas:/ rw\n\
         3 1 0:33 / {} rw - btrfs /dev/sda2 rw\n",
        path("share").display(),
        path("btrfs").display()
    );
    let (lib, lib_inode) = (path("btrfs/lib"), id("btrfs/lib").1);
    let maps = format!(
        "00400000-00401000 r-xp 00000000 08:01 42                 /usr/bin/my app
00401000-00402000 r--p 00001000 08:01 42                 /usr/bin/my app
00402000-00403000 r-xp 00000000 08:01 43                 /usr/lib/old.so (deleted)
00403000-00404000 r-xp 00000000 00:50 44                 /share/lib.so
00404000-00405000 r-xp 00000000 00:21 {lib_inode}        {}
00405000-00406000 rw-s 00000000 00:01 45                 /memfd:buffer (deleted)
00406000-00407000 rw-p 00000000 00:00 0                  [heap]
00407000-00408000 rw-p 00000000 00:00 0
",
        lib.display()
    );
    let nfs_map = maps.replace("00:50", "00:32"); // 0:50, in hexadecimal.
    let gone = path("gone (deleted)");
    let (open_file, share, stray) = (path("open"), path("share/data"), path("stray"));
    let socket = Path::new("socket:[7]");

    // purgd itself, which can't be read either. It isn't counted or named.
    let mut proc = Fixture::new().dir("sys").symlink("5/ns/mnt", "ours");
    proc = proc.symlink("self", "5");
    fs::write(proc.root().join("self/mountinfo"), &mounts).unwrap();
    let fds = [(&*open_file, 1), (&*gone, 1), (&*share, 2), (socket, 9)];
    proc = program(proc, 10, "ours", &mounts, &nfs_map, &fds);
    // A container that is identified in full; one descriptor is on our mount 1.
    let inside = mounts.replace("1 0 8:1", "11 0 8:1");
    proc = program(proc, 20, "theirs", &inside, &nfs_map, &fds);
    for pid in [10, 20] {
        proc = proc.symlink(&format!("{pid}/cwd"), path("work"));
    }
    // Not identified in full: a file on an unknown mount, in both namespaces, and
    // a replaced library on btrfs.
    proc = program(proc, 30, "ours", &mounts, "", &[(&stray, 99)]);
    proc = program(proc, 40, "theirs", &inside, "", &[(&stray, 99)]);
    let replaced = format!("1-2 r-xp 0 00:21 {} {}\n", lib_inode + 1, lib.display());
    proc = program(proc, 50, "theirs", &inside, &replaced, &[]);
    // A working folder on the share, one that is gone, and one whose path can't be
    // trusted because the program is locked into another folder.
    proc = program(proc, 60, "ours", &mounts, "", &[]).symlink("60/cwd", path("share"));
    proc = program(proc, 70, "ours", &mounts, "", &[]).symlink("70/cwd", "/none (deleted)");
    proc = program(proc, 80, "theirs", &inside, "", &[]).symlink("80/cwd", path("stray"));
    fs::remove_file(proc.root().join("80/root")).unwrap();
    proc = proc.symlink("80/root", "/locked").unreadable_dir("90");

    // One belongs to this user, the other to root.
    let user = fs::metadata("/proc/self").unwrap().uid();
    for (pid, uid) in [(30, user), (40, user + 1)] {
        let status = format!("Name:\tx\nUid:\t{uid}\t0\t0\t0\n");
        fs::write(proc.root().join(format!("{pid}/status")), status).unwrap();
    }
    let open = OpenFiles::read(&proc.root()).unwrap();
    assert_eq!((open.read, open.incomplete), (4, 5));
    assert_eq!(open.unchecked, BTreeSet::from(["p30".to_owned()]));
    for name in ["open", "work", "btrfs/lib", "gone (deleted)"] {
        assert_eq!(users(&open, id(name)), "p10 p20", "{name}");
    }
    assert_eq!(users(&open, (0x801, 42)), "p10 p20");
    assert_eq!(open.in_use.len(), 6, "{:?}", open.in_use);

    let deleted: Vec<_> = open.deleted.values().map(|f| (&*f.path, f.size)).collect();
    assert_eq!(deleted.len(), 2);
    assert!(deleted.contains(&(&path("gone"), Some(700))));
    assert!(deleted.contains(&(Path::new("/usr/lib/old.so"), None)));
    let both = BTreeSet::from(["p10".to_owned(), "p20".to_owned()]);
    assert!(open.deleted.values().all(|file| file.programs == both));

    assert!(OpenFiles::read(&files.root()).is_err());
}

/// The real /proc, because only a kernel can show a truly deleted file.
#[test]
fn files_held_by_a_program() {
    let fixture = Fixture::new();
    let path = fixture.root().join("held");
    let mut file = File::create(&path).unwrap();
    file.write_all(&[b'x'; 5000]).unwrap();
    fs::remove_file(&path).unwrap();
    // This process itself is left out.
    let open = OpenFiles::current().unwrap();
    assert!(open.deleted.values().all(|deleted| deleted.path != path));

    let mut program = Command::new("sleep").arg("60").stdin(file).spawn().unwrap();
    let open = OpenFiles::current().unwrap();
    let held = open.deleted.values().find(|d| d.path == path).unwrap();
    assert_eq!(held.size, Some(5000));
    let exe = format!("/proc/{}/exe", program.id());
    let used = [exe.into(), std::env::current_dir().unwrap()];
    let used = used.map(|path: std::path::PathBuf| (fs::metadata(&path).unwrap(), path));
    program.kill().unwrap();
    program.wait().unwrap();
    for (meta, used) in used {
        assert_ne!(users(&open, (meta.dev(), meta.ino())), "", "{used:?}");
    }
}
