use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::PlatformError;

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
        let mut result = fs::read(&path);
        if matches!(&result, Err(e) if e.kind() == ErrorKind::NotFound) {
            path = root.join("usr/lib/os-release");
            result = fs::read(&path);
        }
        let bytes = result.map_err(|e| PlatformError::read(&path, e))?;
        Ok(Self::parse(&String::from_utf8_lossy(&bytes)))
    }

    /// Lines that don't follow the os-release format are ignored.
    pub fn parse(text: &str) -> Self {
        // Defaults from the os-release spec.
        let mut id = "linux".to_owned();
        let mut pretty_name = "Linux".to_owned();
        let mut id_like = Vec::new();
        let mut version_id = None;

        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let Some(value) = unquote(value) else {
                continue;
            };
            match key {
                "ID" => id = value,
                "ID_LIKE" => id_like = value.split_whitespace().map(str::to_owned).collect(),
                "PRETTY_NAME" => pretty_name = value,
                "VERSION_ID" => version_id = Some(value).filter(|v| !v.is_empty()),
                _ => {}
            }
        }

        let family = std::iter::once(&id)
            .chain(&id_like)
            .find_map(|id| family_of(id))
            .unwrap_or(Family::Unknown);
        Self {
            id,
            id_like,
            pretty_name,
            version_id,
            family,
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
