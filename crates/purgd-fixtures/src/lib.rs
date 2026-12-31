//! Fake folder trees for tests, built in a temp dir and removed on drop.
//!
//! ```
//! use purgd_fixtures::Fixture;
//! use std::time::{Duration, SystemTime};
//!
//! let last_month = SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
//! let fixture = Fixture::new()
//!     .dir("app/.git")
//!     .file("app/target/debug/app", 4096, last_month)
//!     .symlink("latest", "app/target/debug/app");
//! assert!(fixture.root().join("app/.git").is_dir());
//! ```
//!
//! Paths are relative to [`Fixture::root`] and missing parent folders are
//! created. Methods panic on any error, on `..` or absolute paths, and on paths
//! that go through a symlink, so a fixture can never write outside its temp dir.

mod apps;

use std::fs::{self, File, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{PoisonError, RwLock};
use std::time::SystemTime;

use tempfile::TempDir;

pub struct Fixture {
    temp: TempDir,
    unreadable: Vec<PathBuf>,
}

impl Fixture {
    #[expect(clippy::new_without_default, reason = "creates folders on disk")]
    pub fn new() -> Self {
        Self::new_in(&std::env::temp_dir()).expect("create temp dir")
    }

    /// For one on another filesystem. An error means that it can't be used.
    pub fn new_in(folder: &Path) -> io::Result<Self> {
        let fixture = Self {
            temp: tempfile::tempdir_in(folder)?,
            unreadable: Vec::new(),
        };
        fs::create_dir(fixture.root()).expect("create fixture root");
        fs::create_dir(fixture.outside()).expect("create outside folder");
        fs::write(fixture.outside().join("outside.txt"), "outside").expect("write outside.txt");
        Ok(fixture)
    }

    pub fn root(&self) -> PathBuf {
        self.temp.path().join("root")
    }

    /// Next to the tree, with `outside.txt` in it. Scans and cleanups must never reach it.
    pub fn outside(&self) -> PathBuf {
        self.temp.path().join("outside")
    }

    pub fn dir(self, path: &str) -> Self {
        fs::create_dir_all(self.resolve(path)).unwrap_or_else(|e| panic!("create {path}: {e}"));
        self
    }

    /// Real bytes, so it takes up disk space.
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

    /// `target` is used exactly as given; it does not have to exist.
    pub fn symlink(self, path: &str, target: impl AsRef<Path>) -> Self {
        symlink(target, self.resolve_with_parent(path))
            .unwrap_or_else(|e| panic!("symlink {path}: {e}"));
        self
    }

    pub fn symlink_outside(self, path: &str) -> Self {
        let target = self.outside();
        self.symlink(path, target)
    }

    pub fn hardlink(self, path: &str, original: &str) -> Self {
        fs::hard_link(self.resolve(original), self.resolve_with_parent(path))
            .unwrap_or_else(|e| panic!("hardlink {path} to {original}: {e}"));
        self
    }

    /// Add its contents first. Panics if the folder can still be read, as root can, so that a test
    /// never passes without testing anything.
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

static STARTING: RwLock<()> = RwLock::new(());

/// Until it was read from the disk, a new program has every file open that this process had then,
/// so they would be in use. Every test starts its programs here.
pub fn start(command: &mut Command) -> io::Result<Child> {
    let _starting = STARTING.write().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// Looks at what programs have open while none is starting.
pub fn once_started<T>(look: impl FnOnce() -> T) -> T {
    let _started = STARTING.read().unwrap_or_else(PoisonError::into_inner);
    look()
}

/// Another program, which ends with the test, also if that fails.
pub struct Running(pub Child);

impl Running {
    /// It has the file open. purgd's own files are never in the way.
    pub fn holding(path: &Path) -> Self {
        Self::with_stdin(File::open(path).unwrap_or_else(|e| panic!("open {path:?}: {e}")))
    }

    pub fn with_stdin(input: impl Into<Stdio>) -> Self {
        let mut command = Command::new("sleep");
        let command = command.arg("60").stdin(input);
        Self(start(command).expect("start sleep"))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn set_modified(file: &File, path: &str, modified: SystemTime) {
    file.set_modified(modified)
        .unwrap_or_else(|e| panic!("set modified time of {path}: {e}"));
}
