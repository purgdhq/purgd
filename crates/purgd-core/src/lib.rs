//! All safety checks live here, once. The CLI and the app only call into it.
#![deny(unsafe_code)]

pub mod age;
pub mod apps;
pub mod assess;
mod builds;
pub mod catalog;
pub mod clean;
mod copies;
pub mod downloads;
pub mod dpkg;
pub mod engine;
mod failure;
mod key_file;
pub mod leftovers;
mod names;
pub mod platform;
mod run;
mod snapd;
pub use run::end_agent;
pub mod store;
pub mod trash;
mod unknown;
pub mod walker;

/// Paths don't have to be UTF-8, but JSON does.
fn lossy<S: serde::Serializer>(path: &std::path::Path, json: S) -> Result<S::Ok, S::Error> {
    json.serialize_str(&path.to_string_lossy())
}

fn lossy_or_none<S: serde::Serializer>(
    path: &Option<std::path::PathBuf>,
    json: S,
) -> Result<S::Ok, S::Error> {
    let text = path.as_ref().map(|path| path.to_string_lossy());
    serde::Serialize::serialize(&text, json)
}
