//! What purgd did before.

use std::collections::HashMap;

use serde::Serialize;

use super::{Engine, Failure, Result};
use crate::failure::joined;
use crate::store::{Action, Status, What};

#[derive(Serialize)]
pub struct History {
    /// Local time, like `when` below.
    pub now: String,
    /// What left the Trash, and apps that were removed.
    pub freed_bytes: u64,
    /// The last six, like `2026-12`.
    pub months: Vec<(String, u64)>,
    /// Newest first.
    pub runs: Vec<Run>,
}

#[derive(Serialize)]
pub struct Run {
    /// Local time, like `2026-12-31T23:59:59`.
    pub when: String,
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
    fn new(action: Action, when: String, name: String) -> Self {
        Self {
            when,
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
        let (mut names, mut months) = (HashMap::new(), HashMap::<String, u64>::new());
        let mut runs: Vec<Run> = Vec::new();
        for mut action in store.actions()? {
            let when = store.local_time(action.time)?;
            if matches!(action.what, What::Delete | What::Remove) {
                *months.entry(when[..7].to_owned()).or_default() += action.bytes;
            }
            if let Some(name) = action.item.take() {
                names.insert(action.path.clone(), name);
            }
            let name = names.get(&action.path).cloned();
            let name = name.unwrap_or_else(|| action.path.display().to_string());
            let run = Run::new(action, when, name);
            match runs.last_mut() {
                Some(last) if last.is_with(&run) => last.add(run),
                _ => runs.push(run),
            }
        }
        runs.reverse();
        let now = store.local_time((self.now)())?;
        Ok(History {
            freed_bytes: months.values().sum(),
            months: last_six(&now, &months),
            now,
            runs,
        })
    }
}

fn last_six(now: &str, months: &HashMap<String, u64>) -> Vec<(String, u64)> {
    let number = |text: &str| text.parse::<u32>().unwrap_or(0);
    let this = number(&now[..4]) * 12 + number(&now[5..7]) - 1;
    let last_six = (this - 5..=this).map(|month| {
        let month = format!("{}-{:02}", month / 12, month % 12 + 1);
        let bytes = months.get(&month).copied().unwrap_or(0);
        (month, bytes)
    });
    last_six.collect()
}
