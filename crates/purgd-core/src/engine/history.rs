//! What purgd did before.

use std::collections::HashMap;

use serde::Serialize;

use super::{Engine, Failure, Result};
use crate::age::Age;
use crate::failure::joined;
use crate::store::{Action, Status, What};

#[derive(Serialize)]
pub struct History {
    /// Local time, like `when` below.
    pub now: String,
    /// What left the Trash, and apps that were removed.
    pub freed_bytes: u64,
    /// Newest first.
    pub runs: Vec<Run>,
}

#[derive(Serialize)]
pub struct Run {
    /// Local time, like `2026-12-31T23:59:59`.
    pub when: String,
    /// By the calendar, so what was before midnight isn't from today.
    #[serde(skip)]
    pub age: Age,
    pub what: What,
    pub bytes: u64,
    /// Largest first.
    pub items: Vec<String>,
    /// Why it was not done, or not known.
    #[serde(serialize_with = "joined")]
    pub error: Option<Failure>,
    /// Whether the log says how it ended.
    pub is_known: bool,
    #[serde(skip)]
    run: i64,
    /// Of each item.
    #[serde(skip)]
    sizes: Vec<u64>,
}

impl Run {
    fn new(action: Action, when: String, age: Age, name: String) -> Self {
        Self {
            when,
            age,
            what: action.what,
            bytes: action.bytes,
            items: vec![name],
            is_known: action.result != Status::Started,
            error: match action.result {
                Status::Done => None,
                Status::Started => Some(Failure::new("the log doesn't say how it ended", "")),
                Status::Failed(why) => Some(why),
            },
            run: action.run,
            sizes: vec![action.bytes],
        }
    }

    /// Whether both were done at once. What went wrong stands alone.
    fn is_with(&self, other: &Self) -> bool {
        let is_same = self.run == other.run && self.what == other.what;
        is_same && self.error.is_none() && other.error.is_none()
    }

    fn add(&mut self, other: Self) {
        self.bytes += other.bytes;
        let at = self.sizes.partition_point(|size| *size >= other.bytes);
        self.sizes.splice(at..at, other.sizes);
        self.items.splice(at..at, other.items);
    }
}

impl Engine {
    pub fn history(&self) -> Result<History> {
        let store = self.store()?;
        let (seconds, mut names, mut freed_bytes) = ((self.now)(), HashMap::new(), 0);
        let now = store.local_time(seconds)?;
        let mut runs: Vec<Run> = Vec::new();
        for mut action in store.actions()? {
            let when = store.local_time(action.time)?;
            if matches!(action.what, What::Delete | What::Remove) {
                freed_bytes += action.bytes;
            }
            if let Some(name) = action.item.take() {
                names.insert(action.path.clone(), name);
            }
            let name = names.get(&action.path).cloned();
            let name = name.unwrap_or_else(|| action.path.display().to_string());
            let age = match now[..10] == when[..10] {
                true => Age::Today,
                false => Age::of(action.time, seconds).max(Age::Yesterday),
            };
            let run = Run::new(action, when, age, name);
            match runs.last_mut() {
                Some(last) if last.is_with(&run) => last.add(run),
                _ => runs.push(run),
            }
        }
        runs.reverse();
        Ok(History {
            freed_bytes,
            now,
            runs,
        })
    }
}
