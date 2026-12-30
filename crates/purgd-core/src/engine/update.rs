//! Looks for a new version of purgd, and gets it with purgd's own installer.

use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::process::geteuid;

use super::{Engine, Result};
use crate::failure::Failure;
use crate::run::{self, Output};

/// GitHub answers with where the newest release is.
const LATEST: &str = "https://github.com/purgdhq/purgd/releases/latest";
const RELEASE: &str = "https://github.com/purgdhq/purgd/releases/tag/v";
const CARGO: &str = "cargo install --locked --git https://github.com/purgdhq/purgd purgd";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// Nothing but three plain numbers, as it can come from the internet.
    pub fn parse(text: &str) -> Option<Self> {
        let numbers: Vec<u32> = text
            .split('.')
            .map_while(|part| part.parse().ok())
            .collect();
        let version = Self(numbers.try_into().ok()?);
        (version.to_string() == text).then_some(version)
    }

    fn is_newer(self) -> bool {
        Self::parse(env!("CARGO_PKG_VERSION")).is_some_and(|current| self > current)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

impl Engine {
    /// A newer version that was found before, unless the user was told within a day. What fails here
    /// or in the next two is never worth a word.
    pub fn news(&self) -> Option<Version> {
        let newest = self.store().ok()?.news((self.now)()).ok()??;
        Version::parse(&newest).filter(|version| version.is_newer())
    }

    pub fn told_news(&self) {
        let _ = self.store().and_then(|store| store.told_news((self.now)()));
    }

    /// At most once a day. Another purgd does it, so that nobody waits. It gets these `words`.
    pub fn look_aside(&self, words: &str) {
        let is_due = self
            .store()
            .and_then(|store| store.is_look_due((self.now)()));
        if is_due.unwrap_or(false) {
            run::start_self(words);
        }
    }

    /// Asks GitHub now. `None` if this is the newest.
    pub fn look_for_update(&self) -> Result<Option<Version>> {
        let curl = self.root.join("usr/bin/curl");
        if !curl.exists() {
            let error = "purgd needs curl to look for a new version.";
            return Err(Failure::new(error, "Install curl and try again."));
        }
        let version = match run::redirect(&curl, LATEST, &self.stop) {
            Output::Whole(answer) => str::from_utf8(&answer)
                .ok()
                .and_then(|answer| Version::parse(answer.strip_prefix(RELEASE)?)),
            _ => None,
        };
        let version = version.ok_or_else(|| {
            let error = "Couldn't ask GitHub for the newest version.";
            Failure::new(error, "Check your connection and try again.")
        })?;
        // Only what the next command says depends on it.
        let _ = self
            .store()
            .and_then(|store| store.set_newest(&version.to_string()));
        Ok(Some(version).filter(|version| version.is_newer()))
    }

    /// Why this purgd can't replace itself with the new `version`, and what to do instead.
    pub fn check_update(&self, version: Version) -> Result<()> {
        let folder = self.program.parent().unwrap_or(Path::new("/"));
        let refuse = |why: &str, next: &str, command: &str| {
            let error = format!("purgd {version} is out, but yours {why}.");
            Err(Failure::with_command(error, next, command))
        };
        let inside = self
            .program
            .strip_prefix(&self.root)
            .unwrap_or(&self.program);
        if inside.starts_with("usr") && !inside.starts_with("usr/local") {
            return refuse(
                "came with a package",
                "Update it with your package manager.",
                "",
            );
        }
        // Cargo keeps its list next to the folder that it installs to.
        if folder
            .parent()
            .is_some_and(|root| root.join(".crates.toml").exists())
        {
            return refuse("was installed with cargo", "Update it with cargo.", CARGO);
        }
        if !self.is_release || self.program.file_name().is_none_or(|name| name != "purgd") {
            return refuse(
                "wasn't put there by its installer",
                "Download it here.",
                LATEST,
            );
        }
        let user = geteuid().as_raw();
        let is_own = |path: &Path| fs::metadata(path).is_ok_and(|file| file.uid() == user);
        if !is_own(&self.program) || !is_own(folder) {
            return refuse("belongs to another user", "Update it as that user.", "");
        }
        Ok(())
    }

    /// The installer takes the place of this program. It only comes back if that failed.
    pub fn update(&self, version: Version) -> Result<()> {
        self.check_update(version)?;
        let folder = self.program.parent().unwrap_or(Path::new("/"));
        let error = run::become_installer(&self.root.join("usr/bin"), folder, &version.to_string());
        Err(Failure::new(
            format!("Couldn't start the installer: {error}."),
            "",
        ))
    }
}
