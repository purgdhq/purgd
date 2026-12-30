//! What the user means with a text.

use std::io;
use std::path::{Component, Path, PathBuf};

use super::{Failure, Result};
use crate::failure::shown;

/// Finds the only item a text can mean: by path, id, its first words, its own name, or a folder
/// that it is in.
pub fn find(text: &str, home: &Path, items: &[(&str, &Path)]) -> Result<Option<usize>> {
    let full = full_path(text, home)?;
    // Not `/`, which every path starts with.
    let is_in = |path: &Path| {
        path.components().any(|part| match part {
            Component::Normal(name) => name == text,
            _ => false,
        })
    };
    type Test<'t> = &'t dyn Fn(&str, &Path) -> bool;
    let tests: [Test; 5] = [
        &|_, path| path == full,
        &|id, _| id == text,
        &|id, _| starts_with_words(id, text),
        &|_, path| path.file_name().is_some_and(|name| name == text),
        &|_, path| is_in(path.strip_prefix(home).unwrap_or(path)),
    ];
    for test in tests {
        let found = items.iter().enumerate();
        let found = found.filter(|(_, (id, path))| test(id, path));
        let found: Vec<_> = found.map(|(i, _)| i).collect();
        if let [only] = found[..] {
            return Ok(Some(only));
        } else if !found.is_empty() {
            // Two in the Trash can be from the same path.
            let is_one_path = found.iter().all(|i| items[*i].1 == items[found[0]].1);
            let names = found.iter().take(5).map(|i| match is_one_path {
                true => items[*i].0.to_owned(),
                false => shown(items[*i].1, home),
            });
            let names = names.collect::<Vec<_>>().join(", ");
            let error = format!("{text} can mean {} things: {names}.", found.len());
            let next = match is_one_path {
                true => "Use the name of the one you mean. The newest has no number.",
                false => "Use the path of the one you mean.",
            };
            return Err(Failure::new(error, next));
        }
    }
    Ok(None)
}

pub(super) fn full_path(text: &str, home: &Path) -> io::Result<PathBuf> {
    match text.strip_prefix('~') {
        Some("") => Ok(home.to_owned()),
        Some(inside) if inside.starts_with('/') => Ok(home.join(inside.trim_start_matches('/'))),
        _ => std::path::absolute(text),
    }
}

pub(super) fn starts_with_words(id: &str, words: &str) -> bool {
    let rest = id.strip_prefix(words);
    rest.is_some_and(|rest| rest.starts_with(['-', ':']))
}

pub(super) fn slug(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join("-").to_lowercase()
}
