use std::fmt;
use std::io;
use std::path::Path;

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
    /// The user has to tick it.
    NeedsLook,
    /// By these programs.
    InUse(Vec<String>),
    Other(Failure),
}

/// A path as people read it, with `~` for their home.
pub(crate) fn shown(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(inside) if !inside.as_os_str().is_empty() => format!("~/{}", inside.display()),
        _ => path.display().to_string(),
    }
}

pub(crate) const BAD_RULES: &str =
    "Your rules can't be used, so nothing is cleaned until this is fixed.";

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
}

impl Reason {
    /// `None` if no program uses it.
    pub(crate) fn in_use<'p>(programs: impl IntoIterator<Item = &'p String>) -> Option<Self> {
        let programs: Vec<_> = programs.into_iter().cloned().collect();
        (!programs.is_empty()).then_some(Self::InUse(programs))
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
