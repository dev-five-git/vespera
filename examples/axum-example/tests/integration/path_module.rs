//! A route file loaded by `#[path = "routes/path_module.rs"] mod
//! path_declared;` in `src/lib.rs` (not by `routes/mod.rs`): the router calls
//! `crate::path_declared::..`, the URL and the document follow the file's
//! place in the route folder.

use axum_example::create_app;
use testkit::TestServer;

#[tokio::test]
async fn a_path_declared_route_module_dispatches_and_is_documented() {
    let server = TestServer::new(create_app().await);

    server.get("/path-module").await.assert_text("path module");

    let spec: serde_json::Value = server.get("/openapi.json").await.json();
    let operation = &spec["paths"]["/path-module"]["get"];
    assert_eq!(
        operation["operationId"],
        "declared_outside_the_route_folder"
    );
    assert_eq!(operation["tags"][0], "path-module");
}
