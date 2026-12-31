//! Patterns for paths: `~` is a home folder, `*` any one name or part of one, and
//! `**` any number of names, also none. Only text is compared, never the disk.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fmt, iter};

use serde::Deserialize;

use crate::platform::Home;

/// The path of an entry. It also covers everything inside what it matches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Pattern {
    in_home: bool,
    pub(crate) parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Names(Vec<OsString>),
    Like(String),
    One,
    Any,
}

impl Part {
    pub(super) fn meets(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Names(mine), Self::Names(other)) => mine.iter().any(|n| other.contains(n)),
            (Self::Names(names), Self::Like(text)) | (Self::Like(text), Self::Names(names)) => {
                let mut names = names.iter().map(|name| name.to_string_lossy());
                names.any(|name| is_like(&name, text))
            }
            _ => true,
        }
    }
}

impl TryFrom<String> for Pattern {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let (in_home, rest) = match text.strip_prefix('~') {
            Some(rest) => (true, rest),
            None => (false, &*text),
        };
        if !(rest.starts_with('/') || in_home && rest.is_empty()) {
            return Err(format!("“{text}” must start with ~/ or /"));
        }
        let names = rest.split('/').filter(|name| !matches!(*name, "" | "."));
        let parts = names.map(|name| match name {
            "*" => Ok(Part::One),
            "**" => Ok(Part::Any),
            ".." => Err(format!("“{text}” must not contain ..")),
            _ if name.contains('*') => Ok(Part::Like(name.into())),
            _ => Ok(Part::Names(vec![name.into()])),
        });
        Ok(Self {
            in_home,
            parts: parts.collect::<Result<_, _>>()?,
        })
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.parts.iter().try_for_each(|part| match part {
            Part::Names(names) => write!(f, "/{}", names[0].display()),
            Part::Like(text) => write!(f, "/{text}"),
            Part::One => f.write_str("/*"),
            Part::Any => f.write_str("/**"),
        })
    }
}

impl Pattern {
    pub(crate) fn is_exact(&self) -> bool {
        let mut parts = self.parts.iter();
        parts.all(|part| matches!(part, Part::Names(names) if names.len() == 1))
    }

    /// If it can only be one path.
    pub(crate) fn as_path(&self) -> Option<PathBuf> {
        let names = self.parts.iter().map(|part| match part {
            Part::Names(names) if names.len() == 1 => Some(&names[0]),
            _ => None,
        });
        let root = OsString::from("/");
        iter::once(Some(&root)).chain(names).collect()
    }

    pub(super) fn join(&self, names: &[String]) -> Self {
        let mut joined = self.clone();
        let names = names.iter().map(OsString::from).collect();
        joined.parts.push(Part::Names(names));
        joined
    }

    pub(super) fn resolve(&self, home: &Path) -> Self {
        let mut resolved = Self::exactly(if self.in_home { home } else { Path::new("/") });
        resolved.parts.extend_from_slice(&self.parts);
        resolved
    }

    /// The places in it, or itself if there are none.
    pub(super) fn with(&self, inside: &[Self]) -> Vec<Self> {
        let add = |inside: &Self| Self {
            in_home: self.in_home,
            parts: [&*self.parts, &inside.parts].concat(),
        };
        match inside {
            [] => vec![self.clone()],
            _ => inside.iter().map(add).collect(),
        }
    }

    /// Also where the user moved the folder that it is in. If it is that folder itself, only
    /// `known` in it, as the user can keep other things there too.
    pub(crate) fn places(&self, home: &Home, known: &[Self]) -> Vec<Self> {
        let moved = home.moved.iter().filter(|_| self.in_home);
        let moved = moved.flat_map(|(usual, folder)| {
            let inside = self.parts.strip_prefix(&*Self::exactly(usual).parts);
            let inside: Vec<_> = match inside {
                Some([]) => known.iter().map(|known| &*known.parts).collect(),
                inside => inside.into_iter().collect(),
            };
            inside.into_iter().map(move |inside| {
                let mut place = Self::exactly(folder);
                place.parts.extend_from_slice(inside);
                place
            })
        });
        iter::once(self.resolve(&home.path)).chain(moved).collect()
    }

    pub(crate) fn exactly(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let names = path.strip_prefix("/").unwrap_or(path).iter();
        let parts = names.map(|name| Part::Names(vec![name.into()])).collect();
        let in_home = false;
        Self { in_home, parts }
    }

