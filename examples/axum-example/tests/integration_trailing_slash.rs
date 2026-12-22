//! The URL shape of `path = "/"` / `path = ""` routes (vespera 0.9.0 changed
//! it: no trailing slash), the explicit `path = "/{id}/"` form, the routes-root
//! `path = "/"` route, the OpenAPI keys that match them, and the legacy
//! trailing-slash fallback recipe (`axum_example::legacy_paths`).

use axum_example::create_app;
use axum_example::legacy_paths::with_legacy_trailing_slash;
use rstest::rstest;
use testkit::TestServer;

/// The router serves each route at exactly the documented URL and nothing
/// else: the trailing-slash twin of a `path = "/"` / `path = ""` route is 404.
#[rstest]
#[case::folder_mod_root("/trailing-slash", 200, "folder root")]
#[case::folder_mod_root_with_slash("/trailing-slash/", 404, "")]
#[case::file_empty_path("/trailing-slash/collection", 200, "collection")]
#[case::file_empty_path_with_slash("/trailing-slash/collection/", 404, "")]
#[case::explicit_param_slash("/trailing-slash/item/7/", 200, "item 7")]
#[case::explicit_param_without_slash("/trailing-slash/item/7", 404, "")]
// The routes-root route (`root_endpoint`, no `path`, i.e. the file route `/`).
#[case::routes_root("/", 200, "root endpoint")]
#[tokio::test]
async fn route_urls_follow_the_path_attribute(
    #[case] url: &str,
    #[case] status: u16,
    #[case] body: &str,
) {
    let server = TestServer::new(create_app().await);

    let response = server.get(url).await;
    assert_eq!(response.status_code().as_u16(), status, "status of {url}");
    if status == 200 {
        response.assert_text(body);
    }
}

/// `openapi.json` documents the same URLs the router serves.
#[tokio::test]
async fn openapi_paths_match_the_router() {
    let server = TestServer::new(create_app().await);
    let spec: serde_json::Value = server.get("/openapi.json").await.json();
    let paths = spec["paths"].as_object().unwrap();

    for documented in [
        "/",
        "/trailing-slash",
        "/trailing-slash/collection",
        "/trailing-slash/item/{id}/",
    ] {
        assert!(paths.contains_key(documented), "{documented} documented");
    }
    assert!(
        !paths.contains_key("/trailing-slash/"),
        "the folder route has no trailing-slash twin"
    );
    assert!(
        !paths.contains_key("/trailing-slash/collection/"),
        "path = \"\" has no trailing-slash twin"
    );
}

/// The fallback recipe: the old `/trailing-slash/` and `/trailing-slash/collection/`
/// URLs answer again, a slash the route declares on purpose still matches as
/// written, and URLs that match nothing stay 404.
#[rstest]
#[case::old_folder_root("/trailing-slash/", 200, "folder root")]
#[case::old_folder_root_with_query("/trailing-slash/?page=2", 200, "folder root")]
#[case::old_collection("/trailing-slash/collection/", 200, "collection")]
#[case::explicit_slash_still_matches("/trailing-slash/item/7/", 200, "item 7")]
#[case::new_urls_unchanged("/trailing-slash/collection", 200, "collection")]
#[case::root_untouched("/", 200, "root endpoint")]
#[case::unknown_stays_404("/no-such-route/", 404, "")]
#[case::explicit_slash_not_added("/trailing-slash/item/7", 404, "")]
#[tokio::test]
async fn legacy_trailing_slash_fallback_serves_old_urls(
    #[case] url: &str,
    #[case] status: u16,
    #[case] body: &str,
) {
    let server = TestServer::new(with_legacy_trailing_slash(create_app().await));

    let response = server.get(url).await;
    assert_eq!(response.status_code().as_u16(), status, "status of {url}");
    if status == 200 {
        response.assert_text(body);
    }
}
