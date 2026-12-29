use std::fs;
use std::time::SystemTime;

use purgd_core::engine::Engine;
use purgd_core::platform::{Home, Space, parse_mounts};
use purgd_fixtures::Fixture;

#[test]
fn a_drive_that_is_not_scanned_is_not_called_external() {
    let mounts = "1 0 8:1 / / rw - ext4 /dev/sda1 rw
2 1 8:2 / /data rw - ext4 /dev/sda2 rw
3 1 0:9 / /mnt/nas rw - nfs nas:/x rw
";
    let home = Home::new(Fixture::new().root());
    let engine = Engine::new(home, parse_mounts(mounts.as_bytes()).unwrap()).unwrap();
    for (path, start) in [
        (
            "/data/x",
            "/data/x is on a separate drive that purgd doesn't scan.",
        ),
        (
            "/mnt/nas",
            "/mnt/nas is on a network drive that purgd doesn't scan.",
        ),
        ("/etc", "purgd always scans everything"),
    ] {
        let error = engine.not_scanned(path.as_ref()).to_string();
        assert!(error.starts_with(start), "{error}");
    }
    let command = engine.not_scanned("/a b;c".as_ref()).command;
    assert_eq!(command, "purgd explain '/a b;c'");
}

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

/// Created in both orders, as filesystems list the oldest first, the newest first or in no order.
#[test]
fn equal_ones_inside_an_item_are_listed_by_name() {
    let names: Vec<_> = (10..30).map(|i| format!("file-{i}")).collect();
    let add = |fixture: Fixture, path: String| fixture.file(&path, 5000, SystemTime::now());
    let first = names.iter().map(|name| format!("me/.cache/pip/{name}"));
    let last = names.iter().rev();
    let last = last.map(|name| format!("me/.cache/yarn/{name}"));
    let fixture = first.chain(last).fold(Fixture::new(), add);
    let mut engine = Engine::new(Home::new(fixture.root().join("me")), Vec::new()).unwrap();
    engine.root = fixture.root();
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    assert_eq!(report.items.len(), 2);
    for item in &report.items {
        let details = found.explain(item, &|_| {}).unwrap();
        let inside: Vec<_> = details.inside.into_iter().map(|inner| inner.name).collect();
        assert_eq!(inside, names);
    }
}

#[test]
fn equal_ones_in_the_trash_are_listed_by_path() {
    let now = SystemTime::now();
    let fixture = Fixture::new();
    let home = Home::new(fixture.root().join("me"));
    let engine = Engine::new(home, Vec::new()).unwrap();
    // Both names give the same id, and only a space comes before a dot.
    let mut fixture = fixture;
    for (name, path) in [("x 1", "/z"), ("x.1", "/a"), ("y", "/b")] {
        let info = format!("me/.local/share/Trash/info/{name}.trashinfo");
        fixture = fixture
            .file(&format!("me/.local/share/Trash/files/{name}"), 5000, now)
            .file(&info, 0, now);
        let text = format!("[Trash Info]\nPath={path}\nDeletionDate=2026-12-01T10:00:00\n");
        fs::write(fixture.root().join(info), text).unwrap();
    }
    let trash = engine.trash().unwrap();
    let list = trash
        .iter()
        .map(|item| (item.path.to_str().unwrap(), &*item.id));
    let list: Vec<_> = list.collect();
    assert_eq!(list, [("/a", "x-1"), ("/b", "y"), ("/z", "x-1-2")]);
}
