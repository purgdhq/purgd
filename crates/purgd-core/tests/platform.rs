use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purgd_core::platform::{
    Distro, Family, Mount, MountKind, OpenFiles, PlatformError, mark_removable, parse_mounts,
};
use purgd_fixtures::Fixture;

fn data(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(path)
}

fn distro(name: &str) -> Distro {
    Distro::parse(&fs::read_to_string(data("os-release").join(name)).unwrap())
}

fn mounts(name: &str) -> Vec<Mount> {
    parse_mounts(&fs::read(data("mountinfo").join(name)).unwrap()).unwrap()
}

/// Mount point, kind and original of each mount.
fn summary(mounts: &[Mount]) -> Vec<(&str, MountKind, Option<&str>)> {
    mounts
        .iter()
        .map(|m| {
            (
                m.mount_point.to_str().unwrap(),
                m.kind,
                m.duplicate_of.as_deref().map(|p| p.to_str().unwrap()),
            )
        })
        .collect()
}

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn known_distros() {
    use Family::*;
    for (name, id, id_like, pretty, version, family) in [
        (
            "ubuntu",
            "ubuntu",
            "debian",
            "Ubuntu 26.04.1 LTS",
            Some("26.04"),
            Apt,
        ),
        (
            "debian",
            "debian",
            "",
            "Debian GNU/Linux 13 (trixie)",
            Some("13"),
            Apt,
        ),
        (
            "linuxmint",
            "linuxmint",
            "ubuntu debian",
            "Linux Mint 22.3",
            Some("22.3"),
            Apt,
        ),
        (
            "pop",
            "pop",
            "ubuntu debian",
            "Pop!_OS 22.04 LTS",
            Some("22.04"),
            Apt,
        ),
        (
            "fedora",
            "fedora",
            "",
            "Fedora Linux 43 (Container Image)",
            Some("43"),
            Dnf,
        ),
        (
            "rocky",
            "rocky",
            "rhel centos fedora",
            "Rocky Linux 9.9 (Blue Onyx)",
            Some("9.9"),
            Dnf,
        ),
        (
            "arch",
            "arch",
            "",
            "Arch Linux",
            Some("TEMPLATE_VERSION_ID"),
            Pacman,
        ),
        ("manjaro", "manjaro", "arch", "Manjaro Linux", None, Pacman),
        (
            "endeavouros",
            "endeavouros",
            "arch",
            "EndeavourOS",
            None,
            Pacman,
        ),
        (
            "unknown",
            "alpine",
            "",
            "Alpine Linux v3.23",
            Some("3.23.2"),
            Unknown,
        ),
        ("malformed", "linux", "", "Linux", Some("1.0"), Unknown),
    ] {
        let expected = Distro {
            id: id.to_owned(),
            id_like: id_like.split_whitespace().map(str::to_owned).collect(),
            pretty_name: pretty.to_owned(),
            version_id: version.map(str::to_owned),
            family,
        };
        assert_eq!(distro(name), expected, "{name}");
    }
}

#[test]
fn os_release_quotes_and_comments() {
    let distro = Distro::parse(
        "# ID=arch\n  # indented comment\nID='debian'\nPRETTY_NAME=\"A \\\"B\\\" \\$C 'D' # E\"\nVERSION_ID=1 # note\n",
    );
    assert_eq!(distro.id, "debian");
    assert_eq!(distro.pretty_name, "A \"B\" $C 'D' # E");
    assert_eq!(distro.version_id.as_deref(), Some("1"));
}

#[test]
fn family_uses_id_before_id_like_and_id_like_in_order() {
    assert_eq!(
        Distro::parse("ID=fedora\nID_LIKE=debian").family,
        Family::Dnf
    );
    assert_eq!(
        Distro::parse("ID=x\nID_LIKE=\"other arch debian\"").family,
        Family::Pacman
    );
}

#[test]
fn os_release_falls_back_to_usr_lib() {
    let fixture = Fixture::new().dir("etc").dir("usr/lib");
    let root = fixture.root();
    assert!(matches!(
        Distro::read(&root),
        Err(PlatformError::Read { .. })
    ));
    fs::write(root.join("usr/lib/os-release"), "ID=arch").unwrap();
    assert_eq!(Distro::read(&root).unwrap().id, "arch");
    fs::write(root.join("etc/os-release"), "ID=debian").unwrap();
    assert_eq!(Distro::read(&root).unwrap().id, "debian");
}

