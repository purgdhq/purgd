use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use super::{PlatformError, read_file};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Apt,
    Dnf,
    Pacman,
    #[serde(skip)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Distro {
    pub pretty_name: String,
    pub family: Family,
}

impl Distro {
    pub fn current() -> Result<Self, PlatformError> {
        Self::read(Path::new("/"))
    }

    pub fn read(root: &Path) -> Result<Self, PlatformError> {
        let mut path = root.join("etc/os-release");
        if !path.exists() {
            path = root.join("usr/lib/os-release");
        }
        Ok(Self::parse(&String::from_utf8_lossy(&read_file(&path)?)))
    }

    pub fn parse(text: &str) -> Self {
        let values: BTreeMap<&str, &str> = text
            .lines()
            .filter_map(|line| line.trim().split_once('='))
            .map(|(key, value)| (key, value.trim_matches(['"', '\''])))
            .collect();
        let get = |key| values.get(key).copied().filter(|value| !value.is_empty());
        let mut ids = get("ID")
            .into_iter()
            .chain(get("ID_LIKE").unwrap_or_default().split_whitespace());
        Self {
            family: ids.find_map(family_of).unwrap_or(Family::Unknown),
            // The default from the os-release spec.
            pretty_name: get("PRETTY_NAME").unwrap_or("Linux").to_owned(),
        }
    }
}

fn family_of(id: &str) -> Option<Family> {
    match id {
        "ubuntu" | "debian" => Some(Family::Apt),
        "fedora" | "rhel" | "centos" => Some(Family::Dnf),
        "arch" => Some(Family::Pacman),
        _ => None,
    }
}
