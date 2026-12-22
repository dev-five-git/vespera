//! `path = ""` names the file route itself: served at
//! `/trailing-slash/collection`.

#[vespera::route(get, path = "")]
pub async fn list_collection() -> &'static str {
    "collection"
}
