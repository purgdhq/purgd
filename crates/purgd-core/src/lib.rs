//! The purgd engine: platform, walker, store, catalog, assessment and cleanup.
//!
//! All safety checks live here, once. The CLI and the app only call into it.

pub mod assess;
pub mod catalog;
pub mod platform;
pub mod store;
pub mod trash;
pub mod walker;
