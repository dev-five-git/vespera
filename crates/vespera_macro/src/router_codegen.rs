//! Router code generation and macro input parsing.
//!
//! Public API is re-exported from child modules to preserve
//! `crate::router_codegen::...` call paths.

mod docs;
mod export;
mod generator;
mod info;
mod input;
mod input_env;
mod path_segments;
mod route_dir;
mod security_dsl;

#[cfg(feature = "mcp")]
pub use export::walk_schemas;
pub use export::{
    ExportAppInput, apply_export_prefix, namespace_export_schemas, rewrite_schema_refs,
    schema_namespace_from_prefix,
};
pub use generator::{EmbeddedDocs, generate_router_code, parse_cfg_predicates};
#[cfg(test)]
pub use info::InfoArgs;
pub use input::{AutoRouterInput, ProcessedVesperaInput, process_vespera_input};
pub use route_dir::{route_dir_module_path, validate_route_dir};
