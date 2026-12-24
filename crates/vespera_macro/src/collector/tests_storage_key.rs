//! ROUTE_STORAGE entries are matched to the walked route files by canonical
//! path, so a stored `#[route]` file path spelled through a link still takes the
//! storage fast path instead of silently re-parsing the file.

use rstest::rstest;

use super::test_scope::path_tree::tests::link_dir;
use super::tests_walked::{Folder, names};
use super::*;

/// The stored entry names the file through a link to its folder (the project
/// opened through one). Matching on the raw spelling would miss it and read the
/// file instead, which yields the route at `/users`; the storage fast path
/// yields the stored `path = "/from-storage"`.
///
/// The document looks the stored signature up by the path as it is spelled, so
/// it takes the one of the file.
#[rstest]
#[case::as_it_is("routes", true)]
#[case::through_a_link("link", false)]
fn stored_entry_matches_its_file_through_a_link(#[case] spelled: &str, #[case] by_entry: bool) {
    let folder = Folder::new(
        "pub mod users;\n",
        "#[route(get)] pub async fn list() -> String { String::new() }\n",
    );
    let routes = folder.users.parent().unwrap();
    let link = routes.join("link");
    if let Err(error) = link_dir(routes, &link) {
        let in_ci = crate::env_access::var_os("CI").is_some();
        assert!(!in_ci, "cannot create a link to a folder in CI: {error}");
        eprintln!("skipped, no link to a folder can be created: {error}");
        return;
    }
    let users = if spelled == "link" {
        link.join("users.rs")
    } else {
        folder.users.clone()
    };
    let storage = [StoredRouteInfo {
        custom_path: Some("/from-storage".to_owned()),
        file_path: Some(users.display().to_string()),
        ..folder.stored("get", "async fn list() -> String")
    }];

    let (metadata, asts) = folder.collected(&storage);
    assert_eq!(names(&metadata.routes), ["list"]);
    assert_eq!(metadata.routes[0].path, "/users/from-storage");
    assert_eq!(asts.is_empty(), by_entry);
    assert_eq!(folder.documented(&storage), ["get /users/from-storage"]);
}
