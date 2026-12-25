//! Schema generation module for `OpenAPI`.
//!
//! This module provides functionality for converting Rust types (structs, enums)
//! into OpenAPI-compatible JSON Schema definitions.
//!
//! # Overview
//!
//! The schema module is responsible for the critical task of converting arbitrary Rust types
//! into JSON Schema representations that can be included in `OpenAPI` specs. It handles:
//! - Primitive types (String, i32, bool, etc.)
//! - Complex types (Vec, Option, `HashMap`)
//! - User-defined structs and enums
//! - Serde attribute processing (rename, `rename_all`, default, skip)
//! - Generic type parameters
//! - Circular reference detection
//!
//! # Module Structure
//!
//! - `serde_attrs` - Extract serde attributes (`rename_all`, skip, default, etc.)
//! - `generics` - Generic type parameter substitution
//! - `struct_schema` - Struct to JSON Schema conversion
//! - `enum_schema` - Enum to JSON Schema conversion
//! - `type_schema` - Type to `SchemaRef` conversion (main entry point)
//!
//! # Key Functions
//!
//! - `parse_type_to_schema_ref` - Convert any Rust type to `SchemaRef`
//! - [`parse_struct_to_schema`] - Convert struct to JSON Schema object
//! - [`parse_enum_to_schema`] - Convert enum to JSON Schema (oneOf or enum array)
//! - [`extract_rename_all`] - Extract serde `rename_all` attribute

mod embedded;
mod enum_schema;
mod garde_rules;
mod generics;
pub mod ident_text;
pub mod item_memo;
pub mod request_view;
pub mod schema_attrs;
mod scoped_ident;
mod self_type;
mod serde_attrs;
mod struct_schema;
mod type_schema;
pub mod wire_override;

// Re-export public API
pub use enum_schema::{
    internally_tagged_non_object_message, parse_enum_to_schema, validate_enum_for_schema,
};
pub use garde_rules::refuses_none;
pub use generics::substitute_type;
pub use generics::{declared_projection_error, parameter_bounds, substitute_checked};
pub use scoped_ident::{definition_key, lookup_key, registry_keys};
pub use serde_attrs::{
    SerdeKeys, SerdeSide, derives_serialize, extract_aliases, extract_default,
    extract_deny_unknown_fields, extract_doc_comment, extract_field_codec,
    extract_field_rename_for, extract_field_rename_owned, extract_flatten, extract_rename_all,
    extract_rename_all_for, extract_schema_default, extract_serde_rename_all,
    extract_serde_skip_flags, extract_skip, extract_transparent, rename_field,
    strip_raw_prefix_owned,
};
pub use struct_schema::{apply_field_rules, parse_struct_to_schema, single_emitted_field};
pub(in crate::parser) use struct_schema::{flattened_member, may_be_missing, peel, some_value};
pub(in crate::parser) use type_schema::is_external_crate_root;
// Re-export for internal use within the parser module. `parse_type_to_schema_ref`
// is reached directly via the `type_schema` submodule path where needed.
pub use type_schema::generic_instances;
pub use type_schema::nullable::nullable as nullable_schema_ref;
pub use type_schema::{LIMITS as CONVERSION_LIMITS, Limits, merge_stopped, take_stopped};
pub use type_schema::{attribute_types, rewrite_attribute_types};
pub(in crate::parser) use type_schema::{const_argument_exprs, substitute_const_type};
pub use type_schema::{
    is_builtin_openapi_type, is_chrono_time_delta_path, is_primitive_type, parse_type_to_schema_ref,
};
