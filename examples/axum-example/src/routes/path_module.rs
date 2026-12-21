//! A route file the route folder's own `mod.rs` does not declare: it is
//! loaded by a `#[path]` declaration in `src/lib.rs`, as the module
//! `crate::path_declared`. vespera keeps its URL (`/path-module`, by its place
//! in the folder) and calls the handler through the declaring module.

/// Served from a module declared outside the route folder.
#[vespera::route(get, tags = ["path-module"])]
pub async fn declared_outside_the_route_folder() -> &'static str {
    "path module"
}
