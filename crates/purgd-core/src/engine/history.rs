//! What purgd did before.

use std::collections::HashMap;

use serde::Serialize;

use super::{Engine, Failure, Result};
use crate::failure::joined;
use crate::store::{Status, What};
use crate::walker::now;

#[derive(Serialize)]
pub struct History {
    /// Local time, like `when` below.
    pub now: String,
    /// Only what left the Trash.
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

impl Engine {
    pub fn history(&self) -> Result<History> {
        let store = self.store()?;
        let (mut names, mut months) = (HashMap::new(), HashMap::<String, u64>::new());
        let mut runs: Vec<Run> = Vec::new();
        for action in store.actions()? {
            let when = store.local_time(action.time)?;
            if action.what == What::Delete {
                *months.entry(when[..7].to_owned()).or_default() += action.bytes;
            }
            if let Some(name) = action.item {
                names.insert(action.path.clone(), name);
            }
            let name = names.get(&action.path).cloned();
            let name = name.unwrap_or_else(|| action.path.display().to_string());
            let is_known = action.result != Status::Started;
            let error = match action.result {
                Status::Done => None,
                Status::Started => Some(Failure::new("the log doesn't say how it ended", "")),
                Status::Failed(why) => Some(why),
            };
            match runs.last_mut() {
                Some(last)
                    if last.run == action.run
                        && last.what == action.what
                        && last.error.is_none()
                        && error.is_none() =>
                {
                    last.bytes += action.bytes;
                    let at = last.sizes.partition_point(|size| *size >= action.bytes);
                    last.sizes.insert(at, action.bytes);
                    last.items.insert(at, name);
                }
                _ => runs.push(Run {
                    when,
                    what: action.what,
                    bytes: action.bytes,
                    items: vec![name],
                    error,
                    is_known,
                    run: action.run,
                    sizes: vec![action.bytes],
                }),
            }
        }
        runs.reverse();
        let today = store.local_time(now())?;
        let number = |text: &str| text.parse::<u32>().unwrap_or(0);
        let this = number(&today[..4]) * 12 + number(&today[5..7]) - 1;
        let last_six = (this - 5..=this).map(|month| {
            let month = format!("{}-{:02}", month / 12, month % 12 + 1);
            let bytes = months.get(&month).copied().unwrap_or(0);
            (month, bytes)
        });
        Ok(History {
            freed_bytes: months.values().sum(),
            months: last_six.collect(),
            now: today,
            runs,
        })
    }
}
