use std::time::SystemTime;

use purgd_fixtures::Fixture;

#[test]
fn drop_removes_everything_even_nested_unreadable_folders() {
    let fixture = Fixture::new()
        .file("outer/inner/file", 1, SystemTime::now())
        .unreadable_dir("outer/inner")
        .unreadable_dir("outer");
    let temp = fixture.root().parent().unwrap().to_owned();
    assert!(temp.exists());
    drop(fixture);
    assert!(!temp.exists());
}

#[test]
fn rejects_absolute_and_parent_paths() {
    // Nor through a symlink: tests must never write outside their temp dir.
    for path in ["/purgd-fixture-escape", "../escape", "link/escape"] {
        let fixture = || Fixture::new().symlink_outside("link");
        let result = std::panic::catch_unwind(|| fixture().dir(path));
        assert!(result.is_err(), "{path}");
    }
}
