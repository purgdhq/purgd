use std::fmt;
use std::io;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

/// What went wrong, and what the user can do. Both are whole sentences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub error: String,
    /// Can be empty.
    pub next: String,
    /// Does what `next` says. Mostly empty.
    pub command: String,
}

/// Why an item can't be cleaned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The user has to open and confirm it first.
    NeedsLook,
    /// By these programs.
    InUse(Vec<String>),
    Other(Failure),
}

pub(crate) const BAD_RULES: &str =
    "Your rules can't be used, so nothing is cleaned until this is fixed.";

/// The log has both sentences in one text. These are all that can come second there, also from
/// purgd 0.1. A new one has to be added; `Store::log` checks that in debug builds.
const LOGGED_NEXT: [&str; 10] = [
    "Close it, then run again.",
    "Close them, then run again.",
    "Check that it exists and that you are allowed to read it.",
    "Use the real path instead.",
    "Create that first.",
    "Move it out yourself.",
    "List the Trash again.",
    "Scan again.",
    "Check who owns it and its folder.",
    "Check its permissions.",
];

impl Failure {
    pub fn new(error: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            next: next.into(),
            command: String::new(),
        }
    }

    pub fn with_command(
        error: impl Into<String>,
        next: impl Into<String>,
        command: impl Into<String>,
    ) -> Self {
        Self {
            command: command.into(),
            ..Self::new(error, next)
        }
    }

    /// In one text, for where nothing can be bold.
    fn whole_next(&self) -> String {
        match (self.next.strip_suffix('.'), &*self.command) {
            (Some(next), command) if !command.is_empty() => format!("{next}: {command}"),
            _ => self.next.clone(),
        }
    }

    pub(crate) fn from_log(text: &str) -> Self {
        let after = |start: &str| text.strip_prefix(start)?.strip_prefix(' ');
        if let Some(place) = after(BAD_RULES) {
            return Self::new(BAD_RULES, place);
        }
        let before = |next: &str| text.strip_suffix(next)?.strip_suffix(' ');
        let mut found = LOGGED_NEXT.iter();
        let found = found.find_map(|next| Some(Self::new(before(next)?, *next)));
        found.unwrap_or_else(|| Self::new(text, ""))
    }
}

impl Serialize for Failure {
    fn serialize<S: Serializer>(&self, json: S) -> Result<S::Ok, S::Error> {
        let mut fields = json.serialize_struct("Failure", 2)?;
        fields.serialize_field("error", &self.error)?;
        fields.serialize_field("next", &self.whole_next())?;
        fields.end()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let space = if self.next.is_empty() { "" } else { " " };
        write!(f, "{}{space}{}", self.error, self.whole_next())
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::new(format!("{error}."), "")
    }
}

impl From<Reason> for Failure {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::NeedsLook => Self::new(
                "Look at it first and confirm it: only you know whether you still need it.",
                "",
            ),
            Reason::InUse(programs) => {
                let next = match programs.len() {
                    1 => "Close it, then run again.",
                    _ => "Close them, then run again.",
                };
                Self::new(format!("In use by {}.", programs.join(", ")), next)
            }
            Reason::Other(failure) => failure,
        }
    }
}

impl From<Failure> for Reason {
    fn from(failure: Failure) -> Self {
        Self::Other(failure)
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Failure::from(self.clone()).fmt(f)
    }
}

/// As one text.
pub(crate) fn joined<S: Serializer>(failure: &Option<Failure>, json: S) -> Result<S::Ok, S::Error> {
    failure.as_ref().map(Failure::to_string).serialize(json)
}

/// For a command that people can paste.
pub fn quote(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "-_./:~+@,".contains(c);
    match text.chars().all(is_plain) {
        true => text.to_owned(),
        false => format!("'{}'", text.replace('\'', "'\\''")),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use rustix::io::Errno;

    use super::*;
    use crate::platform::PlatformError;
    use crate::trash::TrashError;

    #[test]
    fn the_log_gives_back_both_sentences() {
        let source = io::Error::from(ErrorKind::PermissionDenied);
        let path = "/home/a. b/c".into();
        let mut all: Vec<Failure> = vec![
            Reason::NeedsLook.into(),
            Reason::InUse(vec!["a".into()]).into(),
            Reason::InUse(vec!["a".into(), "b. c".into()]).into(),
            Failure::new(BAD_RULES, "/home/a. b/rules.toml, line 3: x."),
            Failure::new("/home/a. b is inside and has to stay.", ""),
            PlatformError::Read { path, source }.into(),
        ];
        let trash = [
            TrashError::BadPath,
            TrashError::InTrash,
            TrashError::Symlink,
            TrashError::OtherDrive,
            TrashError::NoTrash(Errno::ACCESS),
            TrashError::Exists,
            TrashError::NoParent,
            TrashError::NoOrigin,
            TrashError::Changed,
            TrashError::ChangedSinceScan,
            TrashError::Gone,
            TrashError::Denied,
            TrashError::OldKernel,
            TrashError::Other(Errno::IO),
        ];
        all.extend(trash.map(Failure::from));
        for failure in all {
            assert_eq!(Failure::from_log(&failure.to_string()), failure);
        }
    }
}
