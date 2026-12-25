//! A route that opens a WebSocket (`crate::parser::websocket`).

use super::*;

/// The statuses `method` answers on `/ws`, or why the route is refused.
fn statuses(method: &str, success_status: Option<u16>) -> Result<Vec<String>, String> {
    let file = "/virtual/ws.rs";
    let source = "pub async fn chat(ws: WebSocketUpgrade) -> Response { todo!() }";
    let files = HashMap::from([(file.to_owned(), syn::parse_str(source).unwrap())]);
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(RouteMetadata {
        success_status,
        ..route_meta(method, "/ws", "chat", file)
    });
    let built = build(&metadata, &files).map_err(|error| error.to_string())?;
    let operation = built.0["/ws"].get.as_ref().unwrap();
    Ok(operation.responses.keys().cloned().collect())
}

#[test]
fn a_websocket_is_a_get_route_that_declares_no_status() {
    assert_eq!(statuses("get", None), Ok(vec!["101".to_owned()]));
    let refused = statuses("post", None).unwrap_err();
    assert!(refused.contains("make it a `#[route(get)]`"), "{refused}");
    let refused = statuses("get", Some(201)).unwrap_err();
    assert!(refused.contains("`status = 201`"), "{refused}");
}
