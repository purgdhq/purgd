use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use purgd_core::platform::{
    Distro, Family, FileId, Mount, MountKind, OpenFiles, PlatformError, mark_removable,
    parse_mounts,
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
    mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"), |_| None);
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
    mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"), |_| None);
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

/// Kinds of the mounts in `lines` after looking at the fixture's `sys` and `dev`.
fn kinds(fixture: &Fixture, lines: &[&str]) -> Vec<MountKind> {
    let mut mounts = parse_mounts(lines.join("\n").as_bytes()).unwrap();
    let root = fixture.root();
    mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"), |_| None);
    mounts.iter().map(|m| m.kind).collect()
}

/// Adds a loop device for the disk image `file` to a fake `/sys` and `/dev`.
fn loop_device(fixture: Fixture, name: &str, file: &str) -> Fixture {
    let device = format!("sys/devices/virtual/block/{name}");
    let fixture = fixture
        .file(&format!("dev/{name}"), 0, SystemTime::now())
        .dir(&format!("{device}/loop"))
        .symlink(
            &format!("sys/class/block/{name}"),
            format!("../../devices/virtual/block/{name}"),
        );
    let device = fixture.root().join(device);
    fs::write(device.join("removable"), "0\n").unwrap();
    fs::write(device.join("loop/backing_file"), format!("{file}\n")).unwrap();
    fixture
}

#[test]
fn root_folder_is_root_whatever_its_type() {
    let mounts = parse_mounts(
        b"1 0 0:50 / / rw - overlay overlay rw,lowerdir=/a,upperdir=/b\n\
          2 1 0:51 / /var/lib/x/merged rw - overlay overlay rw\n\
          3 1 7:0 / /opt/image ro - squashfs /dev/loop0 ro\n",
    )
    .unwrap();
    use MountKind::*;
    assert_eq!(
        mounts.iter().map(|m| m.kind).collect::<Vec<_>>(),
        [Root, Container, Container]
    );
}

#[test]
fn disk_images_belong_to_the_disk_that_holds_them() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    fixture = disk(fixture, "pci0/nvme/nvme0", "nvme0n1", "nvme0n1p2", "0\n");
    fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdb", "sdb1", "0\n");
    fixture = loop_device(fixture, "loop0", "/mnt/usb/disk image.img");
    fixture = loop_device(fixture, "loop1", "/mnt/usb/gone.img (deleted)");
    fixture = loop_device(fixture, "loop2", "/home/user/disk.img");
    fixture = loop_device(fixture, "loop3", "/mnt/image/nested.img");
    fixture = loop_device(fixture, "loop4", "/tmp/disk.img");
    assert_eq!(
        kinds(
            &fixture,
            &[
                "1 0 0:1 / / rw - ext4 /dev/nvme0n1p2 rw",
                "2 0 0:2 / /mnt/usb rw - ext4 /dev/sdb1 rw",
                "3 0 0:3 / /mnt/image rw - ext4 /dev/loop0 rw",
                "4 0 0:4 / /mnt/gone rw - ext4 /dev/loop1 rw",
                "5 0 0:5 / /mnt/internal rw - ext4 /dev/loop2 rw",
                "6 0 0:6 / /mnt/nested rw - ext4 /dev/loop3 rw",
                "7 0 0:7 / /tmp rw - tmpfs tmpfs rw",
                "8 0 0:8 / /mnt/memory rw - ext4 /dev/loop4 rw",
            ]
        ),
        [
            Root, External, External, External, Root, External, Virtual, Root
        ]
    );
}

#[test]
fn disk_images_stored_on_each_other_end_and_stay_root() {
    let mut fixture = Fixture::new();
    fixture = loop_device(fixture, "loop0", "/mnt/b/a.img");
    fixture = loop_device(fixture, "loop1", "/mnt/a/b.img");
    let lines = [
        "1 0 0:1 / /mnt/a rw - ext4 /dev/loop0 rw",
        "2 0 0:2 / /mnt/b rw - ext4 /dev/loop1 rw",
    ];
    assert_eq!(kinds(&fixture, &lines), [MountKind::Root; 2]);
}

