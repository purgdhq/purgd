//! The format of Flatpak and of entries in the menu.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;

/// Groups, keys and values. A group is also listed once without a key.
#[derive(Default)]
pub(crate) struct KeyFile {
    pub keys: Vec<[String; 3]>,
}

impl KeyFile {
    /// An error for anything but a file, also for a link to one.
    pub fn read(path: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(Self::parse(&fs::read_to_string(path)?))
    }

    pub fn parse(text: &str) -> Self {
        let (mut keys, mut group) = (Vec::new(), "");
        for line in text.lines().map(str::trim) {
            let title = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'));
            group = title.unwrap_or(group);
            let (key, value) = match title {
                Some(_) => ("", ""),
                None => match line.split_once('=') {
                    Some(pair) => pair,
                    None => continue,
                },
            };
            keys.push([group, key.trim(), value.trim()].map(str::to_owned));
        }
        Self { keys }
    }

    pub fn get(&self, group: &str, key: &str) -> Option<&str> {
        let mut keys = self.keys.iter();
        let found = keys.find(|[in_group, name, _]| in_group == group && name == key);
        found.map(|[_, _, value]| &**value)
    }

    pub fn list(&self, group: &str, key: &str) -> impl Iterator<Item = &str> {
        let values = self.get(group, key).unwrap_or_default().split(';');
        values.map(str::trim).filter(|value| !value.is_empty())
    }
}
