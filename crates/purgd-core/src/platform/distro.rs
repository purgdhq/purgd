use std::collections::BTreeMap;
use std::path::Path;

use super::{PlatformError, read_file};

/// Which package manager a distro is built around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Apt,
    Dnf,
    Pacman,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Distro {
    pub id: String,
    pub id_like: Vec<String>,
    pub pretty_name: String,
    /// Rolling distros often have none.
    pub version_id: Option<String>,
    pub family: Family,
}

impl Distro {
    pub fn current() -> Result<Self, PlatformError> {
        Self::read(Path::new("/"))
    }

    /// Reads `etc/os-release` under `root`, or `usr/lib/os-release` if there is none.
    pub fn read(root: &Path) -> Result<Self, PlatformError> {
        let mut path = root.join("etc/os-release");
        if !path.exists() {
            path = root.join("usr/lib/os-release");
        }
        Ok(Self::parse(&String::from_utf8_lossy(&read_file(&path)?)))
    }

    /// Lines that don't follow the os-release format are ignored.
    pub fn parse(text: &str) -> Self {
        let values: BTreeMap<&str, String> = text
            .lines()
            .filter_map(|line| line.trim().split_once('='))
            .filter_map(|(key, value)| Some((key, unquote(value)?)))
            .collect();
        let get = |key| values.get(key).filter(|value| !value.is_empty()).cloned();
        // Defaults from the os-release spec.
        let id = get("ID").unwrap_or_else(|| "linux".to_owned());
        let id_like = get("ID_LIKE").unwrap_or_default();
        let mut ids = std::iter::once(&*id).chain(id_like.split_whitespace());
        Self {
            family: ids.find_map(family_of).unwrap_or(Family::Unknown),
            id_like: id_like.split_whitespace().map(str::to_owned).collect(),
            pretty_name: get("PRETTY_NAME").unwrap_or_else(|| "Linux".to_owned()),
            version_id: get("VERSION_ID"),
            id,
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

/// Reads a value the way a shell would, without expanding variables.
/// `None` if a quote is never closed.
fn unquote(value: &str) -> Option<String> {
    let mut result = String::new();
    let mut quote = None;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if c == open => quote = None,
            (None, _) if c.is_whitespace() => break,
            (None, '\\') => result.push(chars.next()?),
            (Some('"'), '\\') => {
                let next = chars.next()?;
                if !matches!(next, '"' | '\\' | '$' | '`') {
                    result.push('\\');
                }
                result.push(next);
            }
            _ => result.push(c),
        }
    }
    quote.is_none().then_some(result)
}
