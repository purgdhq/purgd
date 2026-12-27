use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const FOLDERS: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_CACHE_HOME", ".cache"),
    ("HF_HOME", ".cache/huggingface"),
];

#[derive(Clone, Debug)]
pub struct Home {
    pub path: PathBuf,
    /// Programs that don't know the variables still use the usual folder, so both count.
    pub(crate) moved: Vec<(&'static str, PathBuf)>,
}

impl Home {
    /// Nobody can know another user's variables.
    pub fn new(path: PathBuf) -> Self {
        Self::with_variables(path, |_| None)
    }

    pub fn current() -> Option<Self> {
        let path = env::home_dir()?;
        // Scans find real paths, and `/home` can be a symlink.
        let path = path.canonicalize().unwrap_or(path);
        Some(Self::with_variables(path, |name| env::var_os(name)))
    }

    pub fn with_variables(path: PathBuf, value: impl Fn(&str) -> Option<OsString>) -> Self {
        let moved = FOLDERS.iter().filter_map(|(name, usual)| {
            let folder = PathBuf::from(value(name)?);
            // The spec says to ignore relative paths.
            let is_moved = folder.is_absolute() && folder != path.join(usual);
            is_moved.then_some((*usual, folder))
        });
        let moved = moved.collect();
        Self { path, moved }
    }

    pub fn config(&self) -> PathBuf {
        self.folder(".config")
    }

    pub fn data(&self) -> PathBuf {
        self.folder(".local/share")
    }

    fn folder(&self, usual: &str) -> PathBuf {
        let mut moved = self.moved.iter();
        let folder = moved.find(|(name, _)| *name == usual);
        folder.map_or_else(|| self.path.join(usual), |(_, folder)| folder.clone())
    }

    /// Without the folders that were moved to the home itself or around it.
    pub(crate) fn without_wide(&self) -> Self {
        let mut home = self.clone();
        home.moved
            .retain(|(_, folder)| !home.path.starts_with(folder));
        home
    }

    /// `None` leaves a moved folder out.
    pub(crate) fn map(&self, change: impl Fn(&Path) -> Option<PathBuf>) -> Option<Self> {
        let moved = self.moved.iter();
        Some(Self {
            path: change(&self.path)?,
            moved: moved
                .filter_map(|(usual, folder)| Some((*usual, change(folder)?)))
                .collect(),
        })
    }
}
