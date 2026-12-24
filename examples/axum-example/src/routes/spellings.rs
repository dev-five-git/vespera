//! A route path with characters URL clients percent-encode. Compiled for the
//! unit tests only: the router mounts it, `openapi.json` leaves it out.

use vespera::axum::extract::Path;

/// `{{` and `}}` are literal braces.
#[vespera::route(get, path = "/{{größe}}/{id}")]
pub async fn literal_braces(Path(id): Path<u32>) -> String {
    format!("literal {id}")
}

#[cfg(test)]
mod tests {
    use testkit::TestServer;

    /// A client that sends the path as it is written, and one that encodes it
    /// first (every browser), reach the same handler.
    #[tokio::test]
    async fn a_path_is_served_in_both_spellings() {
        let server = TestServer::new(crate::create_app().await);
        for url in ["/spellings/{größe}/7", "/spellings/%7Bgr%C3%B6%C3%9Fe%7D/7"] {
            let response = server.get(url).await;
            assert_eq!(response.status_code().as_u16(), 200, "{url}");
            response.assert_text("literal 7");
        }
    }
}
