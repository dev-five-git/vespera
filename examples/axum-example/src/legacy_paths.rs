//! Keeps the pre-0.9 trailing-slash URLs answering during a rolling deploy.
//!
//! Since vespera 0.9.0, `path = "/"` and `path = ""` routes are served without
//! the trailing slash (`/users`, not `/users/`). [`with_legacy_trailing_slash`]
//! adds a router *fallback*: a request that matches no route is retried once
//! with its trailing slash removed. The retry happens inside the router, so it
//! also applies to in-process / JNI dispatch, which registers the router
//! directly. Requests that match a route as written are never rewritten, so a
//! route that declares a slash on purpose (`path = "/{id}/"`) keeps working.

use vespera::axum::{Router, extract::Request, http::Uri};
use vespera::tower_service::Service;

/// Adds the trailing-slash fallback described in the module docs.
///
/// Use it around the app the deploy serves, for example
/// `with_legacy_trailing_slash(create_app().await).serve("0.0.0.0:3000")`.
/// Remove it once no client calls the old URLs.
pub fn with_legacy_trailing_slash(app: Router) -> Router {
    let retry = app.clone();
    app.fallback(move |request: Request| {
        let mut retry = retry.clone();
        async move {
            let request = without_trailing_slash(request);
            match Service::call(&mut retry, request).await {
                Ok(response) => response,
                Err(never) => match never {},
            }
        }
    })
}

/// Drops one trailing `/` from the path (the root `/` stays), keeping the query.
fn without_trailing_slash(mut request: Request) -> Request {
    let path = request.uri().path();
    if path.len() > 1 && path.ends_with('/') {
        let base = &path[..path.len() - 1];
        let trimmed = request
            .uri()
            .query()
            .map_or_else(|| base.to_owned(), |query| format!("{base}?{query}"));
        if let Ok(uri) = trimmed.parse::<Uri>() {
            *request.uri_mut() = uri;
        }
    }
    request
}
