//! Tells things with the same name apart: "Rust build output (harbor)".

use std::collections::HashMap;
use std::path::{Component, Path};

use crate::assess::{Finding, Source};
use crate::catalog::Clean;

/// Where one of them is, from the home.
struct Place {
    /// Of what a build tool made, this is what it is in, such as the project.
    folder: Vec<String>,
    /// In that, if the folder alone doesn't say which one this is.
    file: Option<String>,
    is_in_project: bool,
}

impl Place {
    /// As much of it as this many names, from the end.
    fn end(&self, names: usize) -> String {
        let folder = &self.folder[self.folder.len().saturating_sub(names)..];
        let parts: Vec<_> = folder.iter().chain(&self.file).cloned().collect();
        parts.join("/")
    }
}

/// What a build tool made always gets its project in the name, the others only if two have the
/// same one.
pub(crate) fn tell_apart(findings: &mut [Finding], home: &Path) {
    let mut same: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, finding) in findings.iter().enumerate() {
        let is_known = matches!(
            finding.source,
            Source::BuiltIn | Source::UserRule | Source::Build | Source::Version
        );
        let can_go = !finding.verdict.stays() && finding.entry.clean == Clean::Trash;
        if is_known && can_go {
            let name = finding.entry.name.clone();
            same.entry(name).or_default().push(i);
        }
    }
    for all in same.into_values() {
        let is_build = |i: &usize| findings[*i].source == Source::Build;
        if all.len() == 1 && !is_build(&all[0]) {
            continue;
        }
        let places = all.iter().map(|i| {
            let (finding, is_build) = (&findings[*i], is_build(i));
            let path = finding.path.strip_prefix(home).unwrap_or(&finding.path);
            place(path, is_build, finding.is_in_project())
        });
        for (i, end) in all.iter().zip(ends(places.collect())) {
            let finding = &mut findings[*i];
            let entry = finding.entry.to_mut();
            entry.name = format!("{} ({end})", entry.name);
            finding.apart = Some(end);
        }
    }
}

fn place(path: &Path, is_build: bool, is_in_project: bool) -> Place {
    let names = path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    });
    let mut folder: Vec<_> = names.collect();
    let file = if is_build { folder.pop() } else { None };
    Place {
        folder,
        file,
        is_in_project,
    }
}

/// The shortest end of each that no other one has.
fn ends(mut places: Vec<Place>) -> Vec<String> {
    let mut number: HashMap<Vec<String>, usize> = HashMap::new();
    for place in &places {
        *number.entry(place.folder.clone()).or_default() += 1;
    }
    for place in &mut places {
        // The project says enough if it only has this one. What is right in the home has none.
        if place.is_in_project && number[&place.folder] == 1 && !place.folder.is_empty() {
            place.file = None;
        }
    }
    let most = places.iter().map(|place| place.folder.len()).max();
    let mut ends: Vec<Option<String>> = vec![None; places.len()];
    for names in 1..=most.unwrap_or(0).max(1) {
        let mut number: HashMap<String, usize> = HashMap::new();
        let all: Vec<_> = places.iter().map(|place| place.end(names)).collect();
        for end in &all {
            *number.entry(end.clone()).or_default() += 1;
        }
        for (end, this) in ends.iter_mut().zip(all) {
            if end.is_none() && number[&this] == 1 {
                *end = Some(this);
            }
        }
    }
    let whole = |place: &Place| place.end(place.folder.len());
    let ends = ends.into_iter().zip(&places);
    ends.map(|(end, place)| end.unwrap_or_else(|| whole(place)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_are_told_apart_by_as_little_as_it_takes() {
        for (paths, expected) in [
            (&["dev/harbor/target"][..], &["harbor"][..]),
            (
                &["dev/harbor/target", "old/harbor/target", "dev/purgd/target"],
                &["dev/harbor", "old/harbor", "purgd"],
            ),
            // One is right in the home, so it can't say more.
            (
                &["harbor/target", "dev/harbor/target"],
                &["harbor", "dev/harbor"],
            ),
            (
                &["dev/harbor/.venv", "dev/harbor/.tox", "dev/api/.venv"],
                &["harbor/.venv", "harbor/.tox", "api"],
            ),
            (&["node_modules"], &["node_modules"]),
            // An environment is no project itself, so its own name stays.
            (&["dev/api/venv", "venv"], &["api/venv", "venv"]),
        ] {
            let places = paths.iter().map(|path| {
                let path = Path::new(path);
                place(path, true, !path.ends_with("venv"))
            });
            assert_eq!(ends(places.collect()), expected);
        }
    }
}
