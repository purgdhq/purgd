//! Tells things with the same name apart: "Rust build output (harbor)".

use std::collections::HashMap;
use std::path::{Component, Path};

use crate::assess::{Finding, Source};
use crate::catalog::Clean;

/// Where one of them is, from the home.
struct Place {
    /// Of what a build tool made, this is what it is in.
    folder: Vec<String>,
    /// In that, if the folder alone doesn't say which one this is.
    file: Option<String>,
    is_in_project: bool,
    /// How many names of the folder lead to the repository that it is in.
    repository: Option<usize>,
    /// How many names of the folder are shown, from the end.
    names: usize,
}

impl Place {
    fn end(&self) -> String {
        let folder = &self.folder[self.folder.len().saturating_sub(self.names)..];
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
            let repository = repository(path, home).filter(|_| is_build);
            place(path, is_build, finding.is_in_project(), repository)
        });
        for (i, end) in all.iter().zip(ends(places.collect())) {
            let finding = &mut findings[*i];
            let entry = finding.entry.to_mut();
            entry.name = format!("{} ({end})", entry.name);
            finding.apart = Some(end);
        }
    }
}

/// The nearest one above this path. The home itself is none, also if its settings are in one.
fn repository(path: &Path, home: &Path) -> Option<usize> {
    let is_one = |folder: &&Path| {
        let git = home.join(folder).join(".git").symlink_metadata();
        git.is_ok_and(|git| git.is_dir() || git.is_file())
    };
    let folders = path.ancestors().skip(1);
    let mut folders = folders.filter(|folder| folder.is_relative() && folder.file_name().is_some());
    folders.find(is_one).map(|folder| folder.iter().count())
}

fn place(path: &Path, is_build: bool, is_in_project: bool, repository: Option<usize>) -> Place {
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
        repository,
        names: 1,
    }
}

/// The shortest end of each that no other one has.
fn ends(mut places: Vec<Place>) -> Vec<String> {
    let mut number: HashMap<Vec<String>, usize> = HashMap::new();
    let mut in_one: HashMap<Vec<String>, usize> = HashMap::new();
    for place in &places {
        *number.entry(place.folder.clone()).or_default() += 1;
        if let Some(names) = place.repository {
            *in_one.entry(place.folder[..names].to_vec()).or_default() += 1;
        }
    }
    for place in &mut places {
        // The project says enough if it only has this one. What is right in the home has none.
        if place.is_in_project && number[&place.folder] == 1 && !place.folder.is_empty() {
            place.file = None;
        }
        if let Some(names) = place.repository {
            if in_one[&place.folder[..names]] == 1 {
                place.folder.truncate(names);
                place.file = None;
            }
            place.names = place.folder.len() - names + 1;
        }
    }
    loop {
        let ends: Vec<_> = places.iter().map(Place::end).collect();
        let mut number: HashMap<&str, usize> = HashMap::new();
        for end in &ends {
            *number.entry(end).or_default() += 1;
        }
        let mut is_done = true;
        for (place, end) in places.iter_mut().zip(&ends) {
            if number[&**end] > 1 && place.names < place.folder.len() {
                place.names += 1;
                is_done = false;
            }
        }
        if is_done {
            return ends;
        }
    }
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
            // A part of a repository has its name.
            (&["dev/harbor//src-tauri/target"], &["harbor"]),
            (&["dev/harbor//tools/venv"], &["harbor"]),
            (
                &["dev/ports//app/target", "dev/ports//service/target"],
                &["ports/app", "ports/service"],
            ),
            (
                &["dev/ports//target", "dev/ports//app/target"],
                &["ports", "ports/app"],
            ),
            (
                &["dev/harbor//a/target", "old/harbor//b/target"],
                &["dev/harbor", "old/harbor"],
            ),
            // Without one, others can end like a part of one.
            (
                &[
                    "dev/ports//app/target",
                    "dev/ports//web/target",
                    "x/ports/app/target",
                    "y/app/target",
                ],
                &["dev/ports/app", "ports/web", "x/ports/app", "y/app"],
            ),
        ] {
            // A repository ends with two slashes here.
            let places = paths.iter().map(|path| {
                let repository = path.split_once("//").map(|(start, _)| start);
                let repository = repository.map(|start| Path::new(start).iter().count());
                let path = Path::new(path);
                place(path, true, !path.ends_with("venv"), repository)
            });
            assert_eq!(ends(places.collect()), expected);
        }
    }
}
