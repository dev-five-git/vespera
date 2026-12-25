//! Handlers a macro of another file writes. Compiled for the unit tests only:
//! the router mounts them, `openapi.json` leaves them out.

pub type Answer = &'static str;

crate::written::answer!(first, "/first", "the first");
crate::written::answer!(second, "/second/{id}", "the second");
crate::written::handed_on!(alone, told, "/told");
crate::written::beside!(named);

#[cfg(test)]
mod tests {
    use testkit::TestServer;

    // A macro may write a handler here too, which is no route of the app.
    struct Probe {
        id: u32,
    }
    crate::written::crud!(Probe);

    #[tokio::test]
    async fn a_handler_a_macro_of_another_file_writes_is_served() {
        assert_eq!(list().await, NAME);
        let one = one(vespera::axum::extract::Path(1)).await;
        assert_eq!(one, "Probe 1");
        let server = TestServer::new(crate::create_app().await);
        for (url, text) in [
            ("/written/first", "the first"),
            ("/written/second/2", "the second"),
            ("/written", "alone"),
            ("/written/told", "told"),
            ("/written/beside", "beside"),
            ("/written/named", "named"),
            ("/written-cats", "Cat"),
            ("/written-cats/3", "Cat 3"),
            ("/written-dogs", "Dog"),
            ("/written-dogs/4", "Dog 4"),
        ] {
            let response = server.get(url).await;
            assert_eq!(response.status_code().as_u16(), 200, "{url}");
            response.assert_text(text);
        }
    }
}