    /// If `path` or a folder around it matches: how far up the outermost one is.
    pub(crate) fn covers(&self, path: &Self) -> Option<usize> {
        Some(path.parts.len() - covered(&self.parts, &path.parts)?)
    }

    /// Where this can be inside `folder`, or that folder itself. None if it could be anywhere.
    pub(super) fn paths_in(&self, folder: &Path) -> Vec<PathBuf> {
        let at = Self::exactly(folder).parts;
        let (start, rest) = self.parts.split_at(at.len().min(self.parts.len()));
        if start.len() < at.len() || !start.iter().zip(&at).all(|(one, other)| one.meets(other)) {
            return Vec::new();
        }
        rest.iter().fold(vec![folder.to_owned()], |paths, part| {
            let Part::Names(names) = part else {
                return Vec::new();
            };
            let paths = paths.iter();
            paths
                .flat_map(|path| names.iter().map(|name| path.join(name)))
                .collect()
        })
    }

    /// Whether something right in this folder can match, although the folder doesn't.
    pub(crate) fn can_be_in(&self, folder: &Path) -> bool {
        let mut inside = Self::exactly(folder);
        inside.parts.push(Part::One);
        overlap(&self.parts, &inside.parts)
    }

    /// If this has a `**`, a name in it doesn't count as the `*` of `other`: `~/**/build`
    /// would always be a problem, as an app can have any name.
    pub(super) fn can_hold(&self, other: &Self) -> bool {
        let mut parts = Cow::Borrowed(&other.parts);
        if self.parts.contains(&Part::Any) {
            let ones = parts.to_mut().iter_mut().filter(|part| **part == Part::One);
            ones.for_each(|part| *part = Part::Names(Vec::new()));
        }
        (0..=parts.len()).any(|end| overlap(&self.parts, &parts[..end]))
    }

    /// `other` must be without `**`.
    pub(super) fn is_inside(&self, other: &Self) -> bool {
        let mut pairs = self.parts.iter().zip(&other.parts);
        self.parts.len() >= other.parts.len()
            && pairs.all(|pair| match pair {
                (Part::Names(_), other) => pair.0.meets(other),
                (mine, other) => *mine != Part::Any && *other == Part::One,
            })
    }

    /// The most names wins, then the most parts of names, then the fewest `**`.
    pub(super) fn precision(&self) -> (usize, usize, Reverse<usize>) {
        let count = |test: fn(&&Part) -> bool| self.parts.iter().filter(test).count();
        let names = count(|part| matches!(part, Part::Names(_)));
        let parts = count(|part| matches!(part, Part::Like(_)));
        (names, parts, Reverse(count(|part| **part == Part::Any)))
    }
}

/// `text` has a `*`.
pub(crate) fn is_like(name: &str, text: &str) -> bool {
    let mut texts = text.split('*');
    let (first, last) = (texts.next(), texts.next_back());
    let inside = name.strip_prefix(first.unwrap_or_default());
    let inside = inside.and_then(|name| name.strip_suffix(last.unwrap_or_default()));
    // Taking the first place where each fits leaves the most for the others.
    let rest = inside.and_then(|name| {
        texts.try_fold(name, |name, text| {
            Some(&name[name.find(text)? + text.len()..])
        })
    });
    rest.is_some()
}

/// How many of the names it takes to match the whole pattern.
fn covered(parts: &[Part], names: &[Part]) -> Option<usize> {
    let Some((part, rest)) = parts.split_first() else {
        return Some(0);
    };
    let next = |parts| Some(1 + covered(parts, names.get(1..)?)?);
    match part {
        Part::Any => covered(rest, names).or_else(|| next(parts)),
        _ if part.meets(names.first()?) => next(rest),
        _ => None,
    }
}

fn overlap(a: &[Part], b: &[Part]) -> bool {
    match (a, b) {
        ([], []) => true,
        ([Part::Any, rest @ ..], _) if overlap(rest, b) => true,
        (_, [Part::Any, rest @ ..]) if overlap(a, rest) => true,
        ([Part::Any, ..], [_, rest @ ..]) => overlap(a, rest),
        ([_, rest @ ..], [Part::Any, ..]) => overlap(rest, b),
        ([x, a @ ..], [y, b @ ..]) => x.meets(y) && overlap(a, b),
        _ => false,
    }
}
