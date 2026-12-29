//! What the user means with a text.

use std::path::Path;

use super::{Failure, Result};

/// Finds the only item a text can mean: by path, id, its first words, its own name, or a folder
/// that it is in.
pub fn find(text: &str, home: &Path, items: &[(&str, &Path)]) -> Result<Option<usize>> {
    let full = match text.strip_prefix("~/") {
        Some(inside) => home.join(inside),
        None => std::path::absolute(text)?,
    };
    let starts = |id: &str| {
        id.strip_prefix(text)
            .is_some_and(|rest| rest.starts_with(['-', ':']))
    };
    let is_in = |path: &Path| path.iter().any(|name| name == text);
    type Test<'t> = &'t dyn Fn(&str, &Path) -> bool;
    let tests: [Test; 5] = [
        &|_, path| path == full,
        &|id, _| id == text,
        &|id, _| starts(id),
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
                false => items[*i].1.display().to_string(),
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

pub(super) fn slug(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join("-").to_lowercase()
}