#[test]
fn btrfs_uses_all_its_disks() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    fixture = disk(fixture, "pci0/nvme/nvme0", "nvme0n1", "nvme0n1p2", "0\n");
    fixture = disk(fixture, "pci0/ata1/host1", "sda", "sda1", "0\n");
    fixture = disk(fixture, "pci0/ata2/host2", "sdb", "sdb1", "0\n");
    fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdc", "sdc1", "0\n");
    fixture = fixture.dir("sys/fs/btrfs/features");
    for (fsid, device) in [("one", "sda1"), ("one", "sdc1"), ("two", "sdb1")] {
        fixture = fixture.symlink(
            &format!("sys/fs/btrfs/{fsid}/devices/{device}"),
            format!("../../../../class/block/{device}"),
        );
    }
    let data = [
        "2 0 0:2 / /data rw - btrfs /dev/sda1 rw",
        "3 0 0:3 / /other rw - btrfs /dev/sdb1 rw",
    ];
    let nvme = "1 0 0:1 / / rw - ext4 /dev/nvme0n1p2 rw";
    assert_eq!(
        kinds(&fixture, &[nvme, data[0], data[1]]),
        [Root, External, Root]
    );
    // The same USB disk is part of the system when `/` is on that filesystem.
    let system = "1 0 0:2 /@ / rw - btrfs /dev/sda1 rw,subvol=/@";
    assert_eq!(kinds(&fixture, &[system, data[0]]), [Root, Root]);
}

#[test]
fn disks_in_thunderbolt_enclosures_are_external() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    fixture = disk(
        fixture,
        "pci0/0:1/0:2/nvme/nvme1",
        "nvme1n1",
        "nvme1n1p1",
        "0\n",
    );
    fixture = disk(
        fixture,
        "pci0/0:3/nvme/nvme2",
        "nvme2n1",
        "nvme2n1p1",
        "0\n",
    );
    let devices = fixture.root().join("sys/devices/pci0");
    fs::write(devices.join("0:1/removable"), "removable\n").unwrap();
    fs::write(devices.join("0:3/removable"), "fixed\n").unwrap();
    let lines = [
        "1 0 0:1 / /mnt/a rw - ext4 /dev/nvme1n1p1 rw",
        "2 0 0:2 / /mnt/b rw - ext4 /dev/nvme2n1p1 rw",
    ];
    assert_eq!(kinds(&fixture, &lines), [External, Root]);
}

#[test]
fn overlay_is_on_the_disks_of_its_layers() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdb", "sdb1", "0\n");
    fixture = disk(fixture, "pci0/usb2/2-2/host7", "sdc", "sdc1", "0\n");
    fixture = loop_device(fixture, "loop0", "/run/live/system.squashfs");
    let other = "9 0 0:9 / /mnt/other rw - ext4 /dev/sdc1 rw";

    // An immutable distro on USB disk sdb: /var must stay Root.
    for layers in [
        "lowerdir=/none::/sysroot/objects",
        "lowerdir=relative:/none,upperdir=/sysroot/upper,workdir=/sysroot/work",
        "lowerdir+=/none,datadir+=/sysroot/objects",
        "lowerdir=/none:/sysroot/a\\134:b",
    ] {
        let root = format!("1 0 0:1 / / rw - overlay overlay rw,{layers}");
        let lines = [
            &root,
            "2 0 0:2 / /sysroot rw - ext4 /dev/sdb1 rw",
            "3 0 0:2 /var /var rw - ext4 /dev/sdb1 rw",
            other,
        ];
        assert_eq!(
            kinds(&fixture, &lines),
            [Root, Root, Root, External],
            "{layers}"
        );
    }

    // A live USB: the layer is an image on the USB disk, below a tmpfs.
    let lines = [
        "1 0 0:1 / / rw - overlay overlay rw,lowerdir=/run/base,upperdir=/run/upper",
        "2 0 0:2 / /run rw - tmpfs tmpfs rw",
        "3 0 0:3 / /run/live ro - vfat /dev/sdb1 ro",
        "4 0 0:4 / /run/base ro - squashfs /dev/loop0 ro",
        "5 0 0:5 / /mnt/data rw - ext4 /dev/sdb1 rw",
        other,
    ];
    assert_eq!(
        kinds(&fixture, &lines),
        [Root, Virtual, Virtual, Container, Root, External]
    );
}

#[test]
fn overlay_with_layers_out_of_sight_ends() {
    let fixture = Fixture::new().dir("sys").dir("dev");
    let line = "1 0 0:1 / / rw - overlay overlay rw,lowerdir=/host/a,upperdir=/host/b";
    assert_eq!(kinds(&fixture, &[line]), [MountKind::Root]);
}

