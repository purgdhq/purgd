//! What is in the Trash, and what can happen to it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde::Serialize;

use super::find::slug;
use super::{Engine, Inside, Result};
use crate::age::Age;
use crate::store::{Action, Status, What};
use crate::trash::{Trash, TrashError, TrashItem};

#[derive(Clone, Debug, Serialize)]
pub struct Trashed {
    pub id: String,
    /// What it was, if purgd moved it.
    pub name: Option<String>,
    /// What purgd knows about it.
    #[serde(skip)]
    pub what: Option<String>,
    /// Where it was, or else its name in the Trash.
    #[serde(serialize_with = "crate::lossy")]
    pub path: PathBuf,
    pub bytes: u64,
    pub moved: Option<i64>,
    /// Whether purgd may show what is in it. Of what is private, only the size is known.
    #[serde(skip)]
    pub opens: bool,
    #[serde(skip)]
    item: TrashItem,
}

impl Trashed {
    /// Whether purgd moved it. Only the user can say if others may be deleted.
    pub fn is_ours(&self) -> bool {
        self.name.is_some()
    }

    /// Its name in the Trash, which no other one has.
    pub fn file(&self) -> &Path {
        Path::new(&self.item.name)
    }
}

impl Engine {
    /// What is in the Trash, newest day first, and the largest of each day first.
    pub fn trash(&self) -> Result<Vec<Trashed>> {
        let (store, _) = self.store_or_memory()?;
        let mut cleaned = HashMap::new();
        for action in store.actions()? {
            // If it is in the Trash, one that only started was moved too.
            if action.what == What::Clean && !matches!(action.result, Status::Failed(_)) {
                let key = (Some(action.path), Some(store.local_time(action.time)?));
                cleaned.insert(key, action.item);
            }
        }
        let list = Trash::new(&self.home, &self.mounts)
            .list()?
            .into_iter()
            .map(|item| {
                let key = (item.original.clone(), item.deleted.clone());
                // Before purgd logged what it was.
                let name = cleaned
                    .remove(&key)
                    .map(|name| name.unwrap_or("Moved by purgd".into()));
                let is_open = |path: &PathBuf| self.catalog.opens(path, name.as_deref());
                let what = item.original.as_ref().zip(name.as_ref());
                let what = what.and_then(|(path, name)| self.catalog.what_was(path, name));
                Trashed {
                    what: what.map(str::to_owned),
                    opens: item.is_folder && item.original.as_ref().is_some_and(is_open),
                    id: slug(name.as_deref().unwrap_or(&item.name.to_string_lossy())),
                    name,
                    path: item.original.clone().unwrap_or_else(|| (&item.name).into()),
                    bytes: item.bytes,
                    moved: item.deleted.as_ref().and_then(|time| store.unix_time(time)),
                    item,
                }
            });
        let mut list: Vec<_> = list.collect();
        // The newest gets the plain name, so that means the last one cleaned.
        // The path decides between equal ones.
        list.sort_by_cached_key(|item| (Reverse(item.moved), item.path.clone()));
        let mut ids = HashSet::new();
        for item in &mut list {
            let (name, mut number) = (item.id.clone(), 1);
            while !ids.insert(item.id.clone()) {
                number += 1;
                item.id = format!("{name}-{number}");
            }
        }
        let now = (self.now)();
        // Equal ones keep the order from above.
        list.sort_by_key(|item| {
            let age = item.moved.map(|time| Age::of(time, now));
            (age.is_none(), age, Reverse(item.bytes))
        });
        Ok(list)
    }

    /// What is right in it, the largest first. Empty for what doesn't open.
    pub fn inside_trashed(&self, item: &Trashed) -> Result<Vec<Inside>> {
        if !item.opens {
            return Ok(Vec::new());
        }
        let (path, scan) = Trash::new(&self.home, &self.mounts).look_inside(&item.item)?;
        Ok(Inside::of(&path, &scan, 0)?)
    }

    /// Moves these back to where they were.
    pub fn restore(
        &self,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        self.restore_or_delete(What::Restore, items, on_item)
    }

    /// Deletes these for good. The caller must have shown exactly these to the user, who said yes.
    pub fn delete(
        &self,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        self.restore_or_delete(What::Delete, items, on_item)
    }

    fn restore_or_delete(
        &self,
        what: What,
        items: &[&Trashed],
        on_item: &mut dyn FnMut(&Action),
    ) -> Result<Vec<Action>> {
        let (mut store, mut is_real) = match what {
            What::Delete => self.store_or_memory()?,
            _ => (self.store()?, true),
        };
        let trash = Trash::new(&self.home, &self.mounts);
        let mut all = Vec::new();
        for item in items {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let result = match what {
                What::Delete => trash.delete(&store, &item.item),
                _ => trash.restore(&store, &item.item),
            };
            let failed = |error: TrashError| {
                Action::new(what, &item.path, item.bytes, Status::Failed(error.into()))
            };
            if what == What::Restore && result.is_ok() {
                // If this fails, a clean only shows it after the next scan.
                let _ = store.forget_scans();
            }
            all.push(result.unwrap_or_else(failed));
            on_item(&all[all.len() - 1]);
            if is_real {
                continue;
            }
            // There may be room for the log now.
            let real = self.store();
            match real.and_then(|real| real.log_all(&store).map(|()| real)) {
                Ok(real) => {
                    (store, is_real) = (real, true);
                    all.iter_mut().for_each(|action| action.unlogged = None);
                }
                Err(error) => {
                    let last = all.last_mut();
                    last.into_iter()
                        .for_each(|last| last.unlogged = Some(error.to_string()));
                }
            }
        }
        Ok(all)
    }
}
