//! Fake folder trees for tests, built in a temp dir and removed on drop.
//!
//! ```
//! use purgd_fixtures::{Fixture, Marker};
//! use std::time::{Duration, SystemTime};
//!
//! let last_month = SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
//! let fixture = Fixture::new()
//!     .project("app", Marker::Cargo)
//!     .file("app/target/debug/app", 4096, last_month)
//!     .symlink("latest", "app/target/debug/app");
//! assert!(fixture.root().join("app/Cargo.toml").is_file());
//! ```
//!
//! Paths are relative to [`Fixture::root`] and missing parent folders are
//! created. Methods panic on any error, on `..` or absolute paths, and on paths
//! that go through a symlink, so a fixture can never write outside its temp dir.

use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use tempfile::TempDir;

/// What makes a folder look like a project.
#[derive(Clone, Copy, Debug)]
pub enum Marker {
    /// An empty `.git/` folder.
    Git,
    /// A `Cargo.toml` file.
    Cargo,
    /// A `package.json` file.
    Npm,
}

pub struct Fixture {
    temp: TempDir,
    unreadable: Vec<PathBuf>,
}

impl Fixture {
    #[expect(clippy::new_without_default, reason = "creates folders on disk")]
    pub fn new() -> Self {
        let fixture = Self {
            temp: tempfile::tempdir().expect("create temp dir"),
            unreadable: Vec::new(),
        };
        fs::create_dir(fixture.root()).expect("create fixture root");
        fs::create_dir(fixture.outside()).expect("create outside folder");
        fs::write(fixture.outside().join("outside.txt"), "outside").expect("write outside.txt");
        fixture
    }

    /// The top of the tree.
    pub fn root(&self) -> PathBuf {
        self.temp.path().join("root")
    }

    /// A folder next to the tree, holding `outside.txt`. Scans and cleanups of
    /// [`root`](Self::root) must never reach it.
    pub fn outside(&self) -> PathBuf {
        self.temp.path().join("outside")
    }

    pub fn dir(self, path: &str) -> Self {
        fs::create_dir_all(self.resolve(path)).unwrap_or_else(|e| panic!("create {path}: {e}"));
        self
    }

    /// A file of `size` real bytes, so it takes up disk space.
    pub fn file(self, path: &str, size: u64, modified: SystemTime) -> Self {
        let mut file = self.create(path);
        io::copy(&mut io::repeat(b'x').take(size), &mut file)
            .unwrap_or_else(|e| panic!("fill {path}: {e}"));
        set_modified(&file, path, modified);
        self
    }

    /// A file that reports `size` but takes up almost no disk space.
    pub fn sparse_file(self, path: &str, size: u64, modified: SystemTime) -> Self {
        let file = self.create(path);
        file.set_len(size)
            .unwrap_or_else(|e| panic!("resize {path}: {e}"));
        set_modified(&file, path, modified);
        self
    }

    /// A symlink holding `target` exactly as given; it does not have to exist.
    pub fn symlink(self, path: &str, target: impl AsRef<Path>) -> Self {
        symlink(target, self.resolve_with_parent(path))
            .unwrap_or_else(|e| panic!("symlink {path}: {e}"));
        self
    }

    /// A symlink to [`outside`](Self::outside).
    pub fn symlink_outside(self, path: &str) -> Self {
        let target = self.outside();
        self.symlink(path, target)
    }

    /// Another name for the file already at `original`.
    pub fn hardlink(self, path: &str, original: &str) -> Self {
        fs::hard_link(self.resolve(original), self.resolve_with_parent(path))
            .unwrap_or_else(|e| panic!("hardlink {path} to {original}: {e}"));
        self
    }

    /// Makes a folder unreadable (mode 000), creating it if needed. Add its
    /// contents first.
    ///
    /// Panics if the folder can still be read, as root can, so that a test never
    /// passes without testing anything.
    pub fn unreadable_dir(mut self, path: &str) -> Self {
        self = self.dir(path);
        let full = self.resolve(path);
        fs::set_permissions(&full, Permissions::from_mode(0o000))
            .unwrap_or_else(|e| panic!("lock {path}: {e}"));
        self.unreadable.push(full.clone());
        assert!(
            fs::read_dir(&full).is_err(),
            "{path} is still readable: run the tests as a normal user, not as root"
        );
        self
    }

    /// Makes `path` look like a project folder.
    pub fn project(self, path: &str, marker: Marker) -> Self {
        let (name, content) = match marker {
            Marker::Git => return self.dir(&format!("{path}/.git")),
            Marker::Cargo => ("Cargo.toml", "[package]\nname = \"fixture\"\n"),
            Marker::Npm => ("package.json", "{\"name\": \"fixture\"}\n"),
        };
        let path = format!("{path}/{name}");
        self.create(&path)
            .write_all(content.as_bytes())
            .unwrap_or_else(|e| panic!("write {path}: {e}"));
        self
    }

    fn create(&self, path: &str) -> File {
        File::create_new(self.resolve_with_parent(path))
            .unwrap_or_else(|e| panic!("create {path}: {e}"))
    }

    fn resolve_with_parent(&self, path: &str) -> PathBuf {
        let full = self.resolve(path);
        let parent = full.parent().expect("a path inside root has a parent");
        fs::create_dir_all(parent).unwrap_or_else(|e| panic!("create parent of {path}: {e}"));
        full
    }

    fn resolve(&self, path: &str) -> PathBuf {
        let mut full = self.root();
        for component in Path::new(path).components() {
            assert!(
                matches!(component, Component::Normal(_)),
                "fixture path must be relative, without `.` or `..`: {path}"
            );
            full.push(component);
            assert!(
                !full.is_symlink(),
                "fixture path goes through a symlink: {path}"
            );
        }
        full
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The temp dir can only be removed once its folders are readable again.
        // Newest first: a parent is always locked after the folders inside it.
        for path in self.unreadable.iter().rev() {
            let _ = fs::set_permissions(path, Permissions::from_mode(0o700));
        }
    }
}

fn set_modified(file: &File, path: &str, modified: SystemTime) {
    file.set_modified(modified)
        .unwrap_or_else(|e| panic!("set modified time of {path}: {e}"));
}