#[test]
fn nvme_multipath_disks_are_judged_by_their_controllers() {
    use MountKind::*;
    let mut fixture = Fixture::new().dir("sys/class/nvme-subsystem");
    for (n, attribute) in [("0", "fixed\n"), ("1", "removable\n")] {
        let subsystem = format!("sys/devices/virtual/nvme-subsystem/nvme-subsys{n}");
        let part = format!("nvme{n}n1p1");
        let now = SystemTime::now();
        fixture = fixture
            .file(&format!("dev/{part}"), 0, now)
            .file(&format!("{subsystem}/nvme{n}n1/{part}/partition"), 0, now)
            .symlink(
                &format!("sys/class/block/{part}"),
                format!("../../devices/virtual/nvme-subsystem/nvme-subsys{n}/nvme{n}n1/{part}"),
            )
            .symlink(
                &format!("{subsystem}/subsystem"),
                "../../../../class/nvme-subsystem",
            )
            .dir(&format!("sys/devices/pci0/0:{n}/nvme/nvme{n}"))
            .symlink(
                &format!("{subsystem}/nvme{n}"),
                format!("../../../pci0/0:{n}/nvme/nvme{n}"),
            );
        let port = fixture.root().join(format!("sys/devices/pci0/0:{n}"));
        fs::write(port.join("removable"), attribute).unwrap();
    }
    let lines = [
        "1 0 0:1 / /mnt/internal rw - ext4 /dev/nvme0n1p1 rw",
        "2 0 0:2 / /mnt/enclosure rw - ext4 /dev/nvme1n1p1 rw",
    ];
    assert_eq!(kinds(&fixture, &lines), [Root, External]);
}

#[test]
fn zfs_is_on_the_disks_of_its_pool() {
    use MountKind::*;
    let mut fixture = Fixture::new();
    fixture = disk(fixture, "pci0/nvme/nvme0", "nvme0n1", "nvme0n1p2", "0\n");
    fixture = disk(fixture, "pci0/ata1/host1", "sda", "sda1", "0\n");
    fixture = disk(fixture, "pci0/usb2/2-1/host6", "sdb", "sdb1", "0\n");
    fixture = fixture.symlink("dev/disk/by-id/usb-DISK-part1", "../../sdb1");
    let list_pool = |pool: &str| {
        let devices = match pool {
            "internal" => "\t/dev/sda1\t931G\n",
            "usb" => {
                "\tmirror-0\t928G\n\t/dev/sda1\t931G\n\t/dev/disk/by-id/usb-DISK-part1\t931G\n"
            }
            "partly" => "\t/dev/sdb1\t931G\n\t/dev/missing\t931G\n",
            _ => return None,
        };
        Some(format!("{pool}\t928G\n{devices}"))
    };
    let mark = |lines: &str| -> Vec<_> {
        let mut mounts = parse_mounts(lines.as_bytes()).unwrap();
        let root = fixture.root();
        mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"), list_pool);
        mounts.iter().map(|m| (m.kind, m.disks_known)).collect()
    };
    assert_eq!(
        mark(
            "1 0 0:1 / / rw - ext4 /dev/nvme0n1p2 rw\n\
             2 0 0:2 / /a rw - zfs internal/data rw\n\
             3 0 0:3 / /b rw - zfs usb rw\n\
             4 0 0:4 / /c rw - zfs partly/data rw\n\
             5 0 0:5 / /d rw - zfs unlisted/data rw\n"
        ),
        [
            (Root, true),
            (Root, true),
            (External, true),
            (Root, false),
            (Root, false)
        ]
    );
    // A system on that pool keeps its other mounts.
    assert_eq!(
        mark(
            "1 0 0:1 / / rw - zfs usb/ROOT/os rw\n\
             2 0 0:2 / /home rw - zfs usb/home rw\n\
             3 0 0:3 / /boot rw - ext4 /dev/sdb1 rw\n"
        ),
        [(Root, true); 3]
    );
}

#[test]
fn zpool_is_asked_once_per_mounted_pool() {
    let fixture = Fixture::new().dir("sys").dir("dev");
    let root = fixture.root();
    let asked = |lines: &str| {
        let asked = RefCell::new(Vec::new());
        let mut mounts = parse_mounts(lines.as_bytes()).unwrap();
        mark_removable(&mut mounts, &root.join("sys"), &root.join("dev"), |pool| {
            asked.borrow_mut().push(pool.to_owned());
            None
        });
        asked.into_inner()
    };
    assert!(asked("1 0 0:1 / / rw - ext4 /dev/sda1 rw").is_empty());
    let zfs = "1 0 0:1 / /a rw - zfs tank/a rw\n2 0 0:2 / /b rw - zfs tank/b rw";
    assert_eq!(asked(zfs), ["tank"]);
}

