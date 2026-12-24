//! A handler is served whichever way its file is read: what `#[route]` stored
//! beside handlers only the text shows, and the other way round.

use std::{fs, path::PathBuf};

use rstest::rstest;
use tempfile::TempDir;

use super::*;
use crate::schema_macro::crate_layout::test_call_site;

/// A route folder with the file `users.rs`, declared as `module`.
pub(super) struct Folder {
    pub(super) dir: TempDir,
    pub(super) users: PathBuf,
}

impl Folder {
    pub(super) fn new(module: &str, users: &str) -> Self {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("mod.rs"), module).unwrap();
        let file = dir.path().join("users.rs");
        fs::write(&file, users).unwrap();
        Self { dir, users: file }
    }

    /// The entry `#[route(<method>)]` stores for the handler `signature` spells.
    pub(super) fn stored(&self, method: &str, signature: &str) -> StoredRouteInfo {
        let sig: syn::Signature = syn::parse_str(signature).unwrap();
        StoredRouteInfo {
            fn_name: sig.ident.to_string(),
            method: Some(method.to_owned()),
            file_path: Some(self.users.display().to_string()),
            fn_sig_str: quote::quote!(#sig).to_string(),
            inline_module: Some(String::new()),
            ..Default::default()
        }
    }

    pub(super) fn collected(
        &self,
        storage: &[StoredRouteInfo],
    ) -> (CollectedMetadata, HashMap<String, syn::File>) {
        crate::schema_macro::file_cache::bump_epoch();
        collect_metadata(self.dir.path(), "routes", storage).unwrap()
    }

    /// `method path` of every operation of the document.
    pub(super) fn documented(&self, storage: &[StoredRouteInfo]) -> Vec<String> {
        let (metadata, asts) = self.collected(storage);
        let document = crate::openapi_generator::try_generate_openapi_doc_with_metadata(
            None,
            None,
            None,
            None,
            &test_scope::documented_view(&metadata),
            Some(asts),
            storage,
        );
        let document = serde_json::to_value(document.unwrap()).unwrap();
        let paths = document["paths"].as_object().unwrap().iter();
        paths
            .flat_map(|(path, item)| {
                let methods = item.as_object().unwrap().keys();
                methods.map(move |method| format!("{method} {path}"))
            })
            .collect()
    }
}

pub(super) fn names(routes: &[RouteMetadata]) -> Vec<&str> {
    let names = routes.iter().map(|route| route.function_name.as_str());
    names.collect()
}

/// A handler a macro writes, or whose `#[route]` an import renames, is told by
/// its stored entry alone. Another handler of its file behind a gate this build
/// does not meet, or cannot decide, takes nothing from it.
#[rstest]
#[case::alone("")]
#[case::beside_a_feature("#[cfg(feature = \"off\")] #[route(put)] pub async fn gated() {}\n")]
#[case::beside_a_platform("#[cfg(unix)] #[route(put)] pub async fn gated() {}\n")]
fn a_handler_the_text_does_not_show_is_served(#[case] beside: &str) {
    let folder = Folder::new(
        "pub mod users;\n",
        &format!(
            "use vespera::route as endpoint;\ncrud!(list);\n\
             #[endpoint(post)] pub async fn create() {{}}\n{beside}"
        ),
    );
    let storage = [
        folder.stored("get", "async fn list()"),
        folder.stored("post", "async fn create()"),
    ];
    let (metadata, _) = folder.collected(&storage);
    assert_eq!(names(&metadata.routes), ["list", "create"]);
    assert_eq!(metadata.cfg_routes.len(), usize::from(!beside.is_empty()));
    assert_eq!(folder.documented(&storage), ["get /users", "post /users"]);
}

