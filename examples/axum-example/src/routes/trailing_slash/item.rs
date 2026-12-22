//! An explicit trailing slash after a parameter is kept verbatim: served at
//! `/trailing-slash/item/{id}/` only.

#[vespera::route(get, path = "/{id}/")]
pub async fn get_item(
    vespera::axum::extract::Path(id): vespera::axum::extract::Path<String>,
) -> String {
    format!("item {id}")
}