#[test]
fn ubuntu_has_only_the_disk_and_efi_as_roots() {
    let mounts = mounts("ubuntu-ext4");
    let of_kind = |kind| -> Vec<_> {
        mounts
            .iter()
            .filter(|m| m.kind == kind)
            .map(|m| m.mount_point.to_str().unwrap())
            .collect()
    };
    assert_eq!(of_kind(MountKind::Root), ["/", "/boot/efi"]);
    assert_eq!(of_kind(MountKind::Network), ["/run/user/1000/gvfs"]);
    assert_eq!(of_kind(MountKind::Virtual).len(), mounts.len() - 3);
    assert!(mounts.iter().all(|m| m.duplicate_of.is_none()));

    let disk = &mounts[1];
    assert_eq!(disk.fs_type, "ext4");
    assert_eq!(disk.source, "/dev/nvme0n1p2");
    assert_eq!(disk.device, (259, 2));
    assert_eq!(disk.root, Path::new("/"));
    assert_eq!(disk.options, ["rw", "relatime"]);
    assert_eq!(disk.super_options, ["rw"]);
}

#[test]
fn btrfs_subvolumes_are_separate_roots() {
    let mounts = mounts("fedora-btrfs");
    assert_eq!(
        summary(&mounts),
        [
            ("/", MountKind::Root, None),
            ("/dev", MountKind::Virtual, None),
            ("/home", MountKind::Root, None),
            ("/boot", MountKind::Root, None),
            ("/boot/efi", MountKind::Root, None),
        ]
    );
    assert_eq!(mounts[2].root, Path::new("/home"));
}

#[test]
fn nested_btrfs_subvolume_is_separate_but_a_bound_folder_is_not() {
    assert_eq!(
        summary(&mounts("btrfs-nested")),
        [
            ("/", MountKind::Root, None),
            ("/var/log", MountKind::Root, None),
            ("/srv/fonts", MountKind::Root, Some("/")),
        ]
    );
}

#[test]
fn separate_home_is_a_root() {
    assert_eq!(
        summary(&mounts("separate-home")),
        [
            ("/", MountKind::Root, None),
            ("/home", MountKind::Root, None),
        ]
    );
}

#[test]
fn docker_podman_and_snap_are_containers() {
    use MountKind::*;
    assert_eq!(
        summary(&mounts("containers")),
        [
            ("/", Root, None),
            ("/snap/core22/1122", Container, None),
            ("/snap/firefox/4173", Container, None),
            ("/var/snap/firefox/common/host-hunspell", Root, Some("/")),
            (
                "/var/lib/docker/overlay2/0123456789abcdef/merged",
                Container,
                None
            ),
            ("/var/lib/containers/storage/overlay", Container, Some("/")),
        ]
    );
}

#[test]
fn network_and_usb_mounts() {
    use MountKind::*;
    assert_eq!(
        summary(&mounts("network-and-usb")),
        [
            ("/", Root, None),
            ("/mnt/nas", Network, None),
            ("/media/share", Network, None),
            ("/home/user/remote", Network, None),
            ("/media/user/USB DRIVE", External, None),
            ("/run/media/user/backup", External, None),
        ]
    );
}

#[test]
fn bind_mounts_keep_the_shortest_mount_point() {
    use MountKind::Root;
    assert_eq!(
        summary(&mounts("bind-mounts")),
        [
            ("/", Root, None),
            ("/srv/exports/data", Root, Some("/data")),
            ("/data", Root, None),
            ("/home/user/projects", Root, Some("/data")),
        ]
    );
}

#[test]
fn mount_points_are_unescaped_and_may_not_be_utf8() {
    let line = b"1 0 8:1 / /a\\040b\\134040\\011\xff rw - ext4 /dev/sda1 rw\n";
    let mounts = parse_mounts(line).unwrap();
    assert_eq!(
        mounts[0].mount_point.as_os_str().as_bytes(),
        b"/a b\\040\t\xff"
    );
}

