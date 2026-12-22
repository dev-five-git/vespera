//! Trailing-slash fixtures (`tests/integration_trailing_slash.rs`). `path = "/"`
//! in a folder's `mod.rs` is the folder route itself: served at
//! `/trailing-slash`, never `/trailing-slash/`.

pub mod collection;
pub mod item;

#[vespera::route(get, path = "/")]
pub async fn folder_root() -> &'static str {
    "folder root"
}
