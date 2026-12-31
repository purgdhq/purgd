//! What a thing that can go is one of. In a list, those of a kind are in one group.

use serde::Deserialize;

use super::{BuiltIn, Clean, Entry};

/// For what is never in a group. It has to be said, so that no entry just lacks its kind.
const NONE: &str = "none";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Kind {
    name: String,
    /// One sentence about all of it.
    what: String,
}

impl BuiltIn {
    pub(crate) fn about_kind(&self, name: &str) -> &str {
        let kind = self.kind.iter().find(|kind| kind.name == name);
        kind.map_or("", |kind| &kind.what)
    }

    pub(super) fn read(text: &str) -> Result<Self, String> {
        let mut all: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        if let Some(kind) = all.kind.iter().find(|kind| kind.what.is_empty()) {
            return Err(format!("the kind “{}” doesn't say what it is", kind.name));
        }
        let mut unused: Vec<_> = all.kind.iter().map(|kind| kind.name.clone()).collect();
        let builds = all.build.iter_mut().map(|build| &mut build.entry);
        let versions = all.version.iter_mut().map(|tool| &mut tool.entry);
        let replaced = all.replaced.iter_mut().map(|app| &mut app.entry);
        let installers = all.downloads.installer.iter_mut().map(|one| &mut one.entry);
        let entries = all.entry.iter_mut().chain(builds);
        for entry in entries.chain(versions).chain(replaced).chain(installers) {
            let can_go = !entry.verdict().stays() && entry.clean == Clean::Trash;
            let name = &entry.name;
            match &entry.kind {
                None if can_go => return Err(format!("“{name}” needs a kind")),
                Some(_) if !can_go => return Err(format!("“{name}” can't go, so it has no kind")),
                Some(kind) if kind == NONE => entry.kind = None,
                Some(kind) if !all.kind.iter().any(|one| one.name == *kind) => {
                    return Err(format!("“{name}” has the unknown kind “{kind}”"));
                }
                kind => unused.retain(|one| Some(one) != kind.as_ref()),
            }
        }
        // These have rows of their own in every list.
        let (left, app) = (&all.leftover, &all.app);
        let others = [
            &left.snap,
            &left.flatpak,
            &left.kernel,
            &left.apt,
            &left.dnf,
            &left.pacman,
            &left.log,
            &left.crashes,
            &all.copies.one,
            &all.copies.all,
        ];
        let of_apps = [
            &app.itself,
            &app.gone,
            &app.file,
            &app.menu,
            &app.data,
            &app.cache,
        ];
        let has_kind = |entry: &&&Entry| entry.kind.is_some();
        if let Some(entry) = others.iter().chain(&of_apps).find(has_kind) {
            return Err(format!("“{}” is never in a group", entry.name));
        }
        match unused.first() {
            Some(kind) => Err(format!("nothing is of the kind “{kind}”")),
            None => Ok(all),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = include_str!("../../catalog.toml");

    #[test]
    fn whatever_can_go_says_what_kind_it_is() {
        assert!(BuiltIn::read(CATALOG).is_ok());
        let of_pip = "name = \"pip cache\"\nkind = \"Package caches\"\n";
        let of_uv = "name = \"Tools from uv\"\n";
        let ollama = "name = \"Ollama models of the system\"\n";
        let old = "name = \"Old installers\"\nwhat = ";
        for (from, to, error) in [
            (of_pip, "name = \"pip cache\"\n", "needs a kind"),
            (
                of_pip,
                "name = \"pip cache\"\nkind = \"Package cache\"\n",
                "unknown kind",
            ),
            (
                of_uv,
                "name = \"Tools from uv\"\nkind = \"App caches\"\n",
                "can't go",
            ),
            (
                ollama,
                "name = \"Ollama models of the system\"\nkind = \"AI models\"\n",
                "can't go",
            ),
            (
                "name = \"<App> cache\"\n",
                "name = \"<App> cache\"\nkind = \"App caches\"\n",
                "never in a group",
            ),
            (
                old,
                "name = \"Nothing\"\nwhat = \"Nothing\"\n[[kind]]\nname = \"Old installers\"\nwhat = ",
                "nothing is of the kind",
            ),
        ] {
            assert_eq!(CATALOG.matches(from).count(), 1, "{from}");
            let wrong = BuiltIn::read(&CATALOG.replace(from, to)).err();
            assert!(
                wrong.as_ref().is_some_and(|text| text.contains(error)),
                "{wrong:?}"
            );
        }
    }
}