/// Adds a disk with one partition to a fake `/sys` and `/dev`.
fn disk(fixture: Fixture, path: &str, name: &str, part: &str, removable: &str) -> Fixture {
    let now = SystemTime::now();
    let disk = format!("sys/devices/{path}/block/{name}");
    let fixture = fixture
        .file(&format!("dev/{part}"), 0, now)
        .file(&format!("{disk}/{part}/partition"), 0, now)
        .symlink(
            &format!("sys/class/block/{part}"),
            format!("../../devices/{path}/block/{name}/{part}"),
        );
    fs::write(fixture.root().join(disk).join("removable"), removable).unwrap();
    fixture
}

/// Adds a LUKS or LVM device built on `slave` to a fake `/sys` and `/dev`.
fn mapper(fixture: Fixture, name: &str, label: &str, slave: &str) -> Fixture {
    let device = format!("sys/devices/virtual/block/{name}");
    let fixture = fixture
        .file(&format!("dev/{name}"), 0, SystemTime::now())
        .symlink(&format!("dev/mapper/{label}"), format!("../{name}"))
        .symlink(
            &format!("{device}/slaves/{slave}"),
            format!("../../../../../class/block/{slave}"),
        )
        .symlink(
            &format!("sys/class/block/{name}"),
            format!("../../devices/virtual/block/{name}"),
        );
    fs::write(fixture.root().join(device).join("removable"), "0\n").unwrap();
    fixture
}

#[test]
fn removable_and_usb_disks_are_external_wherever_they_are_mounted() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    // No `usb` in the first path, so that only `removable` can give it away.
    fixture = disk(fixture, "pci0/ata3/host3", "sdb", "sdb1", "1\n");
    fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdc", "sdc1", "0\n");
    fixture = disk(fixture, "pci0/nvme/nvme0", "nvme0n1", "nvme0n1p2", "0\n");
    fixture = mapper(fixture, "dm-0", "usb-luks", "sdc1");
    fixture = mapper(fixture, "dm-1", "lvm-on-usb-luks", "dm-0");
    fixture = mapper(fixture, "dm-2", "internal-luks", "nvme0n1p2");

    let cases = [
        ("/mnt/usb", "ext4", "/dev/sdb1", External),
        ("/mnt/hdd", "ext4", "/dev/sdc1", External),
        ("/mnt/luks", "btrfs", "/dev/mapper/usb-luks", External),
        ("/mnt/lvm", "xfs", "/dev/mapper/lvm-on-usb-luks", External),
        ("/", "ext4", "/dev/mapper/internal-luks", Root),
        ("/boot", "ext4", "/dev/nvme0n1p2", Root),
        ("/pool", "zfs", "tank/data", Root),
        ("/missing", "ext4", "/dev/sdz1", Root),
        ("/tmp", "tmpfs", "tmpfs", Virtual),
        ("/snap/x", "ext4", "/dev/sdb1", Container),
    ];
    let text: String = cases
        .iter()
        .map(|(point, fs_type, source, _)| {
            format!("1 0 0:33 / {point} rw - {fs_type} {source} rw\n")
        })
        .collect();
    let mut mounts = parse_mounts(text.as_bytes()).unwrap();
    assert_eq!(mounts[0].kind, Root, "parsing alone doesn't look at disks");

    let root = fixture.root();
    mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"));
    for (mount, (point, .., kind)) in mounts.iter().zip(cases) {
        assert_eq!(mount.kind, kind, "{point}");
    }
}

