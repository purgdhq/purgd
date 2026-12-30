use std::env;
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

const FOLDERS: [(&str, &str); 14] = [
    ("XDG_CONFIG_HOME", ".config"),
    ("XDG_DATA_HOME", ".local/share"),
    ("XDG_CACHE_HOME", ".cache"),
    ("XDG_STATE_HOME", ".local/state"),
    ("HF_HOME", ".cache/huggingface"),
    ("HF_HUB_CACHE", ".cache/huggingface/hub"),
    // Its older name.
    ("HUGGINGFACE_HUB_CACHE", ".cache/huggingface/hub"),
    ("OLLAMA_MODELS", ".ollama/models"),
    ("NVM_DIR", ".nvm"),
    ("PYENV_ROOT", ".pyenv"),
    ("RBENV_ROOT", ".rbenv"),
    ("SDKMAN_DIR", ".sdkman"),
    ("MISE_DATA_DIR", ".local/share/mise"),
    ("ASDF_DATA_DIR", ".asdf"),
];

/// What the catalog calls it, and what is between several folders. A variable can't have a zero.
const LISTS: [(&str, &str, u8); 6] = [
    ("CONDA_PKGS_DIRS", "CONDA_PKGS_DIRS", b','),
    ("CONDA_ENVS_PATH", "CONDA_ENVS_PATH", b':'),
    ("CONDA_ENVS_DIRS", "CONDA_ENVS_PATH", b':'),
    ("MAMBA_ROOT_PREFIX", "MAMBA_ROOT_PREFIX", 0),
    ("TORCH_HOME", "TORCH_HOME", 0),
    ("HF_HOME", "HF_HOME", 0),
];

/// The numbers of users who are people. The system is below, `nobody` and services are above.
pub(crate) const PEOPLE: Range<u32> = 1000..60_000;

#[derive(Clone, Debug)]
pub struct Home {
    pub path: PathBuf,
    /// The usual folder, or the name from `LISTS`, and where it is now. Programs that don't know
    /// the variables still use the usual folder, so both count.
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
        let listed = LISTS.iter().flat_map(|(variable, name, between)| {
            let list = value(variable).unwrap_or_default().into_vec();
            let folders = list.split(|byte| byte == between).map(|folder| {
                let folder = OsStr::from_bytes(folder.trim_ascii());
                (*name, PathBuf::from(folder))
            });
            let folders = folders.filter(|(_, folder)| folder.is_absolute());
            folders.collect::<Vec<_>>()
        });
        let moved = moved.chain(listed).collect();
        Self { path, moved }
    }

    pub fn config(&self) -> PathBuf {
        self.folder(".config")
    }

    pub fn data(&self) -> PathBuf {
        self.folder(".local/share")
    }

    pub(crate) fn cache(&self) -> PathBuf {
        self.folder(".cache")
    }

    fn folder(&self, usual: &str) -> PathBuf {
        let mut moved = self.moved.iter();
        let folder = moved.find(|(name, _)| *name == usual);
        folder.map_or_else(|| self.path.join(usual), |(_, folder)| folder.clone())
    }

    /// Only the moved folders that pass the test.
    pub(crate) fn only(&self, test: impl Fn(&str, &Path) -> bool) -> Self {
        let mut home = self.clone();
        home.moved.retain(|(name, folder)| test(name, folder));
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
