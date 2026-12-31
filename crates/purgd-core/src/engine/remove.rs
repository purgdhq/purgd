//! Apps that go, with all that belongs to them.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Engine, Failure, Found, Result};
use crate::apps::appimage::bytes;
use crate::apps::folder::lone_file;
use crate::apps::{App, Computer, Folder, Installed, Leaving, Tool};
use crate::assess::{Finding, Source};
use crate::catalog::{BUILT_IN, Catalog, Entry};
use crate::clean::PlanItem;
use crate::failure::{quote, shown};
use crate::leftovers::filled;
use crate::platform::{id_of, modified, space_of};
use crate::store::{Action, Status, What};
use crate::unknown::Show;
use crate::walker::last_change;

/// An app in a list. Numbers are those of the items in a report.
pub struct Leaver {
    /// Stands for all of it. It has no tick of its own.
    pub whole: usize,
    /// The app itself, if it isn't gone yet, then what belongs to it.
    pub items: Vec<usize>,
    pub app: Arc<Leaving>,
    pub(super) folders: Folders,
}

/// What an app has in the home, each with what it is.
type Folders = Vec<(PathBuf, Entry)>;

impl Engine {
    pub(super) fn computer(&self) -> Computer<'_> {
        Computer {
            root: &self.root,
            home: &self.home,
            mounts: &self.mounts,
            catalog: &self.catalog,
            open_files: self.open_files,
        }
    }

    /// For each name, the apps that it can mean. Never none.
    pub fn apps(&self, names: &[String]) -> Result<Vec<Vec<App>>> {
        let installed = Installed::read(self.computer());
        let found = names.iter().map(|name| {
            let apps = installed.called(name).into_iter();
            let mut apps: Vec<_> = apps.cloned().collect();
            // One package can have several entries. The name is of the one that was meant.
            apps.dedup_by_key(|app| app.id());
            match apps.is_empty() {
                false => Ok(apps),
                true if let Some(file) = lone_file(name, self.computer()) => Err(Failure::new(
                    format!(
                        "{name} is only the file {}, without a folder of its own, so purgd leaves it.",
                        shown(&file, &self.home.path)
                    ),
                    "Delete it yourself.",
                )),
                true if installed.is_partly_there(name) => Err(Failure::with_command(
                    format!("{name} is only partly installed or removed, so purgd leaves it."),
                    "Let apt finish it.",
                    Tool::Apt.command(name),
                )),
                true => Err(Failure::new(
                    format!(
                        "There is no app called {} that purgd can remove.",
                        quote(name)
                    ),
                    "Use its name in your menu, or remove it as you installed it.",
                )),
            }
        });
        found.collect()
    }

    /// These apps, and what belongs to them. Fails with a reason if one of them has to stay.
    pub fn leaving(&self, apps: &[App]) -> Result<Found<'_>> {
        let (computer, open) = (self.computer(), (self.open_files)()?);
        let installed = Installed::read(computer);
        let (mut seen, mut counted) = (HashSet::new(), BTreeSet::new());
        let apps = apps.iter().filter(|app| seen.insert(app.id()));
        let leaving =
            apps.map(|app| installed.leaving(app, computer, &open, &mut counted, &self.stop));
        let leaving = leaving.map(|app| Ok(self.with_folders(app?, &installed)));
        self.found_of(leaving.collect::<Result<_>>()?)
    }

    /// Apps that are gone, but left something. Can be none.
    pub fn gone(&self) -> Result<Found<'_>> {
        let computer = self.computer();
        let installed = Installed::read(computer);
        let actions = self.store()?.actions()?.into_iter().rev();
        let removed = actions.filter(|action| action.result == Status::Done);
        let removed = removed.filter_map(|action| action.app);
        let gone = installed.gone(removed.collect(), computer);
        let gone = gone.into_iter();
        let gone = gone.map(|app| self.with_folders(app, &installed));
        let mut found = self.found_of(gone.collect())?;
        found.apps.retain(|leaver| !leaver.items.is_empty());
        Ok(found)
    }

    /// What the apps have in these folders.
    pub(super) fn found_of(&self, apps: Vec<(Arc<Leaving>, Folders)>) -> Result<Found<'_>> {
        let entries: BTreeMap<_, _> = apps
            .iter()
            .flat_map(|(_, folders)| folders.clone())
            .collect();
        let paths: BTreeSet<_> = entries.keys().cloned().collect();
        let mut found = self.look_at(paths, None, Show::OfApps(&entries), &|_| {})?;
        for (leaving, folders) in apps {
            found.add_app(leaving, folders);
        }
        Ok(found)
    }

    fn with_folders(&self, app: Leaving, installed: &Installed) -> (Arc<Leaving>, Folders) {
        let folders = installed.folders(&app.app, self.computer()).into_iter();
        let folders = folders.map(|folder| (folder.path.clone(), self.entry_of(&folder, &app.app)));
        let folders = folders.collect();
        (Arc::new(app), folders)
    }

    /// What a folder of an app is.
    fn entry_of(&self, folder: &Folder, app: &App) -> Entry {
        let entry = match folder.is_cache {
            true => &BUILT_IN.app.cache,
            false if self.catalog.has_profile(&folder.path) => &BUILT_IN.app.profile,
            false => &BUILT_IN.app.data,
        };
        let why = match folder.is_by_name {
            true => format!(
                "It has the name of {}. Look whether it is really its own",
                app.name
            ),
            false => "Only you know whether you still need it".to_owned(),
        };
        filled(entry, &[("<App>", &app.name), ("<why>", &why)])
    }

    /// Removes an app that is ready in the plan. Everything else of the plan is for
    /// [`clean`](Self::clean) after that. `on_start` is called once it must not be stopped.
    pub fn remove(&self, item: &PlanItem, on_start: &dyn Fn()) -> Result<Action> {
        let leaving = item.app.as_ref().filter(|_| item.is_app());
        let Some(leaving) = leaving else {
            return Err(Failure::new("It isn't an app.", ""));
        };
        let store = self.store()?;
        let mut action = Action::new(What::Remove, &item.path, 0, Status::Started);
        action.item = Some(leaving.app.name.clone());
        action.app = Some(leaving.app.clone());
        // Without a log, nothing is removed.
        let row = store.log(None, &action)?;
        let computer = Computer {
            catalog: &self.catalog.reloaded(),
            ..self.computer()
        };
        // Only here nobody else says how much it is.
        let is_folder = leaving.app.tool == Tool::SystemFolder;
        let measured = || space_of(is_folder.then(|| item.path.clone()).into_iter().collect());
        let before = measured();
        action.result = match leaving.remove(computer, &self.stop, on_start) {
            Ok(copy) => {
                action.copy = copy;
                Status::Done
            }
            Err(why) => Status::Failed(why),
        };
        if action.result == Status::Done {
            action.bytes = match is_folder {
                true => before.saturating_sub(measured()),
                false => item.bytes,
            };
        }
        let logged = store.log(Some(row), &action);
        action.unlogged = logged.err().map(|error| error.to_string());
        Ok(action)
    }
}

