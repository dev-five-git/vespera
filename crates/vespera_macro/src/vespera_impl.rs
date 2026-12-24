//! Core implementation of vespera! and `export_app`! macros.
//!
//! The public orchestrator entry points are re-exported from the
//! `orchestrator` child module; every other helper stays crate-internal and is
//! imported directly from its owning child module.

mod cache;
mod cron_discovery;
mod docs_gzip;
mod export_names;
mod invocation;
pub mod json;
mod macro_dev;
mod merge_conflicts;
mod merge_lookup;
mod openapi_io;
mod orchestrator;
mod path_utils;
mod profile;
mod route_hash;
mod route_merge;
mod schema_merge;
mod sidecar_write;
pub mod stable_hash;
mod stamps;
mod storage_verdicts;
mod tag_gc;

pub use orchestrator::{process_export_app, process_vespera_macro};
/// For the hermetic-environment test in `env_access`.
#[cfg(test)]
pub use path_utils::find_target_dir;
