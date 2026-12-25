//! The types of other crates the parser knows by their name.
//!
//! A signature is read by the last segment of each path (`Json`, `Path`,
//! `Uuid`), so a handler that imports such a type under another name (`use
//! axum::extract::Path as AxumPath;`, beside `std::path::Path`) showed
//! nothing the parser knows. The generator writes the type's own path in its
//! place first (`openapi_generator::component_schemas::shared_idents`), for the
//! names listed here.

use super::parameters::known_typed_header_name;
use super::response::is_response_name;
use super::schema::{is_builtin_openapi_type, is_external_crate_root};

/// The names no list of the parser's holds: request extractors, what wraps
/// one, and types told by more than their name (`serde_json::Map`,
/// `chrono::TimeDelta`, an `Infallible` error).
const OTHER_NAMES: [&str; 12] = [
    "Cached",
    "Infallible",
    "Map",
    "Multipart",
    "OptionalQuery",
    "TimeDelta",
    "TypedMultipart",
    "TypedMultipartWithLimits",
    "Validated",
    "ValidatedWith",
    "WebSocketUpgrade",
    "WithRejection",
];

/// Whether the parser reads something off a type of another crate named
/// `ident`.
pub fn is_known_type_name(ident: &str) -> bool {
    OTHER_NAMES.contains(&ident)
        || is_builtin_openapi_type(ident)
        || is_response_name(ident)
        || known_typed_header_name(ident).is_some()
}

/// Whether a path starting with `root` is a type of a known crate, never one
/// the document describes, whatever its last segment is called.
pub fn is_known_crate(root: &str) -> bool {
    is_external_crate_root(root)
}