#[test]
fn malformed_mount_line_is_an_error() {
    let error = parse_mounts(b"1 0 8:1 / /mnt rw ext4\n").unwrap_err();
    assert!(error.to_string().contains("/mnt rw ext4"), "{error}");
}

/// Adds a program to a fake proc tree, in the same mount namespace as `self`.
fn program(fixture: Fixture, pid: &str, name: &str, maps: &str) -> Fixture {
    let fixture = fixture
        .dir(&format!("{pid}/fd"))
        .symlink(&format!("{pid}/ns/mnt"), "mnt:[1]");
    let dir = fixture.root().join(pid);
    fs::write(dir.join("comm"), format!("{name}\n")).unwrap();
    fs::write(dir.join("maps"), maps).unwrap();
    fixture
}

fn fake_proc() -> Fixture {
    Fixture::new().symlink("self/ns/mnt", "mnt:[1]").dir("sys")
}

fn used_files(open: &OpenFiles) -> Vec<&str> {
    open.files.keys().map(|p| p.to_str().unwrap()).collect()
}

#[test]
fn open_files_from_a_fake_proc() {
    let fixture = program(fake_proc(), "10", "editor", "");
    let fixture =
        program(fixture, "20", "my shell", "").file("gone (deleted)", 5000, SystemTime::now());
    let gone = fixture.root().join("gone (deleted)");
    let fixture = fixture
        .symlink("10/cwd", "/home/user/project")
        .symlink("10/exe", "/usr/bin/editor")
        .symlink("10/fd/0", "/dev/null")
        .symlink("10/fd/1", "socket:[123]")
        .symlink("10/fd/2", "/home/user/notes.txt")
        .symlink("10/fd/3", &gone)
        .symlink("20/cwd", "/home/user/project")
        .symlink("20/fd/0", "/home/user/notes.txt")
        .symlink("20/fd/1", "/memfd:buffer (deleted)")
        .symlink("20/fd/3", &gone)
        .symlink("20/fd/4", &gone)
        // Has no comm: it ended while we were looking.
        .symlink("30/ns/mnt", "mnt:[1]")
        .unreadable_dir("40");

    let open = OpenFiles::read(&fixture.root()).unwrap();
    let both = names(&["editor", "my shell"]);
    assert_eq!(
        (open.read, open.unreadable, open.other_namespace),
        (2, 1, 0)
    );
    assert_eq!(
        used_files(&open),
        [
            "/dev/null",
            "/home/user/notes.txt",
            gone.to_str().unwrap(),
            "/usr/bin/editor",
        ]
    );
    assert_eq!(open.files[Path::new("/home/user/notes.txt")], both);
    assert_eq!(open.files[Path::new("/usr/bin/editor")], names(&["editor"]));
    assert_eq!(open.working_folders.len(), 1);
    assert_eq!(open.working_folders[Path::new("/home/user/project")], both);
    assert_eq!(open.deleted.len(), 1);
    assert_eq!(open.deleted[0].path, fixture.root().join("gone"));
    assert_eq!(open.deleted[0].size, Some(5000));
    assert_eq!(open.deleted[0].programs, both);
}

#[test]
fn mapped_files_are_in_use() {
    let maps = "\
55d0-55d1 r--p 00000000 103:02 100                        /home/user/my app/run
55d1-55d2 r-xp 00001000 103:02 100                        /home/user/my app/run
55d2-55d3 r--p 00000000 103:02 101                        /home/user/new\\012line
55d3-55d4 rw-p 00000000 00:00 0                           [heap]
55d4-55d5 rw-p 00000000 00:00 0
55d5-55d6 rw-s 00000000 00:01 7                           /memfd:buffer (deleted)
55d6-55d7 rw-s 00000000 00:01 8                           /SYSV00000000 (deleted)
55d7-55d8 rw-s 00000000 00:01 9                           /dev/zero (deleted)
55d8-55d9 r-xp 00000000 103:02 102                        /usr/lib/old.so (deleted)
55d9-55da rw-p 00000000 00:00 0                           [stack]
";
    let fixture = program(fake_proc(), "10", "app", maps);
    let fixture = program(fixture, "20", "tool", maps);
    let open = OpenFiles::read(&fixture.root()).unwrap();
    assert_eq!(
        used_files(&open),
        [
            "/home/user/my app/run",
            "/home/user/new\nline",
            "/usr/lib/old.so (deleted)",
        ]
    );
    assert_eq!(open.deleted.len(), 1);
    assert_eq!(open.deleted[0].path, Path::new("/usr/lib/old.so"));
    assert_eq!(open.deleted[0].size, None);
    assert_eq!(open.deleted[0].programs, names(&["app", "tool"]));
}

