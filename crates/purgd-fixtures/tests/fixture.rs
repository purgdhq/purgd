use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use purgd_fixtures::{Fixture, Marker};

fn long_ago() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)
}

#[test]
fn folders() {
    let fixture = Fixture::new().dir("a/b");
    assert!(fixture.root().join("a/b").is_dir());
}

#[test]
fn file_has_size_time_and_real_bytes() {
    let fixture = Fixture::new().file("cache/data", 100_000, long_ago());
    let path = fixture.root().join("cache/data");
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.len(), 100_000);
    assert_eq!(meta.modified().unwrap(), long_ago());
    assert_eq!(fs::read(&path).unwrap(), vec![b'x'; 100_000]);
}

#[test]
fn sparse_file_has_size_and_time_but_little_disk_use() {
    let size = 10 * 1024 * 1024 * 1024;
    let fixture = Fixture::new().sparse_file("big", size, long_ago());
    let meta = fs::symlink_metadata(fixture.root().join("big")).unwrap();
    assert_eq!(meta.len(), size);
    assert_eq!(meta.modified().unwrap(), long_ago());
    assert!(meta.blocks() * 512 < 1024 * 1024);
}

#[test]
fn symlinks_keep_their_target() {
    let fixture = Fixture::new()
        .file("dir/file", 1, long_ago())
        .symlink("to-file", "dir/file")
        .symlink("to-dir", "dir")
        .symlink("dangling", "missing")
        .symlink_outside("to-outside");
    let outside = fixture.outside();

    for (name, target) in [
        ("to-file", Path::new("dir/file")),
        ("to-dir", Path::new("dir")),
        ("dangling", Path::new("missing")),
        ("to-outside", outside.as_path()),
    ] {
        let link = fixture.root().join(name);
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink(), "{name}");
        assert_eq!(fs::read_link(&link).unwrap(), target, "{name}");
    }
    assert!(fixture.root().join("to-file").is_file());
    assert!(fixture.root().join("to-dir").is_dir());
    assert!(!fixture.root().join("dangling").exists());
    assert!(!outside.starts_with(fixture.root()));
    assert!(outside.join("outside.txt").is_file());
}

#[test]
fn hardlinks_share_one_file() {
    let fixture = Fixture::new()
        .file("one", 10, long_ago())
        .hardlink("sub/two", "one");
    let one = fs::symlink_metadata(fixture.root().join("one")).unwrap();
    let two = fs::symlink_metadata(fixture.root().join("sub/two")).unwrap();
    assert_eq!((one.nlink(), two.nlink()), (2, 2));
    assert_eq!((one.dev(), one.ino()), (two.dev(), two.ino()));
}

/// Fails as root, which ignores permissions.
#[test]
fn unreadable_folder_refuses_to_list() {
    let fixture = Fixture::new()
        .file("locked/secret", 1, long_ago())
        .unreadable_dir("locked");
    let path = fixture.root().join("locked");
    assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0);
    let error = fs::read_dir(&path).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
}

#[test]
fn project_markers() {
    let fixture = Fixture::new()
        .project("app", Marker::Git)
        .project("app", Marker::Cargo)
        .project("web", Marker::Npm);
    assert!(fixture.root().join("app/.git").is_dir());
    assert!(fixture.root().join("app/Cargo.toml").is_file());
    assert!(fixture.root().join("web/package.json").is_file());
}

#[test]
fn drop_removes_everything_even_nested_unreadable_folders() {
    let fixture = Fixture::new()
        .file("outer/inner/file", 1, long_ago())
        .unreadable_dir("outer/inner")
        .unreadable_dir("outer");
    let temp = fixture.root().parent().unwrap().to_owned();
    assert!(temp.exists());
    drop(fixture);
    assert!(!temp.exists());
}

#[test]
#[should_panic(expected = "must be relative")]
fn rejects_parent_paths() {
    let _ = Fixture::new().file("../escape", 1, long_ago());
}

#[test]
#[should_panic(expected = "must be relative")]
fn rejects_absolute_paths() {
    let _ = Fixture::new().dir("/purgd-fixture-escape");
}

#[test]
#[should_panic(expected = "goes through a symlink")]
fn rejects_paths_through_symlinks() {
    let _ = Fixture::new()
        .symlink_outside("link")
        .file("link/escape", 1, long_ago());
}
