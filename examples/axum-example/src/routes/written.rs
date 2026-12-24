//! Handlers a macro of another file writes. Compiled for the unit tests only:
//! the router mounts them, `openapi.json` leaves them out.

type Answer = &'static str;

crate::written::answer!(first, "/first", "the first");
crate::written::answer!(second, "/second/{id}", "the second");

#[cfg(test)]
mod tests {
    use testkit::TestServer;

    #[tokio::test]
    async fn a_handler_a_macro_of_another_file_writes_is_served() {
        let server = TestServer::new(crate::create_app().await);
        for (url, text) in [
            ("/written/first", "the first"),
            ("/written/second/2", "the second"),
        ] {
            let response = server.get(url).await;
            assert_eq!(response.status_code().as_u16(), 200, "{url}");
            response.assert_text(text);
        }
    }
}
