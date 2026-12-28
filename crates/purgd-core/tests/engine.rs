use purgd_core::engine::Engine;
use purgd_core::platform::{Home, Space, parse_mounts};
use purgd_fixtures::Fixture;

/// Nothing is scanned here, so the made-up mounts can have real names.
#[test]
fn every_disk_and_every_zfs_dataset_counts_once() {
    for (mounts, expected) in [
        (
            "1 0 0:30 / / rw - zfs rpool/root rw
2 1 0:31 / /home rw - zfs rpool/home rw
3 1 0:31 /me /srv rw - zfs rpool/home rw
4 1 0:32 / /var rw - zfs tank/var rw
",
            111,
        ),
        (
            "1 0 0:30 /@ / rw - btrfs /dev/a rw,subvol=/@
2 1 0:30 /@home /home rw - btrfs /dev/a rw,subvol=/@home
3 1 8:2 / /var rw - ext4 /dev/b rw
",
            101,
        ),
    ] {
        let home = Home::new(Fixture::new().root());
        let mut engine = Engine::new(home, parse_mounts(mounts.as_bytes()).unwrap()).unwrap();
        engine.space = |path| {
            let used = match path.to_str()? {
                "/" => 1,
                "/home" => 10,
                "/var" => 100,
                _ => return None,
            };
            Some(Space {
                used,
                reserved: 0,
                available: 0,
            })
        };
        assert_eq!(engine.used().1, expected, "{mounts}");
    }
}
