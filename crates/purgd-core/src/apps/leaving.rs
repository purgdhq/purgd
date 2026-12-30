//! Removes an app with its own tool.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use super::{App, Computer, Installed, Leaving, Result, Tool};
use super::{apt, dnf, flatpak, package, pacman, snap};
use crate::failure::Failure;
use crate::platform::OpenFiles;
use crate::run::Ended;

impl Leaving {
    /// Asks the system for the password if that is needed, and removes exactly what was shown.
    /// The question can have been open for long, so everything is looked at again. `on_start` is
    /// called once it must not be stopped any more. Returns the number of the copy that snapd kept.
    pub(crate) fn remove(
        &self,
        computer: Computer,
        stop: &AtomicBool,
        on_start: &dyn Fn(),
    ) -> Result<Option<u64>> {
        if self.is_file() {
            return Err(Failure::new("It goes to the Trash.", ""));
        }
        // Another one can have taken it along.
        if !self.app.is_there(computer) {
            return Ok(None);
        }
        let parts = self.look_again(computer, stop)?;
        let App { tool, package, .. } = &self.app;
        let copies = || match tool {
            Tool::Snap => snap::copies(package, computer.root),
            _ => BTreeSet::new(),
        };
        let before = copies();
        let ended = match tool {
            Tool::Apt => apt::remove(&parts, computer.root, on_start),
            Tool::Dnf => dnf::remove(&parts, computer.root, on_start),
            Tool::Pacman => pacman::remove(&parts, computer.root, on_start),
            Tool::Snap => snap::remove(package, computer.root, on_start),
            _ => flatpak::remove(&parts, *tool, computer.root, on_start),
        };
        let ended = ended.map_err(|error| Failure::new(format!("{error}."), ""))?;
        if ended.code == Some(0) && !self.app.is_there(computer) {
            return Ok(copies().difference(&before).max().copied());
        }
        Err(self.why_it_stayed(ended))
    }

    /// Returns what the tool is told to remove. Fails if that isn't what was shown.
    fn look_again(&self, computer: Computer, stop: &AtomicBool) -> Result<Vec<String>> {
        if let Some(error) = computer.catalog.rules_error() {
            return Err(error.into());
        }
        let open = OpenFiles::current()?;
        let installed = Installed::read(computer);
        let now = installed.leaving(&self.app, computer, &open, &mut BTreeSet::new(), stop)?;
        if let Some(why) = now.why_not_now() {
            return Err(why.into());
        }
        // Also only those that another one took along may be missing.
        let shown = self.parts.iter().filter(|part| match self.app.tool {
            Tool::Apt => apt::is_there(package::name_of(part), &installed.dpkg),
            Tool::Dnf => dnf::is_there(part, computer.root),
            Tool::Pacman => pacman::is_there(part, computer.root),
            _ => true,
        });
        if shown.collect::<BTreeSet<_>>() != now.parts.iter().collect() {
            let name = &self.app.name;
            let error = format!("What goes with {name} has changed since it was shown.");
            return Err(Failure::new(error, "Run purgd remove again."));
        }
        Ok(now.parts)
    }

    fn why_it_stayed(&self, ended: Ended) -> Failure {
        let App { name, tool, .. } = &self.app;
        let command = tool.command(&self.app.package);
        let refused = |error| Failure::with_command(error, "Remove it yourself.", &*command);
        match ended {
            // What pkexec says if the user cancels, or may not do this.
            Ended {
                code: Some(126),
                is_started: false,
                ..
            } => Failure::new("The question for the password was cancelled.", ""),
            Ended {
                has_no_agent: true, ..
            } => refused("Nothing here can ask for the password."),
            Ended {
                code: Some(127),
                is_started: false,
                ..
            } => refused("Your system didn't allow it."),
            Ended { code: None, .. } => Failure::new("It was stopped.", ""),
            Ended { complaint, .. } => {
                let error = format!("{} couldn't remove {name}.", tool.name());
                let next = match complaint.trim_end_matches('.') {
                    "" => "See what it says.".to_owned(),
                    complaint => format!("{complaint}. See all of it."),
                };
                Failure::with_command(error, next, command)
            }
        }
    }
}