#[test]
fn deleted_file_both_open_and_mapped_is_listed_once() {
    let fixture = fake_proc().file("gone (deleted)", 10, SystemTime::now());
    let gone = fixture.root().join("gone (deleted)");
    let inode = fs::metadata(&gone).unwrap().ino();
    let maps = format!("1-2 r--p 0 08:01 {inode}   {}\n", gone.display());
    let fixture = program(fixture, "10", "mapper", &maps);
    let fixture = program(fixture, "20", "opener", "").symlink("20/fd/3", &gone);
    let open = OpenFiles::read(&fixture.root()).unwrap();
    assert_eq!(open.deleted.len(), 1);
    assert_eq!(open.deleted[0].size, Some(10));
    assert_eq!(open.deleted[0].programs, names(&["mapper", "opener"]));
}

#[test]
fn programs_in_another_mount_namespace_are_identified_by_file() {
    let now = SystemTime::now();
    let mut fixture = program(fake_proc(), "10", "host", "")
        .file("shared", 1, now)
        .file("library", 1, now)
        .file("server", 1, now)
        .dir("work");
    let root = fixture.root();
    let id = |name: &str| FileId::from(&fs::metadata(root.join(name)).unwrap());
    fixture = fixture.symlink("10/fd/0", root.join("shared"));
    // 20 can be identified in full; the mapped library of 30 can't.
    for pid in ["20", "30"] {
        fixture = fixture
            .symlink(&format!("{pid}/ns/mnt"), "mnt:[2]")
            .symlink(&format!("{pid}/cwd"), root.join("work"))
            .symlink(&format!("{pid}/exe"), root.join("server"))
            .symlink(&format!("{pid}/fd/0"), root.join("shared"))
            .symlink(
                &format!("{pid}/map_files/400000-7f0000401000"),
                root.join("library"),
            );
        let dir = root.join(pid);
        fs::write(dir.join("comm"), format!("app {pid}\n")).unwrap();
        let maps = "00400000-7f0000401000 r-xp 0 08:01 5   /app/library\n";
        fs::write(dir.join("maps"), maps).unwrap();
    }
    let _fixture = fixture.unreadable_dir("30/map_files");

    let open = OpenFiles::read(&root).unwrap();
    assert_eq!(
        (open.read, open.unreadable, open.other_namespace),
        (2, 0, 1)
    );
    assert_eq!(
        open.by_id[&id("shared")],
        names(&["host", "app 20", "app 30"])
    );
    assert_eq!(open.by_id[&id("server")], names(&["app 20", "app 30"]));
    assert_eq!(open.by_id[&id("work")], names(&["app 20", "app 30"]));
    assert_eq!(open.by_id[&id("library")], names(&["app 20"]));
    assert_eq!(used_files(&open), [root.join("shared").to_str().unwrap()]);
    assert!(open.working_folders.is_empty());
}

#[test]
fn deleted_mapped_file_has_a_size_when_the_kernel_shows_it() {
    let maps = "1000-2000 r-xp 0 08:01 5   /usr/lib/old.so (deleted)\n";
    let fixture = program(fake_proc(), "10", "app", maps).file("old", 700, SystemTime::now());
    let old = fixture.root().join("old");
    let fixture = fixture.symlink("10/map_files/1000-2000", old);
    let open = OpenFiles::read(&fixture.root()).unwrap();
    assert_eq!(open.deleted.len(), 1);
    assert_eq!(open.deleted[0].size, Some(700));
}

#[test]
fn program_with_unreadable_fds_is_counted_but_keeps_the_rest() {
    let maps = "1-2 r-xp 0 08:01 5   /usr/lib/a.so\n";
    let fixture = program(fake_proc(), "10", "daemon", maps)
        .symlink("10/cwd", "/work")
        .unreadable_dir("10/fd");
    let open = OpenFiles::read(&fixture.root()).unwrap();
    assert_eq!((open.read, open.unreadable), (0, 1));
    assert_eq!(open.working_folders[Path::new("/work")], names(&["daemon"]));
    assert_eq!(used_files(&open), ["/usr/lib/a.so"]);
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
    assert_eq!(held.size, Some(5000));
    drop(file);

    let own_executable = std::env::current_exe().unwrap();
    assert!(open.files.contains_key(&own_executable));
    let id = FileId::from(&fs::metadata(&own_executable).unwrap());
    assert!(open.by_id.contains_key(&id));
}
