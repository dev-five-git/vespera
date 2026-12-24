//! Which route files are parsed: those the document cannot do without.

use rstest::rstest;

use super::tests_walked::{Folder, names};
use super::*;

/// Handlers beside the types they take, one of them written by a macro.
const ORDINARY: &str = "\
    use vespera::Schema;\n\
    #[derive(Schema)] pub struct Page { pub size: u8 }\n\
    pub struct State { pub open: bool }\n\
    crud!(count);\n\
    #[route(get)] pub async fn list(Query(page): Query<Page>, State(s): State<State>) -> Json<Page> { todo!() }\n\
    #[route(post)] pub async fn create(Json(page): Json<Page>) -> Json<Page> { todo!() }\n";

fn storage_of_ordinary(folder: &Folder) -> [StoredRouteInfo; 3] {
    [
        folder.stored("get", "async fn list(Query(page): Query<Page>) -> Json<u8>"),
        folder.stored(
            "post",
            "async fn create(Json(page): Json<Page>) -> Json<u8>",
        ),
        folder.stored("put", "async fn count() -> Json<u8>"),
    ]
}

/// The stored entries of an ordinary route file and its text tell all the
/// document needs: no parse of it, with a gated handler in it or without one.
#[rstest]
#[case::stored("")]
#[case::beside_a_gated_one("#[cfg(feature = \"off\")] #[route(delete)] pub async fn clear() {}\n")]
#[case::beside_one_for_other_platforms("#[cfg(unix)] #[route(delete)] pub async fn clear() {}\n")]
#[case::beside_a_test_only_one("#[cfg(test)] #[route(delete)] pub async fn clear() {}\n")]
fn an_ordinary_route_file_is_not_parsed(#[case] beside: &str) {
    let folder = Folder::new("pub mod users;\n", &format!("{ORDINARY}{beside}"));
    let storage = storage_of_ordinary(&folder);
    assert!(folder.collected(&storage).1.is_empty());
    let documented = ["get /users", "post /users", "put /users"];
    assert_eq!(folder.documented(&storage), documented);
}

/// A handler no stored entry describes, or one whose entry may be its test-only
/// twin's with another signature, is described by the parse of its file. What is
/// not documented needs none.
#[rstest]
#[case::nothing_stored("#[route(get)] pub async fn list() {}", &[], &["get /users"], true)]
#[case::nothing_stored_nor_documented(
    "#[cfg(unix)] #[route(get)] pub async fn list() {}",
    &[],
    &[],
    false
)]
#[case::a_test_only_twin(
    "#[cfg(test)] #[route(get)] pub async fn list() {}\n\
     #[cfg(not(test))] #[route(get)] pub async fn list(Json(a): Json<u8>) {}",
    &[("get", "async fn list()", true)],
    &["get /users"],
    true
)]
#[case::a_walked_twin_of_another_signature(
    "#[cfg(unix)] #[route(put)] pub async fn replace() {}\n\
     #[cfg(test)] #[route(get)] pub async fn list() {}\n\
     #[cfg(not(test))] #[route(get)] pub async fn list(Json(a): Json<u8>) {}",
    &[("get", "async fn list(Json(a): Json<u8>)", false)],
    &["get /users"],
    true
)]
#[case::a_walked_twin_of_the_same_signature(
    "#[cfg(unix)] #[route(put)] pub async fn replace() {}\n\
     #[cfg(test)] #[route(get)] pub async fn list() {}\n\
     #[cfg(not(test))] #[route(get, tags = [\"a\"])] pub async fn list() {}",
    &[("get", "async fn list()", false)],
    &["get /users"],
    false
)]
#[case::a_test_only_handler(
    "#[cfg(test)] #[route(post)] pub async fn reset() {}\n\
     #[route(get)] pub async fn list() {}",
    &[("post", "async fn reset()", true), ("get", "async fn list()", false)],
    &["get /users"],
    false
)]
#[case::left_out_of_the_test_build(
    "#[route(get)] pub async fn list() {}\n\
     #[cfg(not(test))] #[route(post)] pub async fn create() {}",
    &[("get", "async fn list()", false)],
    &["get /users", "post /users"],
    true
)]
#[case::one_name_stored_twice(
    "#[route(get)] pub async fn list() {}",
    &[("get", "async fn list()", false), ("get", "async fn list(a: u8)", false)],
    &["get /users"],
    true
)]
fn the_document_reads_what_no_entry_holds_off_the_file(
    #[case] users: &str,
    #[case] stored: &[(&str, &str, bool)],
    #[case] documented: &[&str],
    #[case] parsed: bool,
) {
    let folder = Folder::new("pub mod users;\n", users);
    let stored = stored
        .iter()
        .map(|(method, signature, own_test_only)| StoredRouteInfo {
            own_test_only: *own_test_only,
            ..folder.stored(method, signature)
        });
    let storage: Vec<StoredRouteInfo> = stored.collect();
    let (metadata, asts) = folder.collected(&storage);
    let users = metadata.routes.iter().chain(&metadata.documented_twins);
    let users: Vec<&str> = users
        .map(|route| route.file_path.as_str())
        .take(1)
        .collect();
    let kept: Vec<&str> = asts.keys().map(String::as_str).collect();
    assert_eq!(kept, if parsed { users } else { Vec::new() });
    if !names(&metadata.routes)
        .windows(2)
        .any(|pair| pair[0] == pair[1])
    {
        assert_eq!(folder.documented(&storage), documented);
    }
}

/// Telling twins apart by their signatures costs a parse of its own. A walked file
/// whose stored handlers its text shows asks for none.
#[test]
fn a_walked_file_signs_no_handler() {
    use crate::schema_macro::file_cache::derived_computes;
    let computes = |list: &str| {
        let gated = "#[cfg(unix)] #[route(put)] pub async fn replace() {}\n";
        let folder = Folder::new("pub mod users;\n", &format!("{gated}{list}"));
        let storage = [folder.stored("get", "async fn list()")];
        let before = derived_computes();
        folder.collected(&storage);
        derived_computes() - before
    };
    let list = "#[route(get)] pub async fn list() {}\n";
    let twins = format!("#[cfg(test)] {list}#[cfg(not(test))] {list}");
    assert_eq!(computes(&twins), computes(list));
}

/// A handler whose signature does not parse is an error where the document needs
/// it, unless a gate may keep the compiler from its file.
#[test]
fn a_file_the_document_needs_must_parse() {
    let broken = "#[route(get)] pub async fn list(a: ) {}\n";
    let collected = |module: &str, stored: bool| {
        let folder = Folder::new(module, broken);
        let entry = stored.then(|| folder.stored("get", "async fn list()"));
        crate::schema_macro::file_cache::bump_epoch();
        let collected = collect_metadata(folder.dir.path(), "routes", entry.as_slice());
        collected.map(|(metadata, asts)| (metadata.documented_twins.len(), asts.len()))
    };
    let error = collected("pub mod users;\n", false).unwrap_err();
    assert!(error.to_string().contains("users.rs"), "{error}");
    let gated = collected("#[cfg(not(test))] pub mod users;\n", false);
    assert_eq!(gated.unwrap(), (1, 0));
    // The compiler read it, so its entry holds what the document needs.
    assert_eq!(collected("pub mod users;\n", true).unwrap(), (0, 0));
}