/// A gate of the file is theirs too, and none in an inline module is mounted.
#[test]
fn a_handler_the_text_does_not_show_is_behind_the_gate_of_its_file() {
    let users = "handlers!(list);\n#[route(put)] pub async fn replace() {}\n";
    let folder = Folder::new("#[cfg(unix)]\npub mod users;\n", users);
    let inline = StoredRouteInfo {
        inline_module: Some("v2".to_owned()),
        ..folder.stored("get", "async fn inline()")
    };
    let storage = [
        folder.stored("get", "async fn list()"),
        folder.stored("put", "async fn replace()"),
        inline,
    ];
    let (metadata, _) = folder.collected(&storage);
    assert_eq!(names(&metadata.routes), [""; 0]);
    let gated = metadata.cfg_routes.iter();
    let gated: Vec<String> = gated
        .map(|route| {
            format!(
                "{} {} {}",
                route.method,
                route.function_name,
                route.cfg.join(" ")
            )
        })
        .collect();
    assert_eq!(gated, ["put replace unix", "get list unix"]);
    assert_eq!(folder.documented(&storage), [""; 0]);
}

/// A handler in the body of another function, a test's own probe, is not
/// mounted: no path leads to it. A function there that only shares the name of a
/// handler takes nothing from it.
#[test]
fn a_handler_in_a_body_is_left_alone() {
    let folder = Folder::new(
        "pub mod users;\n",
        "#[cfg(unix)] #[route(put)] pub async fn gated() {}\nhandlers!(list);\n\
         mod tests { fn t() { #[route(get)] pub async fn probe() {} fn list() {} go!(list); } }\n",
    );
    let storage = [
        folder.stored("get", "async fn probe()"),
        folder.stored("get", "async fn list()"),
    ];
    let (metadata, _) = folder.collected(&storage);
    assert_eq!(names(&metadata.routes), ["list"]);
    assert_eq!(folder.documented(&storage), ["get /users"]);
}

/// One only a test build has is mounted there and not documented.
#[rstest]
#[case::alone("")]
#[case::beside_a_platform("#[cfg(unix)] #[route(put)] pub async fn gated() {}\n")]
fn a_test_handler_the_text_does_not_show_is_not_documented(#[case] beside: &str) {
    let folder = Folder::new(
        "pub mod users;\n",
        &format!("#[cfg(test)]\nhandlers!(list);\n{beside}"),
    );
    let storage = [StoredRouteInfo {
        own_test_only: true,
        ..folder.stored("get", "async fn list()")
    }];
    let (metadata, _) = folder.collected(&storage);
    assert_eq!(names(&metadata.routes), ["list"]);
    assert_eq!(folder.documented(&storage), [""; 0]);
}

/// `vespera!` written between two handlers of one file runs when only the first
/// one is stored: the second one is served like the handlers of a file whose
/// module stands below the call.
#[test]
fn a_handler_below_the_vespera_call_is_served() {
    let folder = Folder::new(
        "pub mod users;\n",
        "#[route(get)] pub async fn list() {}\n\
         pub fn app() -> Router { vespera!() }\n\
         #[route(post)] pub async fn create(Json(id): Json<u8>) -> Json<u8> { Json(id) }\n",
    );
    let storage = [folder.stored("get", "async fn list()")];
    let served = |folder: &Folder| {
        let (metadata, _) = folder.collected(&storage);
        let served = names(&metadata.routes).join(" ");
        (served, folder.documented(&storage).join(" "))
    };
    let call = test_call_site::set(folder.users.clone());
    let both = (
        "list create".to_owned(),
        "get /users post /users".to_owned(),
    );
    assert_eq!(served(&folder), both);
    // Written anywhere else, `vespera!` ran after every macro of this file: one
    // of them left no `create` to call.
    drop(call);
    let one = ("list".to_owned(), "get /users".to_owned());
    assert_eq!(served(&folder), one);
}

/// The stand-in a test build has for a handler is told from it by its method,
/// however the arguments beside the method are written.
#[test]
fn a_test_stand_in_with_headers_is_not_documented() {
    let folder = Folder::new(
        "pub mod users;\n",
        "#[cfg(test)]\n\
         #[route(post, headers = [{ name = \"X-Key\", required = true }])]\n\
         pub async fn list() {}\n\
         #[cfg(not(test))]\n#[route(get)]\npub async fn list() {}\n",
    );
    let storage = [StoredRouteInfo {
        own_test_only: true,
        ..folder.stored("post", "async fn list()")
    }];
    assert_eq!(folder.documented(&storage), ["get /users"]);
}
