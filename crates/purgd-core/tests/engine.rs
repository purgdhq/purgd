mod common;

use std::collections::HashSet;
use std::fs;
use std::time::SystemTime;

use purgd_core::clean::Step;
use purgd_core::engine::{Choice, Engine, Group};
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

#[test]
fn a_clean_contains_what_is_safe_or_what_was_named() {
    let now = SystemTime::now();
    let fixture = Fixture::new()
        .file("me/.npm/_cacache/a", 3_000_000, now)
        .file("me/.cache/pip/a", 2_000_000, now)
        .file("me/dev/app/Cargo.toml", 10, now)
        .file("me/dev/app/target/a", 5_000_000, now)
        .file("me/dev/other/Cargo.toml", 10, now)
        .file("me/dev/other/target/a", 4_000_000, now)
        .file("me/Documents/a", 9_000_000, now);
    let engine = common::engine(&fixture);
    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let at = |text: &str| report.find(text, &engine.home.path).unwrap();
    let [npm, pip, app, other] = ["npm", "pip", "~/dev/app/target", "~/dev/other/target"].map(at);
    found.review(&report.items[app]).unwrap();

    let report = found.report();
    assert_eq!(report.in_group(Group::Review), [app, other]);
    let sets = |choice: &Choice| (choice.ticked.clone(), choice.confirmed.clone());
    // What was looked at before is offered, but never ticked.
    let choice = report.choose(&[], &[], true);
    assert_eq!(
        (choice.is_all, &*choice.items),
        (true, &[npm, pip, app][..])
    );
    assert_eq!(sets(&choice), ([npm, pip].into(), [app].into()));
    // With --yes only what is Safe moves.
    let choice = report.choose(&[], &[], false);
    assert_eq!((choice.is_all, &*choice.items), (true, &[npm, pip][..]));
    assert_eq!(sets(&choice), ([npm, pip].into(), HashSet::new()));
    // In the same order, and each once.
    let choice = report.choose(&[pip, other, npm, pip], &[other], true);
    assert_eq!(
        (choice.is_all, &*choice.items),
        (false, &[npm, pip, other][..])
    );
    assert_eq!(
        sets(&choice),
        ([npm, pip, other].into(), [app, other].into())
    );
    // Naming one is not looking at it.
    assert!(report.choose(&[app], &[], false).confirmed.is_empty());

    // What the plan counts less is less in every sum.
    let freed = |item: usize| report.items[item].finding.freed;
    let all = [(npm, freed(npm) - 1_000_000), (pip, freed(pip))];
    assert_eq!(found.bytes(&all), freed(npm) + freed(pip) - 1_000_000);
    assert_eq!(found.bytes(&all[1..]), freed(pip));
}

/// Deleting is for good, and other programs use the same Trash.
#[test]
fn only_what_purgd_moved_is_ours() {
    let now = SystemTime::now();
    let trash = "me/.local/share/Trash";
    let fixture = Fixture::new()
        .file("me/.cache/pip/a", 2_000_000, now)
        .file(&format!("{trash}/files/photo"), 5000, now)
        .file(&format!("{trash}/info/photo.trashinfo"), 0, now)
        .file(&format!("{trash}/files/pip"), 5000, now)
        .file(&format!("{trash}/info/pip.trashinfo"), 0, now)
        .file(&format!("{trash}/files/no-info"), 5000, now);
    let engine = common::engine(&fixture);
    let pip = engine.home.path.join(".cache/pip");
    // One of them was even at the same path.
    for (name, path) in [("photo", "/photo"), ("pip", pip.to_str().unwrap())] {
        let info = fixture
            .root()
            .join(format!("{trash}/info/{name}.trashinfo"));
        let text = format!("[Trash Info]\nPath={path}\nDeletionDate=2026-01-01T10:00:00\n");
        fs::write(info, text).unwrap();
    }
    let found = engine.scan(&|_| {}).unwrap();
    let choice = found.report().choose(&[], &[], false);
    let plan = found.plan(&choice.items.into_iter().collect(), &HashSet::new());
    engine.clean(&plan, &mut |_| {}).unwrap();

    let all = engine.trash().unwrap();
    let ours: Vec<_> = all.iter().filter(|item| item.is_ours()).collect();
    assert_eq!(ours.len(), 1, "{all:#?}");
    assert_eq!(
        (&ours[0].path, ours[0].name.as_deref()),
        (&pip, Some("pip cache"))
    );
    engine.delete(&ours, &mut |_| {}).unwrap();
    let left = engine.trash().unwrap();
    assert!(
        left.len() >= 2 && left.iter().all(|item| !item.is_ours()),
        "{left:#?}"
    );
    for name in ["photo", "pip", "no-info"] {
        assert!(
            fixture
                .root()
                .join(format!("{trash}/files/{name}"))
                .exists(),
            "{name}"
        );
    }
}