#[test]
fn system_running_from_a_usb_disk_stays_root() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    // One system disk: a plain /boot, and / and /home on LUKS.
    for part in ["sdb1", "sdb2", "sdb3"] {
        fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdb", part, "0\n");
    }
    fixture = disk(fixture, "pci0/usb2/2-2/host7", "sdc", "sdc1", "1\n");
    fixture = mapper(fixture, "dm-0", "root", "sdb2");
    fixture = mapper(fixture, "dm-1", "home", "sdb3");

    let mut mounts = parse_mounts(
        b"1 0 8:33 / /mnt/usb rw - ext4 /dev/sdc1 rw\n\
          2 0 253:0 / / rw - ext4 /dev/mapper/root rw\n\
          3 0 253:1 / /home rw - ext4 /dev/mapper/home rw\n\
          4 0 8:17 / /boot rw - ext4 /dev/sdb1 rw\n",
    )
    .unwrap();
    let root = fixture.root();
    mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"));
    assert_eq!(
        summary(&mounts),
        [
            ("/mnt/usb", External, None),
            ("/", Root, None),
            ("/home", Root, None),
            ("/boot", Root, None),
        ]
    );
}

#[test]
fn malformed_mount_line_is_an_error() {
    let error = parse_mounts(b"1 0 8:1 / /mnt rw ext4\n").unwrap_err();
    assert!(error.to_string().contains("/mnt rw ext4"), "{error}");
}

#[test]
fn open_files_from_a_fake_proc() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("gone (deleted)", 5000, now)
        .dir("proc/sys")
        .symlink("proc/10/cwd", "/home/user/project")
        .symlink("proc/10/fd/0", "/dev/null")
        .symlink("proc/10/fd/1", "socket:[123]")
        .symlink("proc/10/fd/2", "/home/user/notes.txt")
        .symlink("proc/20/cwd", "/home/user/project")
        .symlink("proc/20/fd/0", "/home/user/notes.txt")
        .symlink("proc/20/fd/1", "/memfd:buffer (deleted)")
        .dir("proc/30/fd");
    let root = fixture.root();
    let gone = root.join("gone (deleted)");
    let fixture = fixture
        .symlink("proc/10/fd/3", &gone)
        .symlink("proc/20/fd/3", &gone)
        .symlink("proc/20/fd/4", &gone);
    fs::write(root.join("proc/10/comm"), "editor\n").unwrap();
    fs::write(root.join("proc/20/comm"), "my shell\n").unwrap();
    // 30 has no comm: it ended while we were looking.
    let _fixture = fixture.unreadable_dir("proc/40");

    let open = OpenFiles::read(&root.join("proc")).unwrap();
    let both = names(&["editor", "my shell"]);
    assert_eq!((open.read, open.unreadable), (2, 1));
    assert_eq!(open.files[Path::new("/home/user/notes.txt")], both);
    assert_eq!(open.files[Path::new("/dev/null")], names(&["editor"]));
    assert_eq!(open.files.len(), 3);
    assert_eq!(open.working_folders.len(), 1);
    assert_eq!(open.working_folders[Path::new("/home/user/project")], both);
    assert_eq!(open.deleted.len(), 1);
    assert_eq!(open.deleted[0].path, root.join("gone"));
    assert_eq!(open.deleted[0].size, 5000);
    assert_eq!(open.deleted[0].programs, both);
}

#[test]
fn program_with_unreadable_fds_is_counted_but_keeps_its_working_folder() {
    let fixture = Fixture::new().symlink("10/cwd", "/work").dir("10/fd");
    fs::write(fixture.root().join("10/comm"), "daemon\n").unwrap();
    let fixture = fixture.unreadable_dir("10/fd");
    let open = OpenFiles::read(&fixture.root()).unwrap();
    assert_eq!((open.read, open.unreadable), (0, 1));
    assert_eq!(open.working_folders[Path::new("/work")], names(&["daemon"]));
}

#[test]
fn missing_proc_is_an_error() {
    let fixture = Fixture::new();
    let error = OpenFiles::read(&fixture.root().join("proc")).unwrap_err();
    assert!(error.to_string().starts_with("Can't read"), "{error}");
}

/// The real /proc, because only a kernel can show a truly deleted file.
#[test]
fn deleted_file_held_open_by_this_test() {
    let fixture = Fixture::new();
    let path = fixture.root().join("held");
    let mut file = File::create(&path).unwrap();
    file.write_all(&[b'x'; 5000]).unwrap();
    fs::remove_file(&path).unwrap();

    let open = OpenFiles::current().unwrap();
    let held = open.deleted.iter().find(|d| d.path == path).unwrap();
    assert_eq!(held.size, 5000);
    drop(file);
}