/// The scan doesn't list small files, but a rule can protect one.
fn kept_in<'c>(folder: &Path, entry: &Entry, catalog: &'c Catalog) -> Option<&'c Entry> {
    let is_there = |rule: &&Entry| {
        let path = rule.path.as_path();
        path.is_some_and(|path| {
            fs::symlink_metadata(&path).is_ok() && catalog.kept_from_app(&path).is_some()
        })
    };
    catalog
        .kept_inside(folder, entry)
        .into_iter()
        .find(is_there)
}

impl Found<'_> {
    /// Whether it is the profile of a browser, with bookmarks and saved passwords.
    pub fn has_profile(&self, finding: &Finding) -> bool {
        self.engine.catalog.has_profile(&finding.path)
    }

    /// Whether this app can't take this folder along, which has these findings.
    pub(super) fn has_to_stay(&self, app: &App, folder: &Path, inside: &[&Finding]) -> bool {
        let catalog = &self.engine.catalog;
        let stays = |one: &&Finding| match app.tool {
            // It deletes them for good.
            Tool::Snap => catalog.kept_of_app(&one.path).is_some(),
            _ => catalog.kept_from_app(&one.path).is_some(),
        };
        inside.iter().any(stays) || kept_in(folder, &Entry::default(), catalog).is_some()
    }

    /// Adds a row for the app and one that stands for all of it, and connects it to what the look
    /// found in its folders.
    fn add_app(&mut self, app: Arc<Leaving>, folders: Folders) {
        let catalog = &self.engine.catalog;
        let findings = &mut self.assessment.findings;
        let mut items = Vec::new();
        for (i, finding) in findings.iter_mut().enumerate() {
            if folders
                .iter()
                .any(|(folder, _)| finding.path.starts_with(folder))
            {
                finding.app = Some(app.clone());
                if let Some(rule) = kept_in(&finding.path, &finding.entry, catalog)
                    && finding.clean.take().is_some()
                {
                    let name = &rule.name;
                    let why = "Can't be cleaned as a whole, because this has to stay";
                    finding.reason = Some(format!("{why}: {name}"));
                }
                items.extend((!finding.verdict.stays()).then_some(i));
            }
        }
        items.sort_by(|one, other| findings[*one].place().cmp(&findings[*other].place()));
        let App {
            name, tool, place, ..
        } = &app.app;
        let texts = [("<App>", &**name), ("<source>", &app.app.source())];
        let itself = match (app.is_gone, app.is_file()) {
            (true, _) => &BUILT_IN.app.gone,
            (false, true) if *tool == Tool::Folder => &BUILT_IN.app.folder,
            (false, true) => &BUILT_IN.app.file,
            (false, false) => &BUILT_IN.app.itself,
        };
        let mut entry = filled(itself, &texts);
        if app.data.is_some() {
            entry.if_removed += ". Its data goes too and can't be restored";
        }
        let entry: Cow<Entry> = Cow::Owned(entry);
        // One that is gone is where it left something, if that is one place.
        let place = match (app.is_gone, &folders[..]) {
            (false, _) => place,
            (true, [(only, _)]) => only,
            (true, _) => Path::new(""),
        };
        let row = |bytes, newest| Finding {
            app: Some(app.clone()),
            in_use: app.in_use.clone(),
            ..Finding::new(
                Source::App,
                entry.clone(),
                place.to_owned(),
                (0, 0),
                bytes,
                newest,
            )
        };
        if app.is_file() {
            let files = app.files().enumerate().filter_map(|(i, path)| {
                let entry = match i {
                    0 => entry.clone(),
                    _ => Cow::Owned(filled(&BUILT_IN.app.menu, &texts)),
                };
                let meta = fs::symlink_metadata(path).ok()?;
                let id = id_of(&meta);
                let (bytes, newest, changed) = match i {
                    0 => (app.bytes, app.newest, app.changed),
                    _ => (bytes(path), modified(path), last_change(&meta)),
                };
                Some(Finding {
                    app: Some(app.clone()),
                    last_change: changed,
                    in_use: app.in_use.clone(),
                    ..Finding::new(Source::AppFile, entry, path.to_owned(), id, bytes, newest)
                })
            });
            let first = findings.len();
            findings.extend(files);
            items.splice(0..0, first..findings.len());
        } else if !app.is_gone {
            items.insert(0, findings.len());
            findings.push(row(app.bytes, app.newest));
        }
        let bytes = items.iter().map(|i| findings[*i].freed).sum();
        let newest = items.iter().map(|i| findings[*i].newest).max();
        let whole = findings.len();
        findings.push(Finding {
            clean: None,
            ..row(bytes, newest.unwrap_or(0))
        });
        self.apps.push(Leaver {
            whole,
            items,
            app,
            folders,
        });
    }
}