/// Everything else counts on the numbers of the items, so they have to change together.
#[test]
fn items_are_in_the_order_of_their_paths() {
    let now = SystemTime::now();
    let mut fixture = Fixture::new()
        .file("me/.npm/_cacache/a", 3_000_000, now)
        .file("me/.cache/pip/a", 1_000_000, now)
        .file("me/Downloads/a", 1_000_000, now);
    for i in 10..30 {
        fixture = fixture
            .file(&format!("me/dev/{i}/Cargo.toml"), 10, now)
            .file(&format!("me/dev/{i}/target/a"), 1_000_000 + i * 10_000, now)
            // One that is inside another.
            .file(&format!("me/dev/{i}/node_modules/x/package.json"), 10, now)
            .file(&format!("me/dev/{i}/package.json"), 10, now);
    }
    let engine = common::engine(&fixture);
    let me = &engine.home.path;
    fs::create_dir(me.join(".cache/pip/inner")).unwrap();
    fs::hard_link(me.join(".npm/_cacache/a"), me.join(".cache/pip/inner/b")).unwrap();
    let rules = me.join(".config/purgd/rules.toml");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let inner = "[[entry]]\npath = '~/.cache/pip/inner'\nverdict = 'safe'\n";
    fs::write(rules, inner).unwrap();
    let engine = common::engine(&fixture);

    let found = engine.scan(&|_| {}).unwrap();
    let report = found.report();
    let paths: Vec<_> = report.items.iter().map(|item| &item.finding.path).collect();
    assert!(paths.len() > 40 && paths.is_sorted(), "{paths:#?}");
    for item in &report.items {
        let outer = item
            .finding
            .outer
            .map(|outer| &report.items[outer].finding.path);
        assert!(outer.is_none_or(|outer| item.finding.path.starts_with(outer)));
        let at = report
            .find(&item.finding.path.to_string_lossy(), me)
            .unwrap();
        assert_eq!(report.items[at].finding.path, item.finding.path);
    }
    let at = |path: &str| report.find(path, me).unwrap();
    let [npm, pip, inner] = ["~/.npm/_cacache", "~/.cache/pip", "~/.cache/pip/inner"].map(at);
    assert_eq!(report.items[inner].finding.outer, Some(pip));

    // The file with two names is only free again if both go.
    let file = common::disk(&me.join(".npm/_cacache/a"));
    let ready = |items: &[usize]| -> Vec<_> {
        let items = items.iter();
        items
            .map(|item| (*item, report.items[*item].finding.freed))
            .collect()
    };
    let alone = found.bytes(&ready(&[npm])) + found.bytes(&ready(&[inner]));
    assert_eq!(found.bytes(&ready(&[npm, inner])), alone + file);
    let plan = found.plan(
        &[at("~/dev/17/target")].into(),
        &[at("~/dev/17/target")].into(),
    );
    assert_eq!(plan.items.len(), 1);
    assert_eq!(
        (&plan.items[0].path, &plan.items[0].step),
        (&me.join("dev/17/target"), &Step::Ready)
    );
}
